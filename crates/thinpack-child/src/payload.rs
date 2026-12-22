//! Materializes payload files for native children: the executable being run
//! and any payload file arguments it receives.

use std::cell::RefCell;
use std::path::{Path, PathBuf};

use rustc_hash::FxHashMap;
use thinpack_core::VirtualFilesRef;
use thinpack_ops::OpState;

use crate::ChildError;

/// Payload files staged to a private temporary directory for this isolate.
///
/// The payload is mounted at the virtual `/app` path, which the host kernel
/// cannot execute and a native child cannot read. Each distinct file is
/// written once and reused by later spawns.
#[derive(Default)]
pub(crate) struct StagedPayload {
    staged: RefCell<Staged>,
}

#[derive(Default)]
struct Staged {
    directory: Option<tempfile::TempDir>,
    files: FxHashMap<String, PathBuf>,
    next: u32,
}

impl StagedPayload {
    fn stage(&self, files: &VirtualFilesRef, program: &str) -> Result<Option<String>, ChildError> {
        let Some(virtual_path) = payload_path(program) else {
            return Ok(None);
        };
        self.stage_file(files, &virtual_path)
    }

    fn stage_file(
        &self,
        files: &VirtualFilesRef,
        virtual_path: &str,
    ) -> Result<Option<String>, ChildError> {
        let Some(contents) = files.read(virtual_path) else {
            return Ok(None);
        };
        let mut staged = self.staged.borrow_mut();
        if let Some(existing) = staged.files.get(virtual_path) {
            return Ok(Some(existing.to_string_lossy().into_owned()));
        }
        if staged.directory.is_none() {
            let directory = tempfile::Builder::new()
                .prefix("thinpack-exec-")
                .tempdir()
                .map_err(ChildError::spawn)?;
            staged.directory = Some(directory);
        }
        let directory = staged
            .directory
            .as_ref()
            .expect("temporary payload directory was initialized")
            .path()
            .to_path_buf();
        let index = staged.next;
        staged.next = staged.next.wrapping_add(1);
        let target = directory.join(staged_file_name(virtual_path, index));
        write_staged_file(&target, &contents).map_err(ChildError::spawn)?;
        staged.files.insert(virtual_path.to_owned(), target.clone());
        Ok(Some(target.to_string_lossy().into_owned()))
    }
}

fn payload_path(argument: &str) -> Option<String> {
    #[cfg(windows)]
    {
        windows_payload_path(argument)
    }
    #[cfg(not(windows))]
    {
        Path::new(argument)
            .starts_with(thinpack_vfs::ROOT)
            .then(|| argument.to_owned())
    }
}

/// Normalizes Windows payload paths to the POSIX `/app/...` namespace.
///
/// `path.join('/app', ...)` yields a drive-less `\app\...` path and
/// `path.resolve` adds the current drive; both still name the packed payload.
#[cfg(any(windows, test))]
fn windows_payload_path(argument: &str) -> Option<String> {
    let bytes = argument.as_bytes();
    let path = if bytes.len() >= 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':' {
        &argument[2..]
    } else {
        argument
    };
    let rest = path.strip_prefix(['/', '\\'])?;
    let mut segments = rest.split(['/', '\\']);
    let root = segments.next()?;
    if !root.eq_ignore_ascii_case(thinpack_vfs::ROOT.trim_start_matches('/')) {
        return None;
    }
    let mut normalized = String::from(thinpack_vfs::ROOT);
    for segment in segments {
        if segment.is_empty() {
            continue;
        }
        normalized.push('/');
        normalized.push_str(segment);
    }
    Some(normalized)
}

fn staged_file_name(path: &str, index: u32) -> String {
    let name = Path::new(path)
        .file_name()
        .and_then(|name| name.to_str())
        .filter(|name| !name.is_empty())
        .unwrap_or("program");
    let sanitized: String = name
        .chars()
        .map(|character| {
            if character.is_ascii_alphanumeric() || matches!(character, '.' | '_' | '-') {
                character
            } else {
                '_'
            }
        })
        .collect();
    format!("{index}-{sanitized}")
}

fn write_staged_file(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    use std::io::Write as _;

    let mut options = std::fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt as _;

        options.mode(0o700);
    }
    let mut file = options.open(path)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;

        file.set_permissions(std::fs::Permissions::from_mode(0o700))?;
    }
    file.write_all(bytes)
}

/// Rewrites a payload executable path to a staged host path.
///
/// Returns `None` when the program is not a payload file, leaving host paths
/// and missing paths to the normal spawn path and its error.
pub(crate) fn stage_program(state: &OpState, program: &str) -> Result<Option<String>, ChildError> {
    let Some(files) = state.get::<VirtualFilesRef>() else {
        return Ok(None);
    };
    let Some(executables) = state.get::<StagedPayload>() else {
        return Ok(None);
    };
    executables.stage(files, program)
}

/// Rewrites payload file arguments of a staged executable to staged host paths.
///
/// Arguments that are not existing payload files are returned unchanged so
/// ordinary flags, host paths, and virtual paths with no host contents keep
/// their exact spelling.
pub(crate) fn stage_arguments(
    state: &OpState,
    arguments: &[String],
) -> Result<Vec<String>, ChildError> {
    let Some(files) = state.get::<VirtualFilesRef>() else {
        return Ok(arguments.to_vec());
    };
    let Some(executables) = state.get::<StagedPayload>() else {
        return Ok(arguments.to_vec());
    };
    let mut staged = Vec::with_capacity(arguments.len());
    for argument in arguments {
        let Some(virtual_path) = payload_path(argument) else {
            staged.push(argument.clone());
            continue;
        };
        staged.push(
            executables
                .stage_file(files, &virtual_path)?
                .unwrap_or_else(|| argument.clone()),
        );
    }
    Ok(staged)
}

#[cfg(test)]
mod tests {
    use super::{payload_path, staged_file_name, windows_payload_path};

    #[test]
    fn payload_paths_only_match_the_payload_root() {
        assert_eq!(payload_path("/app"), Some("/app".to_owned()));
        assert_eq!(
            payload_path("/app/bin/tool.exe"),
            Some("/app/bin/tool.exe".to_owned())
        );
        assert_eq!(payload_path("/application/tool"), None);
        assert_eq!(payload_path("app/bin/tool"), None);
        assert_eq!(
            payload_path("/app/data/input.txt"),
            Some("/app/data/input.txt".to_owned())
        );
    }

    #[cfg(any(windows, test))]
    #[test]
    fn windows_payload_paths_normalize_drive_and_separators() {
        assert_eq!(
            windows_payload_path(r"C:\app\bin\jq.exe"),
            Some("/app/bin/jq.exe".to_owned())
        );
        assert_eq!(
            windows_payload_path(r"\app\bin\jq.exe"),
            Some("/app/bin/jq.exe".to_owned())
        );
        assert_eq!(
            windows_payload_path("/app/bin/jq.exe"),
            Some("/app/bin/jq.exe".to_owned())
        );
        assert_eq!(windows_payload_path(r"C:\application\jq.exe"), None);
        assert_eq!(windows_payload_path(r"C:\host\jq.exe"), None);
        assert_eq!(windows_payload_path("app/bin/jq.exe"), None);
    }

    #[test]
    fn staged_file_name_preserves_extensions_and_sanitizes_other_characters() {
        assert_eq!(staged_file_name("/app/bin/jq.exe", 3), "3-jq.exe");
        assert_eq!(staged_file_name("/app/bin/tool name", 0), "0-tool_name");
    }
}
