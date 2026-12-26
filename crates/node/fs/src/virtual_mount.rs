use std::borrow::Cow;
use std::cell::{Cell, RefCell};
use std::fmt;

use rustc_hash::FxHashMap;
use thinpack_core::{VirtualEntry, VirtualFilesRef, VirtualStat};

const FIRST_VIRTUAL_FD: i32 = 1 << 30;

pub struct VirtualMount {
    files: VirtualFilesRef,
    handles: RefCell<FxHashMap<i32, Handle>>,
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
    ino: u64,
    executable: bool,
    cached: Option<Vec<u8>>,
    position: usize,
}

impl VirtualMount {
    pub fn new(files: VirtualFilesRef) -> Self {
        Self {
            files,
            handles: RefCell::new(FxHashMap::default()),
            next: Cell::new(FIRST_VIRTUAL_FD),
        }
    }

    pub fn read(&self, path: &str) -> Option<Vec<u8>> {
        self.files.read(path)
    }

    pub fn read_cow(&self, path: &str) -> Option<Cow<'_, [u8]>> {
        self.files.read_cow(path)
    }

    pub fn stat(&self, path: &str) -> Option<VirtualStat> {
        self.files.stat(path)
    }

    pub fn is_executable(&self, path: &str) -> bool {
        self.files.is_executable(path)
    }

    pub fn lstat(&self, path: &str) -> Option<VirtualStat> {
        self.files.lstat(path)
    }

    pub fn readlink(&self, path: &str) -> Option<&str> {
        self.files.readlink(path)
    }

    pub fn realpath(&self, path: &str) -> Option<String> {
        self.files.realpath(path)
    }

    pub fn entries(&self, path: &str) -> Option<Vec<VirtualEntry>> {
        self.files.entries(path)
    }

    pub fn open(&self, path: &str) -> Option<i32> {
        let stat = self.files.stat(path)?;
        if !stat.is_file {
            return None;
        }
        let executable = self.files.is_executable(path);
        let fd = self.next.get();
        self.next.set(fd + 1);
        self.handles.borrow_mut().insert(
            fd,
            Handle {
                path: path.to_owned(),
                len: stat.len,
                ino: stat.ino,
                executable,
                cached: None,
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

    pub fn fd_stat(&self, fd: i32) -> Option<(VirtualStat, bool)> {
        self.handles.borrow().get(&fd).map(|handle| {
            (
                VirtualStat {
                    len: handle.len,
                    is_file: true,
                    is_dir: false,
                    is_symlink: false,
                    ino: handle.ino,
                },
                handle.executable,
            )
        })
    }

    #[expect(
        clippy::cast_possible_truncation,
        clippy::cast_sign_loss,
        reason = "the negative case takes the other branch, so this cast only sees a non-negative JS position"
    )]
    const fn start_offset(handle_pos: usize, position: f64) -> usize {
        if position < 0.0 {
            handle_pos
        } else {
            position as usize
        }
    }

    pub fn read_at(&self, fd: i32, buffer: &mut [u8], position: f64) -> Option<usize> {
        let mut handles = self.handles.borrow_mut();
        let handle = handles.get_mut(&fd)?;
        let start = Self::start_offset(handle.position, position);
        let copied = if let Some(contents) = handle.cached.as_deref() {
            let start = start.min(contents.len());
            let available = &contents[start..];
            let count = available.len().min(buffer.len());
            buffer[..count].copy_from_slice(&available[..count]);
            if position < 0.0 {
                handle.position = start + count;
            }
            count
        } else {
            let cow = self.files.read_cow(&handle.path)?;
            let contents: &[u8] = &cow;
            let start = start.min(contents.len());
            let available = &contents[start..];
            let count = available.len().min(buffer.len());
            buffer[..count].copy_from_slice(&available[..count]);
            if position < 0.0 {
                handle.position = start + count;
            }
            // Cache owned (chunked/decompressed) payloads so repeated chunked `read_at`
            // calls on the same open fd avoid re-decompressing; solid VFS borrows zero-copy.
            if let Cow::Owned(owned) = cow
                && count < owned.len()
            {
                handle.cached = Some(owned);
            }
            count
        };
        Some(copied)
    }

    pub fn read_slice_vec(&self, fd: i32, length: usize, position: f64) -> Option<Vec<u8>> {
        let mut handles = self.handles.borrow_mut();
        let handle = handles.get_mut(&fd)?;
        let start = Self::start_offset(handle.position, position);
        if let Some(contents) = handle.cached.as_deref() {
            let start = start.min(contents.len());
            let available = &contents[start..];
            let count = available.len().min(length);
            if position < 0.0 {
                handle.position = start + count;
            }
            return Some(available[..count].to_vec());
        }
        let cow = self.files.read_cow(&handle.path)?;
        let contents: &[u8] = &cow;
        let start = start.min(contents.len());
        let available = &contents[start..];
        let count = available.len().min(length);
        if position < 0.0 {
            handle.position = start + count;
        }
        match cow {
            Cow::Owned(owned) if start == 0 && count == owned.len() => Some(owned),
            Cow::Owned(owned) => {
                let slice = owned[start..start + count].to_vec();
                if count < owned.len() {
                    handle.cached = Some(owned);
                }
                Some(slice)
            }
            Cow::Borrowed(borrowed) => Some(borrowed[start..start + count].to_vec()),
        }
    }

    pub fn read_to_end(&self, fd: i32) -> Option<Vec<u8>> {
        let mut handles = self.handles.borrow_mut();
        let handle = handles.get_mut(&fd)?;
        if let Some(mut owned) = handle.cached.take() {
            let pos = handle.position.min(owned.len());
            handle.position = owned.len();
            if pos == 0 {
                return Some(owned);
            }
            owned.drain(..pos);
            return Some(owned);
        }
        let cow = self.files.read_cow(&handle.path)?;
        let len = cow.len();
        let pos = handle.position.min(len);
        handle.position = len;
        Some(match cow {
            Cow::Owned(mut owned) => {
                if pos > 0 {
                    owned.drain(..pos);
                }
                owned
            }
            Cow::Borrowed(borrowed) => borrowed[pos..].to_vec(),
        })
    }

    pub fn read_to_end_utf8(&self, fd: i32) -> Option<String> {
        let mut handles = self.handles.borrow_mut();
        let handle = handles.get_mut(&fd)?;
        if let Some(mut owned) = handle.cached.take() {
            let pos = handle.position.min(owned.len());
            handle.position = owned.len();
            if pos > 0 {
                owned.drain(..pos);
            }
            return Some(
                String::from_utf8(owned)
                    .unwrap_or_else(|err| String::from_utf8_lossy(err.as_bytes()).into_owned()),
            );
        }
        let cow = self.files.read_cow(&handle.path)?;
        let len = cow.len();
        let pos = handle.position.min(len);
        handle.position = len;
        Some(match cow {
            Cow::Owned(mut owned) => {
                if pos > 0 {
                    owned.drain(..pos);
                }
                String::from_utf8(owned)
                    .unwrap_or_else(|err| String::from_utf8_lossy(err.as_bytes()).into_owned())
            }
            Cow::Borrowed(borrowed) => String::from_utf8_lossy(&borrowed[pos..]).into_owned(),
        })
    }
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
            encoded.push(if entry.is_symlink {
                '3'
            } else if entry.is_dir {
                '2'
            } else {
                '1'
            });
        }
    }
    encoded
}

