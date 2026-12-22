use std::cell::{Cell, RefCell};
use std::collections::BTreeMap;
use std::fmt::{self, Write as _};

use thinpack_core::{VirtualEntry, VirtualFilesRef, VirtualStat};

const FIRST_VIRTUAL_FD: i32 = 1 << 30;
const S_IFREG: u64 = 0o100_000;
const S_IFDIR: u64 = 0o040_000;
const PAYLOAD_MODE: u64 = 0o755;

pub struct VirtualMount {
    files: VirtualFilesRef,
    handles: RefCell<BTreeMap<i32, Handle>>,
    next: Cell<i32>,
}

impl fmt::Debug for VirtualMount {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("VirtualMount").finish_non_exhaustive()
    }
}

struct Handle {
    path: String,
    len: u64,
    position: usize,
}

impl VirtualMount {
    pub fn new(files: VirtualFilesRef) -> Self {
        Self {
            files,
            handles: RefCell::new(BTreeMap::new()),
            next: Cell::new(FIRST_VIRTUAL_FD),
        }
    }

    pub fn read(&self, path: &str) -> Option<Vec<u8>> {
        self.files.read(path)
    }

    pub fn stat(&self, path: &str) -> Option<VirtualStat> {
        self.files.stat(path)
    }

    pub fn entries(&self, path: &str) -> Option<Vec<VirtualEntry>> {
        self.files.entries(path)
    }

    pub fn open(&self, path: &str) -> Option<i32> {
        let stat = self.files.stat(path)?;
        if !stat.is_file {
            return None;
        }
        let fd = self.next.get();
        self.next.set(fd + 1);
        self.handles.borrow_mut().insert(
            fd,
            Handle {
                path: path.to_owned(),
                len: stat.len,
                position: 0,
            },
        );
        Some(fd)
    }

    #[must_use]
    pub const fn is_virtual_fd(fd: i32) -> bool {
        fd >= FIRST_VIRTUAL_FD
    }

    pub fn close(&self, fd: i32) -> bool {
        self.handles.borrow_mut().remove(&fd).is_some()
    }

    pub fn len(&self, fd: i32) -> Option<u64> {
        self.handles.borrow().get(&fd).map(|handle| handle.len)
    }

    pub fn read_at(&self, fd: i32, buffer: &mut [u8], position: f64) -> Option<usize> {
        let mut handles = self.handles.borrow_mut();
        let handle = handles.get_mut(&fd)?;
        #[expect(
            clippy::cast_possible_truncation,
            clippy::cast_sign_loss,
            reason = "the negative case takes the other branch, so this cast only sees a non-negative JS position"
        )]
        let start = if position < 0.0 {
            handle.position
        } else {
            position as usize
        };
        let contents = self.files.read_cow(&handle.path)?;
        let start = start.min(contents.len());
        let available = &contents[start..];
        let copied = available.len().min(buffer.len());
        buffer[..copied].copy_from_slice(&available[..copied]);
        if position < 0.0 {
            handle.position = start + copied;
        }
        Some(copied)
    }

    pub fn read_to_end(&self, fd: i32) -> Option<Vec<u8>> {
        let mut handles = self.handles.borrow_mut();
        let handle = handles.get_mut(&fd)?;
        let contents = self.files.read_cow(&handle.path)?;
        let rest = contents[handle.position.min(contents.len())..].to_vec();
        handle.position = contents.len();
        Some(rest)
    }
}

pub(crate) fn encode_stat(stat: &VirtualStat) -> String {
    // Payload files are staged with owner-execute permission before spawning and
    // virtual `access` already accepts `X_OK`. Reporting execute bits keeps
    // launchers that probe `stat` mode from trying to `chmod` the read-only mount.
    let mode = if stat.is_dir {
        S_IFDIR | PAYLOAD_MODE
    } else {
        S_IFREG | PAYLOAD_MODE
    };
    let fields: [u64; 10] = [
        0,
        mode,
        1,
        0,
        0,
        0,
        4096,
        0,
        stat.len,
        stat.len.div_ceil(512),
    ];
    let mut encoded = String::with_capacity(80);
    for field in fields {
        write!(encoded, "{field}\0").expect("writing into a String");
    }
    // Four time pairs, with birthtime at offsets 16/17.
    encoded.push('0');
    for _ in 0..7 {
        encoded.push('\0');
        encoded.push('0');
    }
    encoded
}

pub(crate) fn encode_entries(entries: &[VirtualEntry], with_types: bool) -> String {
    let extra = if with_types { 3 } else { 1 };
    let capacity: usize = entries.iter().map(|entry| entry.name.len() + extra).sum();
    let mut encoded = String::with_capacity(capacity);
    for (index, entry) in entries.iter().enumerate() {
        if index != 0 {
            encoded.push('\0');
        }
        encoded.push_str(&entry.name);
        if with_types {
            encoded.push('\0');
            encoded.push(if entry.is_dir { '2' } else { '1' });
        }
    }
    encoded
}
