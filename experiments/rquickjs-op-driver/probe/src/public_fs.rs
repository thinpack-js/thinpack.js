use std::{cell::RefCell, collections::BTreeMap, fs::File, io::{self, Read, Write}, os::fd::AsRawFd, rc::Rc, sync::Arc};
use rquickjs::{Ctx, Exception, Object, Result, function::Func};
use thinpack_vfs::Vfs;
use crate::virtual_mount::VirtualMount;

#[derive(Default)]
struct HostFiles(RefCell<BTreeMap<i32, File>>);

fn fs_error(ctx: &Ctx<'_>, errno: i32) -> rquickjs::Error {
    let Ok(error) = Exception::from_message(ctx.clone(), &(-errno).to_string()) else {
        return rquickjs::Error::Exception;
    };
    if let Err(error) = error.as_object().set("name", "FsError") { return error; }
    ctx.throw(error.into_value())
}

fn io_error(ctx: &Ctx<'_>, error: io::Error) -> rquickjs::Error {
    fs_error(ctx, error.raw_os_error().unwrap_or(5))
}

pub(crate) fn install(ctx: &Ctx<'_>, files: Arc<Vfs>) -> Result<()> {
    let ops: Object = ctx.eval("__thinpack.ops")?;
    use rquickjs::{String as JsString, TypedArray};
    ops.set("op_binding_utf8_length", Func::from(|ctx: Ctx<'_>, value: JsString<'_>| {
        prefix(ctx, value, usize::MAX).map(|bytes| bytes.len())
    }))?;
    ops.set("op_binding_utf8_write", Func::from(|ctx: Ctx<'_>, dst: TypedArray<'_, u8>, offset: usize, len: usize, value: JsString<'_>| {
        let raw = dst.as_raw().ok_or_else(|| Exception::throw_type(&ctx, "detached buffer"))?;
        let start = offset.min(raw.len());
        let bytes = prefix(ctx, value, len.min(raw.len() - start))?;
        unsafe { std::ptr::copy_nonoverlapping(bytes.as_ptr(), raw.as_ptr().cast::<u8>().add(start), bytes.len()); }
        Ok::<_, rquickjs::Error>(bytes.len())
    }))?;
    ops.set("op_binding_utf8_slice", Func::from(|ctx: Ctx<'_>, src: TypedArray<'_, u8>, start: usize, end: usize| {
        let bytes = unsafe { src.as_bytes() }.ok_or_else(|| Exception::throw_type(&ctx, "detached buffer"))?;
        let start = start.min(bytes.len());
        Ok::<_, rquickjs::Error>(String::from_utf8_lossy(&bytes[start..end.clamp(start, bytes.len())]).into_owned())
    }))?;
    ops.set("op_binding_hex_slice", Func::from(|ctx: Ctx<'_>, src: TypedArray<'_, u8>, start: usize, end: usize| {
        let bytes = unsafe { src.as_bytes() }.ok_or_else(|| Exception::throw_type(&ctx, "detached buffer"))?;
        let start = start.min(bytes.len());
        let end = end.clamp(start, bytes.len());
        let mut out = String::with_capacity((end - start) * 2);
        let digits = b"0123456789abcdef";
        for byte in &bytes[start..end] {
            out.push(char::from(digits[usize::from(byte >> 4)]));
            out.push(char::from(digits[usize::from(byte & 0x0f)]));
        }
        Ok::<_, rquickjs::Error>(out)
    }))?;
    let mount = Rc::new(VirtualMount::new(files.clone()));
    let host = Rc::new(HostFiles::default());
    for (name, follow) in [("op_fs_stat", true), ("op_fs_lstat", false)] {
        let files = files.clone();
        ops.set(name, Func::from(move |ctx: Ctx<'_>, path: String| {
            if let Some(stat) = virtual_stats(&files, &path) {
                return Ok(stat);
            }
            let metadata = if follow { std::fs::metadata(path) } else { std::fs::symlink_metadata(path) };
            metadata.map(|meta| encode_stats(&meta)).map_err(|err| io_error(&ctx, err))
        }))?;
    }

    let (vfs, local) = (mount.clone(), host.clone());
    ops.set("op_fs_open", Func::from(move |ctx: Ctx<'_>, path: String, flags: i32, mode: u32| {
        if std::path::Path::new(&path).starts_with(thinpack_vfs::ROOT) {
            if !crate::fs_host::read_only(flags) { return Err(fs_error(&ctx, libc::EROFS)); }
            return vfs.open(&path).ok_or_else(|| fs_error(&ctx, 2));
        }
        let file = crate::fs_host::open(&path, flags, mode).map_err(|e| io_error(&ctx, e))?;
        let fd = file.as_raw_fd();
        local.0.borrow_mut().insert(fd, file);
        Ok(fd)
    }))?;
    let (vfs, local) = (mount.clone(), host.clone());
    ops.set("op_fs_read_all_utf8", Func::from(move |ctx: Ctx<'_>, fd: i32| {
        let bytes = if VirtualMount::is_virtual_fd(fd) {
            vfs.read_to_end(fd).ok_or_else(|| fs_error(&ctx, 9))?
        } else {
            let mut bytes = Vec::new();
            let read = if fd == 0 { io::stdin().lock().read_to_end(&mut bytes) } else {
                local.0.borrow_mut().get_mut(&fd).ok_or_else(|| fs_error(&ctx, 9))?.read_to_end(&mut bytes)
            };
            read.map_err(|e| io_error(&ctx, e))?;
            bytes
        };
        Ok::<_, rquickjs::Error>(String::from_utf8_lossy(&bytes).into_owned())
    }))?;
    let (vfs, local) = (mount.clone(), host.clone());
    ops.set("op_fs_fstat", Func::from(move |ctx: Ctx<'_>, fd: i32| {
        if VirtualMount::is_virtual_fd(fd) {
            let len = vfs.len(fd).ok_or_else(|| fs_error(&ctx, 9))?;
            return Ok(crate::virtual_mount::encode_stat(&thinpack_core::VirtualStat {
                len, is_file: true, is_dir: false,
            }));
        }
        let files = local.0.borrow();
        let file = files.get(&fd).ok_or_else(|| fs_error(&ctx, 9))?;
        file.metadata().map(|meta| encode_stats(&meta)).map_err(|e| io_error(&ctx, e))
    }))?;
    let (vfs, local) = (mount.clone(), host.clone());
    ops.set("op_fs_read", Func::from(move |ctx: Ctx<'_>, fd: i32, dst: TypedArray<'_, u8>, position: f64| {
        use std::os::unix::fs::FileExt;
        let raw = dst.as_raw().ok_or_else(|| Exception::throw_type(&ctx, "detached buffer"))?;
        let bytes = unsafe { std::slice::from_raw_parts_mut(raw.as_ptr().cast::<u8>(), raw.len()) };
        let read = if VirtualMount::is_virtual_fd(fd) {
            vfs.read_at(fd, bytes, position).ok_or_else(|| io::Error::from_raw_os_error(9))
        } else {
            let mut files = local.0.borrow_mut();
            match files.get_mut(&fd) {
                Some(file) if position < 0.0 => file.read(bytes),
                Some(file) => file.read_at(bytes, position as u64),
                None => Err(io::Error::from_raw_os_error(9)),
            }
        };
        read.map_err(|e| io_error(&ctx, e))
    }))?;
    ops.set("op_fs_mkdir", Func::from(|ctx: Ctx<'_>, path: String, mode: u32, recursive: bool| {
        if std::path::Path::new(&path).starts_with(thinpack_vfs::ROOT) {
            return Err(fs_error(&ctx, libc::EROFS));
        }
        crate::fs_host::mkdir(&path, mode, recursive).map_err(|err| io_error(&ctx, err))
    }))?;
    let local = host.clone();
    ops.set("op_fs_write_all_utf8", Func::from(move |ctx: Ctx<'_>, fd: i32, data: JsString<'_>| {
        let bytes = prefix(ctx.clone(), data, usize::MAX)?;
        writable(&ctx, &local, fd, |file| file.write_all(&bytes))
    }))?;
    let local = host.clone();
    ops.set("op_fs_write", Func::from(move |ctx: Ctx<'_>, fd: i32, data: TypedArray<'_, u8>, position: f64| {
        use std::os::unix::fs::FileExt;
        let bytes = unsafe { data.as_bytes() }.ok_or_else(|| Exception::throw_type(&ctx, "detached buffer"))?;
        writable(&ctx, &local, fd, |file| {
            if position < 0.0 { file.write(bytes) } else { file.write_at(bytes, position as u64) }
        })
    }))?;
    ops.set("op_fs_close", Func::from(move |fd: i32| {
        if VirtualMount::is_virtual_fd(fd) { mount.close(fd); }
        else { host.0.borrow_mut().remove(&fd); }
    }))?;
    ops.set("op_url_parse", Func::from(|value: String, base: String| crate::url_ops::op_url_parse(&value, &base)))?;
    ops.set("op_url_can_parse", Func::from(|value: String, base: String| crate::url_ops::op_url_can_parse(&value, &base)))?;
    ops.set("op_url_apply", Func::from(|href: String, name: String, value: String| crate::url_ops::op_url_apply(&href, &name, &value)))?;
    ops.set("op_url_domain_to_ascii", Func::from(|value: String| crate::url_ops::op_url_domain_to_ascii(&value)))?;
    ctx.eval::<(), _>(include_str!("dom_exception.js"))?;
    ctx.eval::<(), _>(include_str!("event_globals.js"))?;
    ctx.eval::<(), _>(include_str!("abort_controller.js"))?;
    ctx.eval::<(), _>(include_str!("whatwg_url.js"))
}