#[cfg(test)]
mod tests {
    use std::borrow::Cow;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};

    use thinpack_core::{VirtualEntry, VirtualFiles, VirtualStat};

    use super::VirtualMount;

    #[derive(Debug)]
    struct MockFiles {
        reads: AtomicUsize,
        owned: bool,
    }

    impl VirtualFiles for MockFiles {
        fn read(&self, path: &str) -> Option<Vec<u8>> {
            self.read_cow(path).map(Cow::into_owned)
        }

        fn read_cow(&self, path: &str) -> Option<Cow<'_, [u8]>> {
            if path != "/__thinpack__/data.txt" {
                return None;
            }
            self.reads.fetch_add(1, Ordering::Relaxed);
            if self.owned {
                Some(Cow::Owned(b"hello virtual".to_vec()))
            } else {
                Some(Cow::Borrowed(b"hello virtual"))
            }
        }

        fn stat(&self, path: &str) -> Option<VirtualStat> {
            (path == "/__thinpack__/data.txt").then_some(VirtualStat {
                len: 13,
                is_file: true,
                is_dir: false,
                is_symlink: false,
                ino: 1,
            })
        }

        fn entries(&self, _path: &str) -> Option<Vec<VirtualEntry>> {
            None
        }
    }

    #[test]
    fn open_does_not_eagerly_read_and_caches_only_owned_partial_reads() {
        let borrowed_files = Arc::new(MockFiles {
            reads: AtomicUsize::new(0),
            owned: false,
        });
        let mount = VirtualMount::new(borrowed_files.clone());
        let fd = mount
            .open("/__thinpack__/data.txt")
            .expect("open virtual file");
        assert_eq!(borrowed_files.reads.load(Ordering::Relaxed), 0);
        assert_eq!(mount.len(fd), Some(13));

        let mut head = [0u8; 5];
        assert_eq!(mount.read_at(fd, &mut head, -1.0), Some(5));
        assert_eq!(&head, b"hello");
        assert_eq!(mount.read_to_end_utf8(fd).as_deref(), Some(" virtual"));
        assert!(mount.close(fd));

        let owned_files = Arc::new(MockFiles {
            reads: AtomicUsize::new(0),
            owned: true,
        });
        let owned_mount = VirtualMount::new(owned_files.clone());
        let fd2 = owned_mount
            .open("/__thinpack__/data.txt")
            .expect("open owned");
        assert_eq!(owned_files.reads.load(Ordering::Relaxed), 0);
        assert_eq!(
            owned_mount.read_slice_vec(fd2, 5, -1.0).as_deref(),
            Some(b"hello".as_slice())
        );
        assert_eq!(owned_files.reads.load(Ordering::Relaxed), 1);
        // Subsequent read reuses the cached owned buffer without re-reading.
        assert_eq!(
            owned_mount.read_to_end(fd2).as_deref(),
            Some(b" virtual".as_slice())
        );
        assert_eq!(owned_files.reads.load(Ordering::Relaxed), 1);
    }
}
