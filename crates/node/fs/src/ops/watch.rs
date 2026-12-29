use std::cell::RefCell;
use std::path::{Component, Path, PathBuf};
use std::rc::Rc;

use rustc_hash::FxHashMap;
use thinpack_core::uv::{UV_EINVAL, UV_ENOENT, UV_ENOSPC, UV_ENOTSUP};
use thinpack_ops::{JsErrorBox, OpState, OpValue, op2};
use tokio::sync::{Mutex, mpsc};

use super::{errno_error, fs_error, path_from_op_value, payload_mount};

struct Watch {
    rx: Rc<Mutex<mpsc::UnboundedReceiver<String>>>,
    _watcher: notify::RecommendedWatcher,
}

#[derive(Default)]
pub(crate) struct WatchRegistry(RefCell<FxHashMap<u32, Watch>>);

impl WatchRegistry {
    fn insert(&self, id: u32, watch: Watch) {
        self.0.borrow_mut().insert(id, watch);
    }

    fn receiver(&self, id: u32) -> Option<Rc<Mutex<mpsc::UnboundedReceiver<String>>>> {
        self.0.borrow().get(&id).map(|watch| Rc::clone(&watch.rx))
    }

    fn remove(&self, id: u32) -> Option<Watch> {
        self.0.borrow_mut().remove(&id)
    }
}

static WATCHES: thinpack_core::IdCounter = thinpack_core::IdCounter::new();

#[op2]
pub(super) fn op_fs_watch_start(
    state: &OpState,
    path: OpValue,
    recursive: bool,
) -> Result<u32, JsErrorBox> {
    let path = path_from_op_value(path)?;
    if let Some((mount, virtual_path)) = payload_mount(state, &path) {
        return if mount.stat(&virtual_path).is_some() {
            Err(errno_error(UV_ENOTSUP))
        } else {
            Err(errno_error(UV_ENOENT))
        };
    }
    let watch = start_watch(&path, recursive)?;
    let id = WATCHES.next();
    state.borrow::<WatchRegistry>().insert(id, watch);
    Ok(id)
}

fn normalize_watch_root(path: &Path) -> (PathBuf, Option<PathBuf>) {
    let absolute = if path.is_absolute() {
        path.to_path_buf()
    } else {
        std::env::current_dir().map_or_else(|_| path.to_path_buf(), |cwd| cwd.join(path))
    };
    // Strip `.` segments without lexically collapsing `..` across potential symlinks.
    let mut watch_root = PathBuf::new();
    for component in absolute.components() {
        if !matches!(component, Component::CurDir) {
            watch_root.push(component.as_os_str());
        }
    }
    if watch_root.as_os_str().is_empty() {
        watch_root = absolute;
    }
    let canonical_root = std::fs::canonicalize(path)
        .ok()
        .filter(|canonical| canonical != &watch_root);
    (watch_root, canonical_root)
}

fn start_watch(path: &Path, recursive: bool) -> Result<Watch, JsErrorBox> {
    use notify::Watcher as _;

    if path.as_os_str().is_empty() {
        return Err(errno_error(UV_ENOENT));
    }

    let (tx, rx) = mpsc::unbounded_channel();
    let (watch_root, canonical_root) = normalize_watch_root(path);
    let watching_file = std::fs::metadata(&watch_root).is_ok_and(|meta| meta.is_file());
    let callback_root = watch_root.clone();
    let watched_name = watch_root
        .file_name()
        .map_or_default(|name| name.to_string_lossy().into_owned());

    let mut watcher = notify::recommended_watcher(move |event: notify::Result<notify::Event>| {
        let Ok(event) = event else {
            return;
        };
        let Some(kind) = event_kind(event.kind, watching_file) else {
            return;
        };
        let payload = encode_event_batch(
            kind,
            &event.paths,
            &callback_root,
            canonical_root.as_deref(),
            recursive,
            &watched_name,
        );
        if !payload.is_empty() {
            let _ = tx.send(payload);
        }
    })
    .map_err(watcher_error)?;

    let mode = if recursive {
        notify::RecursiveMode::Recursive
    } else {
        notify::RecursiveMode::NonRecursive
    };
    watcher.watch(&watch_root, mode).map_err(watcher_error)?;

    Ok(Watch {
        rx: Rc::new(Mutex::new(rx)),
        _watcher: watcher,
    })
}

