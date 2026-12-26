use std::borrow::Cow;
use std::sync::Arc;

use thinpack_pack::BytecodeKind;

#[derive(Debug)]
pub struct VirtualStat {
    pub len: u64,
    pub is_file: bool,
    pub is_dir: bool,
    pub is_symlink: bool,
    pub ino: u64,
}

#[derive(Clone, Debug)]
pub struct VirtualEntry {
    pub name: String,
    pub is_dir: bool,
    pub is_symlink: bool,
}

pub trait VirtualFiles: Send + Sync {
    fn read(&self, path: &str) -> Option<Vec<u8>>;

    fn read_cow(&self, path: &str) -> Option<Cow<'_, [u8]>> {
        self.read(path).map(Cow::Owned)
    }

    /// Returns precompiled `QuickJS` bytecode embedded in the payload for `path`,
    /// when present.
    fn read_bytecode(&self, _path: &str, _kind: BytecodeKind) -> Option<Cow<'_, [u8]>> {
        None
    }

    fn stat(&self, path: &str) -> Option<VirtualStat>;

    /// Whether the regular file at `path` carries an executable header
    /// (shebang script or native executable binary) and should report `0o755`
    /// rather than `0o644`.
    fn is_executable(&self, _path: &str) -> bool {
        false
    }

    /// Returns metadata for `path` without following a final symbolic link.
    fn lstat(&self, path: &str) -> Option<VirtualStat> {
        self.stat(path)
    }

    /// Returns the target of a virtual symbolic link at `path`, without
    /// following the final link itself.
    fn readlink(&self, _path: &str) -> Option<&str> {
        None
    }

    /// Resolves `.`, `..`, and symbolic links within the virtual file system.
    fn realpath(&self, path: &str) -> Option<String> {
        self.stat(path).map(|_| path.to_owned())
    }

    fn entries(&self, path: &str) -> Option<Vec<VirtualEntry>>;

    /// Borrows directory entries directly when the backing store already keeps
    /// them contiguous in memory.
    fn entries_slice(&self, _path: &str) -> Option<&[VirtualEntry]> {
        None
    }
}

pub type VirtualFilesRef = Arc<dyn VirtualFiles>;
