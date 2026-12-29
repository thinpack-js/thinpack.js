//! Shared lazy async-op driver for blocking `node:fs` operations.
//!
//! Routing blocking fs ops through one non-generic `DirectOpFuture` avoids
//! generating dozens of per-op `async fn` future state machines, drop glues,
//! and vtables while preserving `#[op2(async(lazy))]` semantics: JS argument
//! conversion runs synchronously before allocating the future, whereas
//! `OpState` lookups and blocking-pool dispatch happen lazily on first poll.

use std::path::PathBuf;

use thinpack_core::spawn_blocking;
use thinpack_core::uv::UV_EROFS;
use thinpack_ops::{
    DirectOpFuture, DirectOpOutput, IntoOpError, JsErrorBox, OpState, SharedOpState, into_qjs_value,
};

use crate::virtual_mount::VirtualMount;

use super::fd::{AsyncFile, async_file};
use super::{errno_error, is_virtual_path};

pub(super) enum FsOutput {
    Unit,
    U32(u32),
    I32(i32),
    String(String),
    Bytes(Vec<u8>),
}

impl FsOutput {
    pub(super) fn into_direct_output(self) -> DirectOpOutput {
        Box::new(move |ctx| match self {
            Self::Unit => into_qjs_value((), ctx),
            Self::U32(value) => into_qjs_value(value, ctx),
            Self::I32(value) => into_qjs_value(value, ctx),
            Self::String(value) => into_qjs_value(value, ctx),
            Self::Bytes(value) => into_qjs_value(value, ctx),
        })
    }
}

pub(super) type BlockingWork = Box<dyn FnOnce() -> Result<FsOutput, JsErrorBox> + Send>;
type PostProcess =
    Box<dyn FnOnce(&OpState, Result<FsOutput, JsErrorBox>) -> Result<FsOutput, JsErrorBox>>;
type LazyPrepare = Box<dyn FnOnce(&OpState) -> Result<FsStep, JsErrorBox>>;

pub(super) enum FsStep {
    Ready(Result<FsOutput, JsErrorBox>),
    Blocking(BlockingWork, Option<PostProcess>),
}

impl FsStep {
    pub(super) const fn ready_ok(output: FsOutput) -> Self {
        Self::Ready(Ok(output))
    }

    pub(super) const fn ready_err(error: JsErrorBox) -> Self {
        Self::Ready(Err(error))
    }

    pub(super) fn blocking_unit(
        work: impl FnOnce() -> Result<(), JsErrorBox> + Send + 'static,
    ) -> Self {
        Self::Blocking(Box::new(move || work().map(|()| FsOutput::Unit)), None)
    }

    pub(super) fn blocking_string(
        work: impl FnOnce() -> Result<String, JsErrorBox> + Send + 'static,
    ) -> Self {
        Self::Blocking(Box::new(move || work().map(FsOutput::String)), None)
    }

    pub(super) fn blocking_bytes(
        work: impl FnOnce() -> Result<Vec<u8>, JsErrorBox> + Send + 'static,
    ) -> Self {
        Self::Blocking(Box::new(move || work().map(FsOutput::Bytes)), None)
    }

    pub(super) fn blocking_then_unit(
        work: impl FnOnce() -> Result<(), JsErrorBox> + Send + 'static,
        finish: impl FnOnce(&OpState, Result<FsOutput, JsErrorBox>) -> Result<FsOutput, JsErrorBox>
        + 'static,
    ) -> Self {
        Self::Blocking(
            Box::new(move || work().map(|()| FsOutput::Unit)),
            Some(Box::new(finish)),
        )
    }
}

enum FsAction {
    Ready(Result<FsOutput, JsErrorBox>),
    HostPath(
        PathBuf,
        Box<dyn FnOnce(PathBuf) -> Result<FsOutput, JsErrorBox> + Send>,
    ),
    HostFd {
        fd: i32,
        virtual_ok: bool,
        work: Box<dyn FnOnce(AsyncFile) -> Result<FsOutput, JsErrorBox> + Send>,
    },
    Lazy(LazyPrepare),
}

#[inline(never)]
fn run_fs_action(state: SharedOpState, action: FsAction) -> DirectOpFuture {
    Box::pin(async move {
        let step = match action {
            FsAction::Ready(result) => FsStep::Ready(result),
            FsAction::HostPath(path, work) => {
                if is_virtual_path(&state.borrow(), &path) {
                    FsStep::Ready(Err(errno_error(UV_EROFS)))
                } else {
                    FsStep::Blocking(Box::new(move || work(path)), None)
                }
            }
            FsAction::HostFd {
                fd,
                virtual_ok,
                work,
            } => {
                if VirtualMount::is_virtual_fd(fd) {
                    FsStep::Ready(if virtual_ok {
                        Ok(FsOutput::Unit)
                    } else {
                        Err(errno_error(UV_EROFS))
                    })
                } else {
                    match async_file(&state.borrow(), fd) {
                        Ok(file) => FsStep::Blocking(Box::new(move || work(file)), None),
                        Err(error) => FsStep::Ready(Err(error)),
                    }
                }
            }
            FsAction::Lazy(prepare) => match prepare(&state.borrow()) {
                Ok(step) => step,
                Err(error) => FsStep::Ready(Err(error)),
            },
        };
        let output = match step {
            FsStep::Ready(result) => result,
            FsStep::Blocking(work, finish) => {
                let result = spawn_blocking(work)
                    .await
                    .map_err(IntoOpError::into_op_error)?;
                match finish {
                    Some(finish) => finish(&state.borrow(), result),
                    None => result,
                }
            }
        }
        .map_err(IntoOpError::into_op_error)?;
        Ok(output.into_direct_output())
    })
}