fn event_name<'a>(
    changed: &'a Path,
    watch_root: &Path,
    canonical_root: Option<&Path>,
    recursive: bool,
) -> Option<&'a Path> {
    if recursive {
        if let Ok(relative) = changed.strip_prefix(watch_root)
            && !relative.as_os_str().is_empty()
        {
            return Some(relative);
        }
        if let Some(canonical) = canonical_root
            && let Ok(relative) = changed.strip_prefix(canonical)
            && !relative.as_os_str().is_empty()
        {
            return Some(relative);
        }
    }
    changed.file_name().map(Path::new)
}

fn encode_event_batch(
    kind: &str,
    paths: &[PathBuf],
    watch_root: &Path,
    canonical_root: Option<&Path>,
    recursive: bool,
    watched_name: &str,
) -> String {
    let mut payload = String::new();
    for changed in paths {
        let Some(name) = event_name(changed, watch_root, canonical_root, recursive) else {
            continue;
        };
        if !payload.is_empty() {
            payload.push('\0');
        }
        payload.push_str(kind);
        payload.push('\0');
        payload.push_str(&name.to_string_lossy());
    }
    if payload.is_empty() && !watched_name.is_empty() {
        payload.reserve(kind.len() + 1 + watched_name.len());
        payload.push_str(kind);
        payload.push('\0');
        payload.push_str(watched_name);
    }
    payload
}

const fn event_kind(kind: notify::EventKind, watching_file: bool) -> Option<&'static str> {
    use notify::EventKind;
    use notify::event::{ModifyKind, RenameMode};

    #[cfg(not(target_os = "macos"))]
    let _ = watching_file;

    match kind {
        // Access events (opens and closes) are not changes. Inotify reports a rename as
        // separate `From` and `To` events and then repeats both together as `Both`; the
        // first two already carry every changed name.
        EventKind::Access(_) | EventKind::Modify(ModifyKind::Name(RenameMode::Both)) => None,
        // On macOS, FSEvents coalesces recent `ITEM_CREATED` flags with subsequent writes
        // when watching an already-existing file, emitting a spurious `Create` before
        // `Modify`. Deletions and renames still arrive as `Remove` or `Modify(Name(_))`,
        // matching libuv's `EVFILT_VNODE` single-file watcher.
        #[cfg(target_os = "macos")]
        EventKind::Create(_) if watching_file => None,
        EventKind::Create(_) | EventKind::Remove(_) | EventKind::Modify(ModifyKind::Name(_)) => {
            Some("rename")
        }
        EventKind::Modify(_) | EventKind::Any | EventKind::Other => Some("change"),
    }
}

fn watcher_error(error: notify::Error) -> JsErrorBox {
    match error.kind {
        notify::ErrorKind::PathNotFound => errno_error(UV_ENOENT),
        notify::ErrorKind::MaxFilesWatch => errno_error(UV_ENOSPC),
        notify::ErrorKind::InvalidConfig(_) | notify::ErrorKind::WatchNotFound => {
            errno_error(UV_EINVAL)
        }
        notify::ErrorKind::Io(io_error) => fs_error(io_error),
        // Everything else — `Generic`, the FSEvents `WatchStartFailed`, and whatever notify adds
        // next — is an opaque backend failure with no errno of its own.
        _ => errno_error(UV_EINVAL),
    }
}

#[op2(async(lazy))]
#[string]
pub(super) async fn op_fs_watch_wait(state: Rc<RefCell<OpState>>, #[smi] id: u32) -> String {
    let Some(rx) = state.borrow().borrow::<WatchRegistry>().receiver(id) else {
        return String::new();
    };
    let mut rx = rx.lock().await;
    let Some(mut payload) = rx.recv().await else {
        return String::new();
    };
    while let Ok(more) = rx.try_recv() {
        payload.push('\0');
        payload.push_str(&more);
    }
    payload
}

#[op2]
pub(super) fn op_fs_watch_close(state: &OpState, #[smi] id: u32) {
    drop(state.borrow::<WatchRegistry>().remove(id));
}

#[cfg(test)]
mod tests {
    use std::io;
    use std::path::{Path, PathBuf};
    use std::time::Duration;

    use thinpack_core::uv::{UV_EINVAL, UV_ENOENT, UV_ENOSPC, io_error_to_uv};

    use super::{WatchRegistry, encode_event_batch, start_watch, watcher_error};

