use std::borrow::Cow;
use std::sync::Arc;

#[derive(Debug)]
pub struct VirtualStat {
    pub len: u64,
    pub is_file: bool,
    pub is_dir: bool,
}

#[derive(Clone, Debug)]
pub struct VirtualEntry {
    pub name: String,
    pub is_dir: bool,
}

pub trait VirtualFiles: Send + Sync {
    fn read(&self, path: &str) -> Option<Vec<u8>>;

    fn read_cow(&self, path: &str) -> Option<Cow<'_, [u8]>> {
        self.read(path).map(Cow::Owned)
    }

    fn stat(&self, path: &str) -> Option<VirtualStat>;
    fn entries(&self, path: &str) -> Option<Vec<VirtualEntry>>;
}

pub type VirtualFilesRef = Arc<dyn VirtualFiles>;