pub(super) fn ready_err(state: SharedOpState, error: JsErrorBox) -> DirectOpFuture {
    run_fs_action(state, FsAction::Ready(Err(error)))
}

pub(super) fn host_path_unit(
    state: SharedOpState,
    path: PathBuf,
    work: impl FnOnce(PathBuf) -> Result<(), JsErrorBox> + Send + 'static,
) -> DirectOpFuture {
    run_fs_action(
        state,
        FsAction::HostPath(path, Box::new(move |p| work(p).map(|()| FsOutput::Unit))),
    )
}

pub(super) fn host_path_bytes(
    state: SharedOpState,
    path: PathBuf,
    work: impl FnOnce(PathBuf) -> Result<Vec<u8>, JsErrorBox> + Send + 'static,
) -> DirectOpFuture {
    run_fs_action(
        state,
        FsAction::HostPath(path, Box::new(move |p| work(p).map(FsOutput::Bytes))),
    )
}

pub(super) fn host_fd_unit(
    state: SharedOpState,
    fd: i32,
    virtual_ok: bool,
    work: impl FnOnce(AsyncFile) -> Result<(), JsErrorBox> + Send + 'static,
) -> DirectOpFuture {
    run_fs_action(
        state,
        FsAction::HostFd {
            fd,
            virtual_ok,
            work: Box::new(move |file| work(file).map(|()| FsOutput::Unit)),
        },
    )
}

pub(super) fn host_fd_u32(
    state: SharedOpState,
    fd: i32,
    work: impl FnOnce(AsyncFile) -> Result<u32, JsErrorBox> + Send + 'static,
) -> DirectOpFuture {
    run_fs_action(
        state,
        FsAction::HostFd {
            fd,
            virtual_ok: false,
            work: Box::new(move |file| work(file).map(FsOutput::U32)),
        },
    )
}

pub(super) fn lazy_op(
    state: SharedOpState,
    prepare: impl FnOnce(&OpState) -> Result<FsStep, JsErrorBox> + 'static,
) -> DirectOpFuture {
    run_fs_action(state, FsAction::Lazy(Box::new(prepare)))
}

#[cfg(test)]
mod tests {
    use std::borrow::Cow;
    use std::sync::Arc;

    use thinpack_core::uv::{UV_EBADF, UV_EEXIST, UV_EINVAL, UV_ENOENT, UV_EROFS};
    use thinpack_core::{VirtualEntry, VirtualFiles, VirtualStat, js_string_literal};
    use thinpack_engine::{Extension, OpValue, RuntimeCore, Turn};

    use crate::VirtualMount;
    use crate::ops::{FdTable, OPS, WatchRegistry};

    #[cfg(unix)]
    const O_WRONLY_CREAT_TRUNC: i32 = libc::O_WRONLY | libc::O_CREAT | libc::O_TRUNC;
    #[cfg(unix)]
    const O_RDWR_CREAT_TRUNC: i32 = libc::O_RDWR | libc::O_CREAT | libc::O_TRUNC;
    #[cfg(windows)]
    const O_WRONLY_CREAT_TRUNC: i32 = 1 | 0x0100 | 0x0200;
    #[cfg(windows)]
    const O_RDWR_CREAT_TRUNC: i32 = 2 | 0x0100 | 0x0200;

    #[derive(Debug)]
    struct MockVirtualFiles;

    impl VirtualFiles for MockVirtualFiles {
        fn read(&self, path: &str) -> Option<Vec<u8>> {
            matches!(
                path,
                "/__thinpack__/hello.txt" | "/__thinpack__/link.txt" | "/__thinpack__/chain.txt"
            )
            .then(|| b"virtual-data".to_vec())
        }

        fn read_cow(&self, path: &str) -> Option<Cow<'_, [u8]>> {
            self.read(path).map(Cow::Owned)
        }

        fn stat(&self, path: &str) -> Option<VirtualStat> {
            match path {
                "/__thinpack__" => Some(VirtualStat {
                    len: 0,
                    is_file: false,
                    is_dir: true,
                    is_symlink: false,
                    ino: 1,
                }),
                "/__thinpack__/hello.txt"
                | "/__thinpack__/link.txt"
                | "/__thinpack__/chain.txt" => Some(VirtualStat {
                    len: 12,
                    is_file: true,
                    is_dir: false,
                    is_symlink: false,
                    ino: 2,
                }),
                _ => None,
            }
        }

