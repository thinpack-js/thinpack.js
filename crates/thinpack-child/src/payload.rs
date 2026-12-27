//! Materializes payload files for native children: the executable being run
//! and any payload file arguments it receives.

use std::cell::RefCell;
use std::path::{Component, Path, PathBuf};

use rustc_hash::FxHashMap;
use thinpack_core::VirtualFilesRef;
use thinpack_ops::OpState;

use crate::ChildError;

/// Payload files staged to a private temporary directory for this isolate.
///
/// The payload is mounted at the virtual `/__thinpack__` path, which the host
/// kernel cannot execute and a native child cannot read. Each file is written
/// once under the temporary directory at its payload-relative path
/// (`<temp>/__thinpack__/...`) and reused by later spawns.
#[derive(Default)]
pub(crate) struct StagedPayload {
    staged: RefCell<Staged>,
}

#[derive(Default)]
struct Staged {
    directory: Option<tempfile::TempDir>,
    files: FxHashMap<String, PathBuf>,
}

impl Drop for Staged {
    fn drop(&mut self) {
        if let Some(dir) = self.directory.take() {
            let path = dir.path().to_path_buf();
            drop(dir);
            thinpack_core::unregister_exit_temp_dir(&path);
        }
    }
}

impl StagedPayload {
    fn stage(&self, files: &VirtualFilesRef, program: &str) -> Result<Option<String>, ChildError> {
        let Some(virtual_path) = payload_path(program) else {
            return Ok(None);
        };
        self.stage_file(files, &virtual_path)
    }

    fn stage_argument(
        &self,
        files: &VirtualFilesRef,
        virtual_path: &str,
    ) -> Result<Option<String>, ChildError> {
        let Some(staged) = self.stage_file(files, virtual_path)? else {
            return Ok(None);
        };
        self.stage_ancestor_packages(files, virtual_path)?;
        Ok(Some(staged))
    }

    fn stage_file(
        &self,
        files: &VirtualFilesRef,
        virtual_path: &str,
    ) -> Result<Option<String>, ChildError> {
        let Some(relative) = payload_relative_path(virtual_path) else {
            return Ok(None);
        };
        let mut staged = self.staged.borrow_mut();
        if let Some(existing) = staged.files.get(virtual_path) {
            return Ok(Some(existing.to_string_lossy().into_owned()));
        }
        let Some(contents) = files.read_cow(virtual_path) else {
            return Ok(None);
        };
        if staged.directory.is_none() {
            let directory = tempfile::Builder::new()
                .prefix("thinpack-exec-")
                .tempdir()
                .map_err(ChildError::spawn)?;
            thinpack_core::register_exit_temp_dir(directory.path().to_path_buf());
            staged.directory = Some(directory);
        }
        let root = staged
            .directory
            .as_ref()
            .expect("temporary payload directory was initialized")
            .path();
        let target = root.join(relative);
        if !target.starts_with(root) {
            return Ok(None);
        }
        if let Some(parent) = target.parent() {
            std::fs::create_dir_all(parent).map_err(ChildError::spawn)?;
        }
        write_staged_file(&target, &contents).map_err(ChildError::spawn)?;
        staged.files.insert(virtual_path.to_owned(), target.clone());
        Ok(Some(target.to_string_lossy().into_owned()))
    }

    /// Materializes `package.json` manifests from every payload ancestor of
    /// `virtual_path`, from its immediate parent up through `/__thinpack__`,
    /// so a staged script's package-root lookup sees the same package metadata.
    fn stage_ancestor_packages(
        &self,
        files: &VirtualFilesRef,
        virtual_path: &str,
    ) -> Result<(), ChildError> {
        let Some(segments) = payload_segments(virtual_path) else {
            return Ok(());
        };
        for depth in (0..segments.len()).rev() {
            let mut package_json = String::from(thinpack_vfs::ROOT);
            for segment in &segments[..depth] {
                package_json.push('/');
                package_json.push_str(segment);
            }
            package_json.push_str("/package.json");
            self.stage_file(files, &package_json)?;
        }
        Ok(())
    }
}

fn payload_path(argument: &str) -> Option<String> {
    #[cfg(windows)]
    {
        thinpack_vfs::normalize_windows_payload_path(argument, false)
    }
    #[cfg(not(windows))]
    {
        Path::new(argument)
            .starts_with(thinpack_vfs::ROOT)
            .then(|| argument.to_owned())
    }
}

/// Splits a payload path into single normal components below `/__thinpack__`.
///
/// Rejecting `..`, prefixes, extra separators, and the root itself guarantees
/// that joining the result under the temporary directory stays inside it.
fn payload_segments(virtual_path: &str) -> Option<Vec<&str>> {
    let rest = virtual_path
        .strip_prefix(thinpack_vfs::ROOT)?
        .strip_prefix('/')?;
    let mut segments = Vec::new();
    for raw in rest.split('/') {
        let mut components = Path::new(raw).components();
        match (components.next(), components.next()) {
            (Some(Component::Normal(segment)), None) => segments.push(segment.to_str()?),
            _ => return None,
        }
    }
    (!segments.is_empty()).then_some(segments)
}

fn payload_relative_path(virtual_path: &str) -> Option<PathBuf> {
    let mut relative = PathBuf::from(thinpack_vfs::ROOT_SEGMENT);
    for segment in payload_segments(virtual_path)? {
        relative.push(segment);
    }
    Some(relative)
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
/// their exact spelling. Existing ancestor `package.json` files are staged with
/// each argument to preserve package-root lookups.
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
                .stage_argument(files, &virtual_path)?
                .unwrap_or_else(|| argument.clone()),
        );
    }
    Ok(staged)
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use super::{payload_path, payload_relative_path};

    #[test]
    fn payload_paths_only_match_the_payload_root() {
        assert_eq!(
            payload_path("/__thinpack__"),
            Some("/__thinpack__".to_owned())
        );
        assert_eq!(
            payload_path("/__thinpack__/bin/tool.exe"),
            Some("/__thinpack__/bin/tool.exe".to_owned())
        );
        assert_eq!(payload_path("/__thinpack__extra/tool"), None);
        assert_eq!(payload_path("__thinpack__/bin/tool"), None);
        assert_eq!(payload_path("/app/bin/tool"), None);
        assert_eq!(
            payload_path("/__thinpack__/data/input.txt"),
            Some("/__thinpack__/data/input.txt".to_owned())
        );
    }

    #[test]
    fn staged_relative_paths_stay_under_the_temporary_root() {
        assert_eq!(
            payload_relative_path("/__thinpack__/bin/tool"),
            Some(PathBuf::from("__thinpack__").join("bin").join("tool"))
        );
        assert_eq!(payload_relative_path("/__thinpack__"), None);
        assert_eq!(payload_relative_path("/__thinpack__extra/tool"), None);
        assert_eq!(payload_relative_path("/app/bin/tool"), None);
        assert_eq!(payload_relative_path("/__thinpack__/../escape"), None);
        assert_eq!(
            payload_relative_path("/__thinpack__/bin/../../escape"),
            None
        );
        assert_eq!(payload_relative_path("/__thinpack__/bin/./tool"), None);
        assert_eq!(payload_relative_path("/__thinpack__//bin/tool"), None);
        assert_eq!(payload_relative_path("/__thinpack__/bin/"), None);
    }
}
