//! Materializes executable files from the packed payload for `exec`.

use std::cell::RefCell;
use std::path::{Path, PathBuf};

use rustc_hash::FxHashMap;
use thinpack_core::VirtualFilesRef;
use thinpack_ops::OpState;

use crate::ChildError;

/// Payload executables staged to private temporary files for this isolate.
///
/// The payload is mounted at the virtual `/app` path, which the host kernel
/// cannot execute. Each distinct program is written once to a private
/// temporary directory and reused by later spawns.
#[derive(Default)]
pub(crate) struct PayloadExecutables {
    staged: RefCell<Staged>,
}

#[derive(Default)]
struct Staged {
    directory: Option<tempfile::TempDir>,
    files: FxHashMap<String, PathBuf>,
    next: u32,
}

impl PayloadExecutables {
    fn stage(&self, files: &VirtualFilesRef, program: &str) -> Result<Option<String>, ChildError> {
        let Some(virtual_path) = payload_program_path(program) else {
            return Ok(None);
        };
        let Some(contents) = files.read(&virtual_path) else {
            return Ok(None);
        };
        let mut staged = self.staged.borrow_mut();
        if let Some(existing) = staged.files.get(&virtual_path) {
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
            .expect("temporary executable directory was initialized")
            .path()
            .to_path_buf();
        let index = staged.next;
        staged.next = staged.next.wrapping_add(1);
        let target = directory.join(staged_file_name(&virtual_path, index));
        write_executable(&target, &contents).map_err(ChildError::spawn)?;
        staged.files.insert(virtual_path, target.clone());
        Ok(Some(target.to_string_lossy().into_owned()))
    }
}

fn payload_program_path(program: &str) -> Option<String> {
    #[cfg(windows)]
    {
        windows_payload_program_path(program)
    }
    #[cfg(not(windows))]
    {
        Path::new(program)
            .starts_with(thinpack_vfs::ROOT)
            .then(|| program.to_owned())
    }
}

/// Normalizes Windows payload paths to the POSIX `/app/...` namespace.
///
/// `path.join('/app', ...)` yields a drive-less `\app\...` path and
/// `path.resolve` adds the current drive; both still name the packed payload.
#[cfg(any(windows, test))]
fn windows_payload_program_path(program: &str) -> Option<String> {
    let bytes = program.as_bytes();
    let path = if bytes.len() >= 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':' {
        &program[2..]
    } else {
        program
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

fn staged_file_name(program: &str, index: u32) -> String {
    let name = Path::new(program)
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

fn write_executable(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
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
    let Some(executables) = state.get::<PayloadExecutables>() else {
        return Ok(None);
    };
    executables.stage(files, program)
}

#[cfg(test)]
mod tests {
    use super::{payload_program_path, staged_file_name, windows_payload_program_path};

    #[test]
    fn payload_program_paths_only_match_the_payload_root() {
        assert_eq!(payload_program_path("/app"), Some("/app".to_owned()));
        assert_eq!(
            payload_program_path("/app/bin/tool.exe"),
            Some("/app/bin/tool.exe".to_owned())
        );
        assert_eq!(payload_program_path("/application/tool"), None);
        assert_eq!(payload_program_path("app/bin/tool"), None);
    }

    #[cfg(any(windows, test))]
    #[test]
    fn windows_payload_paths_normalize_drive_and_separators() {
        assert_eq!(
            windows_payload_program_path(r"C:\app\bin\jq.exe"),
            Some("/app/bin/jq.exe".to_owned())
        );
        assert_eq!(
            windows_payload_program_path(r"\app\bin\jq.exe"),
            Some("/app/bin/jq.exe".to_owned())
        );
        assert_eq!(
            windows_payload_program_path("/app/bin/jq.exe"),
            Some("/app/bin/jq.exe".to_owned())
        );
        assert_eq!(windows_payload_program_path(r"C:\application\jq.exe"), None);
        assert_eq!(windows_payload_program_path(r"C:\host\jq.exe"), None);
        assert_eq!(windows_payload_program_path("app/bin/jq.exe"), None);
    }

    #[test]
    fn staged_file_name_preserves_extensions_and_sanitizes_other_characters() {
        assert_eq!(staged_file_name("/app/bin/jq.exe", 3), "3-jq.exe");
        assert_eq!(staged_file_name("/app/bin/tool name", 0), "0-tool_name");
    }
}