    #[test]
    fn watcher_error_uses_portable_uv_codes() {
        assert_eq!(
            watcher_error(notify::Error::new(notify::ErrorKind::PathNotFound)).get_message(),
            UV_ENOENT.to_string()
        );
        assert_eq!(
            watcher_error(notify::Error::new(notify::ErrorKind::MaxFilesWatch)).get_message(),
            UV_ENOSPC.to_string()
        );
        assert_eq!(
            watcher_error(notify::Error::new(notify::ErrorKind::WatchNotFound)).get_message(),
            UV_EINVAL.to_string()
        );
        let io_err = io::Error::new(io::ErrorKind::PermissionDenied, "denied");
        let expected = io_error_to_uv(&io_err).to_string();
        assert_eq!(
            watcher_error(notify::Error::io(io_err)).get_message(),
            expected
        );
    }

    #[test]
    fn encode_event_batch_handles_multiple_paths_and_fallback() {
        let root = PathBuf::from("/tmp/root");
        assert_eq!(
            encode_event_batch(
                "rename",
                &[
                    PathBuf::from("/tmp/root/a.txt"),
                    PathBuf::from("/tmp/root/b.txt")
                ],
                &root,
                None,
                false,
                "root"
            ),
            "rename\0a.txt\0rename\0b.txt"
        );
        assert_eq!(
            encode_event_batch("change", &[], &root, None, false, "watched"),
            "change\0watched"
        );
        assert_eq!(
            encode_event_batch("change", &[], &root, None, false, ""),
            ""
        );
    }

    #[test]
    fn encode_event_batch_keeps_relative_paths_for_recursive_watches() {
        let root = PathBuf::from("/tmp/root");
        let canonical = PathBuf::from("/private/tmp/root");
        assert_eq!(
            encode_event_batch(
                "rename",
                &[
                    PathBuf::from("/tmp/root/sub/file.txt"),
                    PathBuf::from("/tmp/root/renamed/file.txt")
                ],
                &root,
                Some(&canonical),
                true,
                "root"
            ),
            "rename\0sub/file.txt\0rename\0renamed/file.txt"
        );
        assert_eq!(
            encode_event_batch(
                "change",
                &[PathBuf::from("/private/tmp/root/a/b.txt")],
                &root,
                Some(&canonical),
                true,
                "root"
            ),
            "change\0a/b.txt"
        );
        assert_eq!(
            encode_event_batch(
                "rename",
                &[PathBuf::from("/tmp/root")],
                &root,
                None,
                true,
                "root"
            ),
            "rename\0root"
        );

        let (resolved, _) = super::normalize_watch_root(Path::new("."));
        assert!(resolved.is_absolute());
        let expected_relative = PathBuf::from("nested").join("leaf.txt");
        assert_eq!(
            encode_event_batch(
                "change",
                &[resolved.join(&expected_relative)],
                &resolved,
                None,
                true,
                "root"
            ),
            format!("change\0{}", expected_relative.display())
        );
    }

    #[test]
    fn start_watch_rejects_empty_path() {
        let err = start_watch(Path::new(""), false)
            .err()
            .expect("empty path must fail with ENOENT");
        assert_eq!(err.get_message(), UV_ENOENT.to_string());
    }

    #[test]
    fn watch_delivers_events_and_closes_channel_on_drop() {
        let dir = std::env::temp_dir().join(format!("thinpack-fs-watch-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir(&dir).expect("create temp watch dir");

        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_time()
            .build()
            .expect("build current-thread tokio runtime");

        let registry = WatchRegistry::default();
        let watch = start_watch(&dir, false).expect("start watch");
        registry.insert(1, watch);
        let rx = registry.receiver(1).expect("watch registered");

        let file = dir.join("probe.txt");
        std::fs::write(&file, b"hi").expect("write watched file");

        runtime.block_on(async {
            let received = tokio::time::timeout(Duration::from_secs(5), async {
                let mut guard = rx.lock().await;
                loop {
                    let payload = guard
                        .recv()
                        .await
                        .expect("watch channel unexpectedly closed before event");
                    if payload.contains("probe.txt") {
                        return payload;
                    }
                }
            })
            .await
            .expect("watch event did not arrive before timeout");
            assert!(
                received.contains("probe.txt"),
                "expected probe.txt in payload: {received:?}"
            );

            // Closing the watch drops the watcher & sender, ending the receiver stream.
            drop(registry.remove(1));
            assert!(registry.receiver(1).is_none());

            let closed = tokio::time::timeout(Duration::from_secs(5), async {
                let mut guard = rx.lock().await;
                while guard.recv().await.is_some() {}
            })
            .await;
            assert!(closed.is_ok(), "watch channel did not close after drop");
        });

        drop(rx);
        std::fs::remove_dir_all(&dir).expect("cleanup watch dir");
    }
}