        fn lstat(&self, path: &str) -> Option<VirtualStat> {
            match path {
                "/__thinpack__/link.txt" => Some(VirtualStat {
                    len: "/__thinpack__/hello.txt".len() as u64,
                    is_file: false,
                    is_dir: false,
                    is_symlink: true,
                    ino: 3,
                }),
                "/__thinpack__/chain.txt" => Some(VirtualStat {
                    len: "/__thinpack__/link.txt".len() as u64,
                    is_file: false,
                    is_dir: false,
                    is_symlink: true,
                    ino: 4,
                }),
                _ => self.stat(path),
            }
        }

        fn readlink(&self, path: &str) -> Option<&str> {
            match path {
                "/__thinpack__/link.txt" => Some("/__thinpack__/hello.txt"),
                "/__thinpack__/chain.txt" => Some("/__thinpack__/link.txt"),
                _ => None,
            }
        }

        fn realpath(&self, path: &str) -> Option<String> {
            match path {
                "/__thinpack__" => Some("/__thinpack__".to_owned()),
                "/__thinpack__/hello.txt"
                | "/__thinpack__/link.txt"
                | "/__thinpack__/chain.txt" => Some("/__thinpack__/hello.txt".to_owned()),
                _ => None,
            }
        }

        fn entries(&self, path: &str) -> Option<Vec<VirtualEntry>> {
            (path == "/__thinpack__").then(|| {
                vec![
                    VirtualEntry {
                        name: "chain.txt".to_owned(),
                        is_dir: false,
                        is_symlink: true,
                    },
                    VirtualEntry {
                        name: "hello.txt".to_owned(),
                        is_dir: false,
                        is_symlink: false,
                    },
                    VirtualEntry {
                        name: "link.txt".to_owned(),
                        is_dir: false,
                        is_symlink: true,
                    },
                ]
            })
        }
    }

    fn run_js_with_fs_ops(script: &str) -> OpValue {
        let mut core = RuntimeCore::new().expect("start runtime core");
        let mut ext = Extension::new("test_fs_ops").init_state(|state| {
            state.put(FdTable::default());
            state.put(WatchRegistry::default());
            state.put(VirtualMount::new(Arc::new(MockVirtualFiles)));
        });
        ext.ops = Cow::Borrowed(OPS);
        core.register_extension(ext).expect("register fs ops");

        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_time()
            .build()
            .expect("tokio runtime");
        runtime.block_on(async {
            core.execute_script("<test-fs-async>", script)
                .expect("execute test script");
            loop {
                match core.turn().await.expect("drive event loop") {
                    Turn::Work => {}
                    Turn::Idle => break,
                    Turn::Exit(exit_status) => panic!("unexpected exit {exit_status}"),
                }
            }
            let rejections = core.unhandled_rejections().expect("check rejections");
            assert!(
                rejections.is_empty(),
                "unhandled rejections: {rejections:?}"
            );
            core.evaluate_named("<result>", "globalThis.__result")
                .expect("read test result")
        })
    }

    fn js_test_prelude(dir_lit: &str) -> String {
        let is_unix = cfg!(unix);
        format!(
            r#"
const {{ cancelPromise }} = globalThis.__thinpack;
const {{ ops, registerErrorClass }} = globalThis.__thinpack.core;
class FsError extends Error {{
  constructor(message) {{
    super(message);
    this.name = "FsError";
  }}
}}
registerErrorClass("FsError", FsError);

const ROOT = {dir_lit};
const IS_UNIX = {is_unix};
const O_WRONLY_CREAT_TRUNC = {O_WRONLY_CREAT_TRUNC};
const O_RDWR_CREAT_TRUNC = {O_RDWR_CREAT_TRUNC};
const UV_EROFS = String({UV_EROFS});
const UV_ENOENT = String({UV_ENOENT});
const UV_EINVAL = String({UV_EINVAL});
const UV_EBADF = String({UV_EBADF});
const UV_EEXIST = String({UV_EEXIST});

function bytesToLatin1(bytes) {{
  let out = "";
  for (let i = 0; i < bytes.length; i += 1) {{
    out += String.fromCharCode(bytes[i]);
  }}
  return out;
}}

async function expectReject(promise, expectedName, expectedMsg) {{
  let caught = null;
  try {{
    await promise;
  }} catch (err) {{
    caught = err;
  }}
  if (!caught) {{
    throw new Error(`expected rejection ${{expectedName}}:${{expectedMsg}}, got resolve`);
  }}
  if (expectedName && caught.name !== expectedName) {{
    throw new Error(`expected error name ${{expectedName}}, got ${{caught.name}} (${{caught.message}})`);
  }}
  if (expectedMsg !== undefined && caught.message !== expectedMsg) {{
    throw new Error(`expected message ${{expectedMsg}}, got ${{caught.message}}`);
  }}
}}
"#
        )
    }

    fn run_temp_dir_test(tag: &str, body: &str) {
        let dir = std::env::temp_dir().join(format!("thinpack-fs-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir(&dir).expect("create temp test dir");
        let dir_lit = js_string_literal(dir.to_str().expect("utf8 path"));
        let script = format!(
            "{}\n(async () => {{\n{}\n  globalThis.__result = 'ok';\n}})();",
            js_test_prelude(&dir_lit),
            body
        );
        let value = run_js_with_fs_ops(&script);
        std::fs::remove_dir_all(&dir).expect("cleanup temp test dir");
        assert_eq!(value, OpValue::Text("ok".to_owned()));
    }

    #[test]
    fn async_ops_preserve_lazy_cancellation_arg_validation_and_virtual_root() {
        run_temp_dir_test(
            "lazy-virtual",
            r#"
  // Sync argument validation rejects immediately with TypeError.
  await expectReject(ops.op_fs_unlink_async(123), "TypeError");
  await expectReject(ops.op_fs_chmod_async(null, 0o644), "TypeError");
  await expectReject(ops.op_fs_writev_async(0, "not-an-array", -1), "TypeError");

  // Lazy semantics: cancelling op_fs_unlink_async before first poll aborts without touching disk.
  const keepPath = ROOT + "/keep.txt";
  await ops.op_fs_write_file_async(keepPath, O_WRONLY_CREAT_TRUNC, 0o644, new Uint8Array([65, 66, 67]));
  const pendingUnlink = ops.op_fs_unlink_async(keepPath);
  if (!cancelPromise(pendingUnlink)) {
    throw new Error("expected lazy unlink promise to be cancellable");
  }
  await expectReject(pendingUnlink, "AbortError");
  const stillThere = await ops.op_fs_read_file_async(keepPath, 0);
  if (stillThere.length !== 3 || stillThere[0] !== 65) {
    throw new Error("cancelled lazy unlink still deleted file");
  }

  // Virtual root enforcement & reads.
  if (!ops.op_fs_is_virtual_path("/__thinpack__/hello.txt")) throw new Error("expected virtual path");
  if (ops.op_fs_is_virtual_path("/__thinpack__/../etc")) throw new Error("expected escaped path to be host");
  if (ops.op_fs_is_virtual_path(keepPath)) throw new Error("expected host path");
  await expectReject(ops.op_fs_unlink_async("/__thinpack__/hello.txt"), "FsError", UV_EROFS);
  await expectReject(ops.op_fs_rmdir_async("/__thinpack__"), "FsError", UV_EROFS);
  await expectReject(ops.op_fs_rename_async(keepPath, "/__thinpack__/x"), "FsError", UV_EROFS);
  await expectReject(ops.op_fs_readlink_async("/__thinpack__/hello.txt"), "FsError", UV_EINVAL);
  await expectReject(ops.op_fs_readlink_async("/__thinpack__/nope"), "FsError", UV_ENOENT);
  const vLinkTarget = bytesToLatin1(await ops.op_fs_readlink_async("/__thinpack__/link.txt"));
  if (vLinkTarget !== "/__thinpack__/hello.txt") throw new Error(`bad vreadlink: ${vLinkTarget}`);
  const vChainTarget = bytesToLatin1(await ops.op_fs_readlink_async("/__thinpack__/chain.txt"));
  if (vChainTarget !== "/__thinpack__/link.txt") throw new Error(`bad vchain: ${vChainTarget}`);
  const vChainReal = bytesToLatin1(await ops.op_fs_realpath_async("/__thinpack__/chain.txt"));
  if (vChainReal !== "/__thinpack__/hello.txt") throw new Error(`bad vchain realpath: ${vChainReal}`);
  const vLstatRaw = await ops.op_fs_lstat_async("/__thinpack__/link.txt", false);
  const vLstat = new Float64Array(vLstatRaw.buffer, vLstatRaw.byteOffset, 18);
  if (vLstat[1] !== 0o120777 || vLstat[7] !== 3) throw new Error(`bad vlstat: mode=${vLstat[1]} ino=${vLstat[7]}`);
  const vFollowRaw = await ops.op_fs_stat_async("/__thinpack__/chain.txt", false);
  const vFollow = new Float64Array(vFollowRaw.buffer, vFollowRaw.byteOffset, 18);
  if (vFollow[1] !== 0o100644 || vFollow[8] !== 12) throw new Error(`bad vfollow stat: mode=${vFollow[1]} len=${vFollow[8]}`);
  const vEntries = bytesToLatin1(await ops.op_fs_readdir_async("/__thinpack__", true));
  if (vEntries !== "chain.txt\x00\x03hello.txt\x00\x01link.txt\x00\x03") throw new Error(`bad vdir: ${vEntries}`);
  const vBytes = await ops.op_fs_read_file_async("/__thinpack__/hello.txt", 0);
  if (vBytes.length !== 12) throw new Error(`bad vread len: ${vBytes.length}`);
  const vStat = await ops.op_fs_stat_async("/__thinpack__/hello.txt", false);
  if (vStat.byteLength !== 144) throw new Error(`bad vstat len: ${vStat.byteLength}`);
  const vReal = bytesToLatin1(await ops.op_fs_realpath_async("/__thinpack__/hello.txt"));
  if (vReal !== "/__thinpack__/hello.txt") throw new Error(`bad vreal: ${vReal}`);
  const vStatfs = await ops.op_fs_statfs_async("/__thinpack__");
  if (!vStatfs.startsWith("0\x004096\x00")) throw new Error(`bad vstatfs: ${vStatfs}`);
  const vfd = await ops.op_fs_open_async("/__thinpack__/hello.txt", 0, 0o644);
  await expectReject(ops.op_fs_writev_async(vfd, [new Uint8Array([1])], -1), "FsError", UV_EROFS);
  await expectReject(ops.op_fs_ftruncate_async(vfd, 0), "FsError", UV_EROFS);
  await ops.op_fs_fsync_async(vfd);
  await ops.op_fs_fdatasync_async(vfd);
  const vRead = await ops.op_fs_read_async(vfd, 7, 0);
  if (vRead.length !== 7) throw new Error(`bad vfd read: ${vRead.length}`);
  const vFstat = await ops.op_fs_fstat_async(vfd, false);
  if (vFstat.byteLength !== 144) throw new Error(`bad vfstat: ${vFstat.byteLength}`);
  await ops.op_fs_close_async(vfd);
"#,
        );
    }

    #[test]
    fn async_ops_execute_host_path_and_fd_operations() {
        run_temp_dir_test(
            "host-io",
            r#"
  const keepPath = ROOT + "/keep.txt";
  await ops.op_fs_write_file_async(keepPath, O_WRONLY_CREAT_TRUNC, 0o644, new Uint8Array([65, 66, 67]));

  // Host path, copyFile (incl. COPYFILE_EXCL), times, permissions, links, statfs.
  const sub = ROOT + "/sub/nested";
  await ops.op_fs_mkdir_async(sub, 0o755, true);
  const copied = ROOT + "/copied.txt";
  await ops.op_fs_copy_file_async(keepPath, copied, 0);
  await expectReject(ops.op_fs_copy_file_async(keepPath, copied, 1), "FsError", UV_EEXIST);
  const exclCopy = ROOT + "/copied_excl.txt";
  await ops.op_fs_copy_file_async(keepPath, exclCopy, 1);
  const exclBytes = await ops.op_fs_read_file_async(exclCopy, 0);
  if (exclBytes.length !== 3 || exclBytes[2] !== 67) throw new Error("bad COPYFILE_EXCL copy");

  const moved = ROOT + "/moved.txt";
  await ops.op_fs_rename_async(exclCopy, moved);
  const linked = ROOT + "/linked.txt";
  await ops.op_fs_link_async(moved, linked);
  await ops.op_fs_chmod_async(moved, 0o600);
  await ops.op_fs_utimes_async(moved, 1700000000, 1700000000);
  await expectReject(ops.op_fs_utimes_async(moved, Number.NaN, 0), "FsError", UV_EINVAL);
  await ops.op_fs_access_async(moved, 0);
  const tmpDir = await ops.op_fs_mkdtemp_async(ROOT + "/tmp-");
  await ops.op_fs_rmdir_async(tmpDir);
  const hostStatfs = await ops.op_fs_statfs_async(ROOT);
  if (hostStatfs.split("\0").length !== 8) throw new Error(`bad statfs: ${hostStatfs}`);

  if (IS_UNIX) {
    const sym = ROOT + "/sym.txt";
    await ops.op_fs_symlink_async(moved, sym);
    const target = bytesToLatin1(await ops.op_fs_readlink_async(sym));
    if (target !== moved) throw new Error(`bad readlink: ${target}`);
    const lstat = await ops.op_fs_lstat_async(sym, false);
    if (lstat.byteLength !== 144) throw new Error("bad lstat");
    await ops.op_fs_lutimes_async(sym, 1700000000, 1700000000);
    await ops.op_fs_chown_async(moved, -1, -1);
    await ops.op_fs_lchown_async(sym, -1, -1);
    await ops.op_fs_unlink_async(sym);
  }

  // Async fd open/write/writev/read/read_fd/ftruncate/fchmod/fchown/futimes/fsync/fdatasync/close.
  const ioPath = ROOT + "/io.bin";
  const fd = await ops.op_fs_open_async(ioPath, O_RDWR_CREAT_TRUNC, 0o644);
  const w1 = await ops.op_fs_write_async(fd, new Uint8Array([1, 2, 3, 4]), 0);
  const w2 = await ops.op_fs_writev_async(fd, [new Uint8Array([5, 6]), new Uint8Array([7, 8])], 4);
  if (w1 !== 4 || w2 !== 4) throw new Error(`bad writes: ${w1}, ${w2}`);
  await ops.op_fs_fsync_async(fd);
  await ops.op_fs_fdatasync_async(fd);
  await ops.op_fs_fchmod_async(fd, 0o640);
  if (IS_UNIX) {
    await ops.op_fs_fchown_async(fd, -1, -1);
  }
  await ops.op_fs_futimes_async(fd, 1700000000, 1700000000);
  await expectReject(ops.op_fs_futimes_async(-1, Number.NaN, 0), "FsError", UV_EINVAL);
  await ops.op_fs_ftruncate_async(fd, 6);
  const rPart = await ops.op_fs_read_async(fd, 10, 0);
  if (rPart.length !== 6 || rPart[5] !== 6) throw new Error(`bad read: ${rPart.length}`);
  const rAll = await ops.op_fs_read_fd_async(fd);
  if (rAll.length !== 6) throw new Error(`bad read_fd: ${rAll.length}`);
  await ops.op_fs_close_async(fd);
  await expectReject(ops.op_fs_close_async(999999), "FsError", UV_EBADF);
  await ops.op_fs_rm_async(ROOT + "/sub", true);
"#,
        );
    }

    #[cfg(target_os = "linux")]
    fn js_binding_test_harness(dir_lit: &str) -> String {
        let binding_fs_src = js_string_literal(include_str!("../binding_fs.js"));
        let binding_fs_dir_src = js_string_literal(include_str!("../binding_fs_dir.js"));
        format!(
            r#"
const {{ ops }} = globalThis.__thinpack.core;
const ROOT = {dir_lit};
const O_WRONLY_CREAT_TRUNC = {O_WRONLY_CREAT_TRUNC};
const UV_EINVAL = String({UV_EINVAL});
const BINDING_FS_SRC = {binding_fs_src};
const BINDING_FS_DIR_SRC = {binding_fs_dir_src};

function bytesToLatin1(bytes) {{
  let out = "";
  for (let i = 0; i < bytes.length; i += 1) {{
    out += String.fromCharCode(bytes[i]);
  }}
  return out;
}}

function toHex(bytes) {{
  let out = "";
  for (let i = 0; i < bytes.length; i += 1) {{
    out += bytes[i].toString(16).padStart(2, "0");
  }}
  return out;
}}

function utf8Bytes(str) {{
  const out = [];
  for (let i = 0; i < str.length; i += 1) {{
    out.push(str.charCodeAt(i) & 0xff);
  }}
  return new Uint8Array(out);
}}

class TestBuffer extends Uint8Array {{
  static from(value, byteOffset, length) {{
    if (typeof value === "string") {{
      return new TestBuffer(utf8Bytes(value));
    }}
    if (value instanceof ArrayBuffer) {{
      return new TestBuffer(value, byteOffset, length);
    }}
    const copy = new TestBuffer(value.byteLength);
    copy.set(new Uint8Array(value.buffer, value.byteOffset, value.byteLength));
    return copy;
  }}
  static concat(list) {{
    let total = 0;
    for (const item of list) total += item.byteLength;
    const out = new TestBuffer(total);
    let offset = 0;
    for (const item of list) {{
      out.set(item, offset);
      offset += item.byteLength;
    }}
    return out;
  }}
  static isEncoding(enc) {{
    return enc === "utf8" || enc === "utf-8" || enc === "hex" || enc === "latin1";
  }}
  toString(encoding = "utf8") {{
    if (encoding === "hex") return toHex(this);
    return bytesToLatin1(this);
  }}
}}

ops.op_binding_utf8_decode = (bytes) => bytesToLatin1(bytes);

class UVException extends Error {{
  constructor({{ errno, syscall, path, dest }}) {{
    super(`${{syscall}} ${{errno}}`);
    this.errno = errno;
    this.syscall = syscall;
    this.path = path;
    this.dest = dest;
  }}
}}

const modules = {{
  "node:buffer": {{ Buffer: TestBuffer }},
  "node:thinpack/internal/errors": {{ UVException, codes: {{ ERR_DIR_CLOSED: Error, ERR_NOT_IMPLEMENTED: Error }} }},
  "node:timers": {{ setTimeout: (fn) => fn() }},
}};
const loadModule = (src) => {{
  const mod = {{ exports: {{}} }};
  const fn = new Function("require", "module", "exports", src);
  fn((id) => modules[id], mod, mod.exports);
  return mod.exports;
}};
const binding = loadModule(BINDING_FS_SRC);
modules["node:thinpack/internal/binding/fs"] = binding;
const dirBinding = loadModule(BINDING_FS_DIR_SRC);
"#
        )
    }

    #[cfg(target_os = "linux")]
    const NON_UTF8_BINDING_BODY: &str = r#"
(async () => {
  const EXPECTED_HEX = "6261645fff5f6e616d652e747874";
  const SUB_HEX = "7375625ffe";
  const NESTED_HEX = "6e65737465645ffd2e747874";
  const NESTED_REL_HEX = "7375625ffe2f6e65737465645ffd2e747874";
  const rootBuf = TestBuffer.from(ROOT);
  const slash = TestBuffer.from("/");

  // 1. op_fs_readdir sync & async return exact raw bytes with 0xff (no U+FFFD).
  const rawSync = ops.op_fs_readdir(ROOT, false);
  const rawAsync = await ops.op_fs_readdir_async(ROOT, false);
  if (toHex(rawSync) !== `${EXPECTED_HEX}00${SUB_HEX}00`) {
    throw new Error(`bad op_fs_readdir sync: ${toHex(rawSync)}`);
  }
  if (toHex(rawAsync) !== toHex(rawSync)) {
    throw new Error(`bad op_fs_readdir async: ${toHex(rawAsync)}`);
  }

  // 2. binding.readdir(..., "buffer") sync & async preserve exact bytes.
  const entriesSync = binding.readdir(ROOT, "buffer", false);
  if (entriesSync.length !== 2 || toHex(entriesSync[0]) !== EXPECTED_HEX) {
    throw new Error(`bad binding.readdir sync: ${entriesSync.map(toHex)}`);
  }
  const entriesAsync = await binding.readdir(ROOT, "buffer", false, binding.kUsePromises);
  if (entriesAsync.length !== 2 || toHex(entriesAsync[0]) !== EXPECTED_HEX) {
    throw new Error(`bad binding.readdir async: ${entriesAsync.map(toHex)}`);
  }

  // 3. binding.readdirRecursive(..., "buffer") descends into non-UTF-8 subdir.
  const recSync = binding.readdirRecursive(ROOT, "buffer", false);
  if (!recSync.some((b) => toHex(b) === NESTED_REL_HEX)) {
    throw new Error(`bad recursive sync: ${recSync.map(toHex)}`);
  }
  const recAsync = await binding.readdirRecursive(ROOT, "buffer", false, binding.kUsePromises);
  if (!recAsync.some((b) => toHex(b) === NESTED_REL_HEX)) {
    throw new Error(`bad recursive async: ${recAsync.map(toHex)}`);
  }

  // 4. opendirSync & opendir return exact raw Buffer entry names (including opening a non-UTF-8 dir).
  const subPath = TestBuffer.concat([rootBuf, slash, entriesSync[1]]);
  const subDh = dirBinding.opendirSync(subPath);
  const subRead = subDh.read("buffer", 32);
  if (toHex(subRead[0]) !== NESTED_HEX || subRead[1] !== 1) {
    throw new Error(`bad opendirSync on non-utf8 dir: ${toHex(subRead[0])} type=${subRead[1]}`);
  }
  subDh.close();
  const dhAsync = await new Promise((resolve, reject) => {
    dirBinding.opendir(ROOT, "buffer", {
      oncomplete: (err, handle) => (err ? reject(err) : resolve(handle)),
    });
  });
  const readAsync = await new Promise((resolve, reject) => {
    dhAsync.read("buffer", 32, {
      oncomplete: (err, value) => (err ? reject(err) : resolve(value)),
    });
  });
  if (toHex(readAsync[0]) !== EXPECTED_HEX || readAsync[1] !== 1) {
    throw new Error(`bad opendir async: ${toHex(readAsync[0])} type=${readAsync[1]}`);
  }
  dhAsync.close();

  // 5. stat, lstat, statfs, access, exists, isVirtualPath, realpath, open/read/write, watch on raw Buffer & subarray path.
  const filePath = TestBuffer.concat([rootBuf, slash, entriesSync[0]]);
  const padded = new Uint8Array(filePath.byteLength + 6);
  padded.set(filePath, 3);
  const slicedPath = padded.subarray(3, 3 + filePath.byteLength);
  if (!binding.existsSync(slicedPath)) throw new Error("existsSync failed on subarray non-utf8 path");
  if (binding.isVirtualPath(slicedPath)) throw new Error("non-utf8 path cannot be virtual");
  binding.access(slicedPath, 0);
  await binding.access(slicedPath, 0, binding.kUsePromises);

  const stSync = binding.stat(slicedPath, false);
  if (stSync[8] !== 12) throw new Error(`bad stat size: ${stSync[8]}`);
  const stAsync = await binding.stat(slicedPath, false, binding.kUsePromises);
  if (stAsync[8] !== 12) throw new Error(`bad async stat size: ${stAsync[8]}`);
  const lstSync = binding.lstat(filePath, false);
  if (lstSync[8] !== 12) throw new Error(`bad lstat size: ${lstSync[8]}`);
  const sfs = binding.statfs(filePath, false);
  if (sfs.length !== 8) throw new Error(`bad statfs len: ${sfs.length}`);

  const realSync = binding.realpath(filePath, "buffer");
  if (!toHex(realSync).endsWith(`2f${EXPECTED_HEX}`)) {
    throw new Error(`bad realpath sync: ${toHex(realSync)}`);
  }
  const realAsync = await binding.realpath(filePath, "buffer", binding.kUsePromises);
  if (toHex(realAsync) !== toHex(realSync)) {
    throw new Error(`bad realpath async: ${toHex(realAsync)}`);
  }

  const fd = binding.open(slicedPath, 0, 0o644);
  const buf = new Uint8Array(12);
  const n = binding.read(fd, buf, 0, 12, 0);
  binding.close(fd);
  if (n !== 12 || bytesToLatin1(buf) !== "raw-bytes-ok") {
    throw new Error(`bad open/read sync: ${n} ${bytesToLatin1(buf)}`);
  }
  const asyncRead = await ops.op_fs_read_file_async(slicedPath, 0);
  if (bytesToLatin1(asyncRead) !== "raw-bytes-ok") {
    throw new Error(`bad read_file_async: ${bytesToLatin1(asyncRead)}`);
  }

  const watchId = ops.op_fs_watch_start(subPath, false);
  ops.op_fs_watch_close(watchId);

  // 6. symlink + readlink + lchown + lutimes + chmod + chown + utimes on non-UTF-8 paths.
  const linkPath = TestBuffer.concat([rootBuf, slash, new Uint8Array([0x6c, 0x6e, 0x5f, 0xfc])]);
  binding.symlink(filePath, linkPath, 0);
  const rlSync = binding.readlink(linkPath, "buffer");
  if (toHex(rlSync) !== toHex(filePath)) throw new Error(`bad readlink sync: ${toHex(rlSync)}`);
  const rlAsync = await binding.readlink(linkPath, "buffer", binding.kUsePromises);
  if (toHex(rlAsync) !== toHex(filePath)) throw new Error(`bad readlink async: ${toHex(rlAsync)}`);
  binding.lutimes(linkPath, 1700000000, 1700000000);
  binding.lchown(linkPath, -1, -1);
  binding.chmod(filePath, 0o600);
  binding.chown(filePath, -1, -1);
  binding.utimes(filePath, 1700000000, 1700000000);
  binding.unlink(linkPath);

  // 7. mkdtemp with non-UTF-8 prefix (sync & async) + rmdir.
  const tmpPrefix = TestBuffer.concat([rootBuf, slash, new Uint8Array([0x74, 0x6d, 0x70, 0x5f, 0xfb, 0x5f])]);
  const tmpSync = binding.mkdtemp(tmpPrefix, "buffer");
  if (!toHex(tmpSync).startsWith(toHex(tmpPrefix))) {
    throw new Error(`bad mkdtemp sync: ${toHex(tmpSync)}`);
  }
  binding.rmdir(tmpSync);
  const tmpAsync = await binding.mkdtemp(tmpPrefix, "buffer", binding.kUsePromises);
  if (!toHex(tmpAsync).startsWith(toHex(tmpPrefix))) {
    throw new Error(`bad mkdtemp async: ${toHex(tmpAsync)}`);
  }
  await binding.rmdir(tmpAsync, binding.kUsePromises);

  // 8. copyFile, link, rename, unlink, write_file_async, rm on raw Buffer paths.
  const copiedPath = TestBuffer.concat([rootBuf, slash, new Uint8Array([0x63, 0x70, 0x5f, 0xfa])]);
  binding.copyFile(filePath, copiedPath, 0);
  const hardLinkPath = TestBuffer.concat([rootBuf, slash, new Uint8Array([0x68, 0x6c, 0x5f, 0xf9])]);
  binding.link(copiedPath, hardLinkPath);
  const renamedPath = TestBuffer.concat([rootBuf, slash, new Uint8Array([0x6d, 0x76, 0x5f, 0xf8])]);
  binding.rename(filePath, renamedPath);
  if (binding.existsSync(filePath) || !binding.existsSync(renamedPath)) {
    throw new Error("rename failed on non-utf8 path");
  }
  binding.unlink(renamedPath);
  if (binding.existsSync(renamedPath)) {
    throw new Error("unlink failed on non-utf8 path");
  }
  await ops.op_fs_unlink_async(copiedPath);
  await ops.op_fs_unlink_async(hardLinkPath);
  const writtenPath = TestBuffer.concat([rootBuf, slash, new Uint8Array([0x77, 0x72, 0x5f, 0xf7])]);
  await ops.op_fs_write_file_async(writtenPath, O_WRONLY_CREAT_TRUNC, 0o644, new Uint8Array([120, 121]));
  await ops.op_fs_rm_async(writtenPath, false);

  // 9. Reject non-path OpValue in sync ops with UV_EINVAL.
  let badErr = null;
  try {
    ops.op_fs_open(123, 0, 0o644);
  } catch (err) {
    badErr = err;
  }
  if (!badErr || badErr.name !== "FsError" || badErr.message !== UV_EINVAL) {
    throw new Error(`expected FsError:${UV_EINVAL}, got ${badErr}`);
  }

  globalThis.__result = "ok";
})();
"#;

    #[cfg(target_os = "linux")]
    #[test]
    fn non_utf8_paths_preserve_raw_bytes_across_ops_and_bindings() {
        use std::ffi::OsStr;
        use std::os::unix::ffi::OsStrExt as _;

        let dir =
            std::env::temp_dir().join(format!("thinpack-fs-nonutf8-js-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir(&dir).expect("create temp test dir");
        std::fs::write(
            dir.join(OsStr::from_bytes(b"bad_\xff_name.txt")),
            b"raw-bytes-ok",
        )
        .expect("write non-utf8 file");
        let sub = dir.join(OsStr::from_bytes(b"sub_\xfe"));
        std::fs::create_dir(&sub).expect("create non-utf8 subdir");
        std::fs::write(sub.join(OsStr::from_bytes(b"nested_\xfd.txt")), b"nested")
            .expect("write nested non-utf8 file");

        let dir_lit = js_string_literal(dir.to_str().expect("utf8 root dir"));
        let script = format!(
            "{}\n{}",
            js_binding_test_harness(&dir_lit),
            NON_UTF8_BINDING_BODY
        );
        let value = run_js_with_fs_ops(&script);
        std::fs::remove_dir_all(&dir).expect("cleanup temp test dir");
        assert_eq!(value, OpValue::Text("ok".to_owned()));
    }
}