fn writable<T>(ctx: &Ctx<'_>, host: &HostFiles, fd: i32, f: impl FnOnce(&mut File) -> io::Result<T>) -> Result<T> {
    if VirtualMount::is_virtual_fd(fd) { return Err(fs_error(ctx, libc::EROFS)); }
    let mut files = host.0.borrow_mut();
    let file = files.get_mut(&fd).ok_or_else(|| fs_error(ctx, libc::EBADF))?;
    f(file).map_err(|err| io_error(ctx, err))
}

pub(crate) fn install_cli(ctx: &Ctx<'_>, entry: &str, args: &[String]) -> Result<()> {
    use std::io::IsTerminal;

    let process: Object = ctx.globals().get("process")?;
    let executable = std::env::current_exe().map_err(|e| io_error(ctx, e))?;
    let argv = rquickjs::Array::new(ctx.clone())?;
    argv.set(0, executable.to_string_lossy().as_ref())?;
    argv.set(1, entry)?;
    for (index, arg) in args.iter().enumerate() {
        argv.set(index + 2, arg)?;
    }
    process.set("argv", argv)?;
    process.set("cwd", Func::from(|| std::env::current_dir().map(|dir| dir.display().to_string()).unwrap_or_default()))?;
    process.set("exit", Func::from(|status: i32| -> () { std::process::exit(status) }))?;
    let stdin = Object::new(ctx.clone())?;
    stdin.set("isTTY", io::stdin().is_terminal())?;
    process.set("stdin", stdin)?;
    let stdout = Object::new(ctx.clone())?;
    stdout.set("isTTY", io::stdout().is_terminal())?;
    stdout.set("write", Func::from(|value: String| { print!("{value}"); true }))?;
    process.set("stdout", stdout)?;
    let stderr = Object::new(ctx.clone())?;
    stderr.set("isTTY", io::stderr().is_terminal())?;
    stderr.set("write", Func::from(|value: String| { eprint!("{value}"); true }))?;
    process.set("stderr", stderr)?;
    let console = Object::new(ctx.clone())?;
    let report: rquickjs::Function = ctx.globals().get("report")?;
    console.set("log", report)?;
    console.set("error", Func::from(|line: rquickjs::Coerced<String>| eprintln!("{}", line.0)))?;
    ctx.globals().set("console", console)
}
fn prefix(ctx: Ctx<'_>, value: rquickjs::String<'_>, limit: usize) -> rquickjs::Result<Vec<u8>> {
    let raw = ctx.as_raw().as_ptr();
    let mut len = 0;
    let ptr = unsafe { rquickjs::qjs::JS_ToCStringLenUTF16(raw, &mut len, value.as_raw()) };
    if ptr.is_null() {
        return Err(rquickjs::Error::Exception);
    }
    let text = unsafe { String::from_utf16_lossy(std::slice::from_raw_parts(ptr, len as usize)) };
    unsafe { rquickjs::qjs::JS_FreeCStringUTF16(raw, ptr) };
    let mut end = limit.min(text.len());
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    Ok(text.into_bytes().into_iter().take(end).collect())
}
pub(crate) fn virtual_stats(files: &Vfs, path: &str) -> Option<String> {
    use thinpack_core::VirtualFiles;
    files.stat(path).map(|stat| crate::virtual_mount::encode_stat(&stat))
}

pub(crate) fn encode_stats(metadata: &std::fs::Metadata) -> String {
    use std::os::unix::fs::MetadataExt;
    let mut fields = [
        metadata.dev(),
        u64::from(metadata.mode()),
        metadata.nlink(),
        u64::from(metadata.uid()),
        u64::from(metadata.gid()),
        metadata.rdev(),
        metadata.blksize(),
        metadata.ino(),
        metadata.len(),
        metadata.blocks(),
    ]
    .iter()
    .map(u64::to_string)
    .collect::<Vec<String>>();
    let changed = (metadata.ctime(), metadata.ctime_nsec());
    let times = [
        (metadata.atime(), metadata.atime_nsec()),
        (metadata.mtime(), metadata.mtime_nsec()),
        changed,
        changed,
    ];
    for (seconds, nanos) in times {
        fields.push(seconds.to_string());
        fields.push(nanos.to_string());
    }
    fields.join("\0")
}
