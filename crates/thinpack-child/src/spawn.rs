use std::fmt;
use std::io::Write as _;
use std::path::Path;
use std::process::Stdio as ProcessStdio;

#[cfg(unix)]
use std::os::fd::{AsRawFd as _, FromRawFd as _, OwnedFd, RawFd};
#[cfg(unix)]
use std::os::unix::net::UnixStream as StdUnixStream;
#[cfg(unix)]
use std::os::unix::process::CommandExt as _;

use thinpack_core::internal_env::{self, StartupIntent};

use crate::ChildError;
use crate::table;

/// How one stdio slot of a spawned child is connected.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Stream {
    Piped,
    Inherit,
    Ignore,
    /// A descriptor in this process, moved to the stream's own number in the child.
    /// Windows only accepts the three standard handles.
    Descriptor(i32),
}

impl Stream {
    fn parse(word: Option<&str>) -> Result<Self, ChildError> {
        match word {
            Some("pipe") => Ok(Self::Piped),
            Some("inherit") => Ok(Self::Inherit),
            Some("ignore") => Ok(Self::Ignore),
            Some(word) if word.starts_with("fd:") => Self::descriptor(word),
            Some(other) => Err(ChildError::new(
                "ERR_INVALID_ARG_VALUE",
                format!("unknown stdio {other:?}"),
            )),
            None => Err(ChildError::new(
                "ERR_INVALID_ARG_VALUE",
                "stdio must name three streams",
            )),
        }
    }

    #[cfg(unix)]
    fn descriptor(word: &str) -> Result<Self, ChildError> {
        let fd = word
            .strip_prefix("fd:")
            .and_then(|value| value.parse::<i32>().ok())
            .filter(|fd| *fd >= 0)
            .ok_or_else(|| {
                ChildError::new("ERR_INVALID_ARG_VALUE", format!("unknown stdio {word:?}"))
            })?;
        Ok(Self::Descriptor(fd))
    }

    #[cfg(windows)]
    fn descriptor(word: &str) -> Result<Self, ChildError> {
        let fd = word
            .strip_prefix("fd:")
            .and_then(|value| value.parse::<i32>().ok())
            .filter(|fd| (0..=2).contains(fd))
            .ok_or_else(|| {
                ChildError::new(
                    "ERR_NOT_IMPLEMENTED",
                    format!("explicit stdio descriptor {word:?} is not supported on Windows"),
                )
            })?;
        Ok(Self::Descriptor(fd))
    }

    #[cfg(not(any(unix, windows)))]
    fn descriptor(_word: &str) -> Result<Self, ChildError> {
        Err(ChildError::new(
            "ERR_NOT_IMPLEMENTED",
            "explicit stdio descriptors are not supported on this platform",
        ))
    }

    fn process(self) -> std::io::Result<ProcessStdio> {
        Ok(match self {
            Self::Piped => ProcessStdio::piped(),
            Self::Inherit => ProcessStdio::inherit(),
            Self::Ignore => ProcessStdio::null(),
            #[cfg(unix)]
            Self::Descriptor(fd) => ProcessStdio::from(duplicate_fd(fd)?),
            #[cfg(windows)]
            Self::Descriptor(fd) => duplicate_standard_stream(fd)?,
            #[cfg(not(any(unix, windows)))]
            Self::Descriptor(_) => {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::Unsupported,
                    "explicit stdio descriptors are not supported",
                ));
            }
        })
    }
}

/// How a child's standard streams and any extra stdio slots are connected.
///
/// A cluster worker picks one policy for all three standard streams (`silent: true` pipes,
/// the default inherits); `node:child_process` picks one per slot from its `stdio` option.
/// Slots beyond stderr are Unix-only: Windows has no inherited descriptor mapping for them.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Stdio {
    stdin: Stream,
    stdout: Stream,
    stderr: Stream,
    extra: Vec<Stream>,
}

impl Stdio {
    /// Every standard stream piped, the default of both modules.
    pub const PIPED: Self = Self::all(Stream::Piped);
    /// Every standard stream inherited from the parent.
    pub const INHERITED: Self = Self::all(Stream::Inherit);

    const fn all(stream: Stream) -> Self {
        Self {
            stdin: stream,
            stdout: stream,
            stderr: stream,
            extra: Vec::new(),
        }
    }

    /// Parses the `\0`-joined `pipe`/`inherit`/`ignore`/`fd:N` words the modules send.
    /// The first three words are stdin, stdout and stderr; any further words are extra slots
    /// starting at descriptor 3.
    ///
    /// # Errors
    ///
    /// Returns `ERR_INVALID_ARG_VALUE` for an unknown word or fewer than three words; on
    /// Windows explicit descriptors are limited to the three standard handles and extra
    /// slots may only be ignored (`ERR_NOT_IMPLEMENTED` otherwise).
    pub fn parse(spec: &str) -> Result<Self, ChildError> {
        let mut words = spec.split('\0');
        let stdin = Stream::parse(words.next())?;
        let stdout = Stream::parse(words.next())?;
        let stderr = Stream::parse(words.next())?;
        let extra = words
            .enumerate()
            .map(|(index, word)| Stream::parse(Some(word)).map(|stream| (index, stream)))
            .collect::<Result<Vec<_>, _>>()?;
        #[cfg(not(unix))]
        for (index, stream) in &extra {
            if !matches!(stream, Stream::Ignore) {
                return Err(ChildError::new(
                    "ERR_NOT_IMPLEMENTED",
                    format!(
                        "stdio slot {} is only supported on unix",
                        index.saturating_add(3)
                    ),
                ));
            }
        }
        Ok(Self {
            stdin,
            stdout,
            stderr,
            extra: extra.into_iter().map(|(_, stream)| stream).collect(),
        })
    }
}

/// One spawn request: the program, its arguments, environment and working directory.
///
/// Arguments and environment entries arrive from JavaScript as separate strings, so an
/// embedded NUL byte cannot split one field into two. The parser still rejects NUL bytes
/// because the operating system cannot pass them through `argv` or the environment.
#[derive(Debug)]
pub struct Spawn {
    program: String,
    /// The original program name exposed as the child's `argv[0]` when a payload
    /// executable is staged to a temporary host path. Unix has an explicit
    /// `argv[0]` override; Windows derives it from the command line instead.
    #[cfg(unix)]
    arg0: Option<String>,
    args: Vec<String>,
    env: Vec<(String, String)>,
    /// No environment was supplied, so the child inherits this process's. The flag is fixed
    /// during parsing: `with_env` adds one variable to either an inherited or replaced
    /// environment.
    inherit_env: bool,
    cwd: Option<String>,
    startup_intent: Option<StartupIntent>,
    #[cfg(windows)]
    windows_verbatim_arguments: bool,
}

fn check_no_null_bytes(value: &str, field: &str) -> Result<(), ChildError> {
    if value.contains('\0') {
        return Err(ChildError::new(
            "ERR_INVALID_ARG_VALUE",
            format!("{field} must not contain null bytes"),
        ));
    }
    Ok(())
}

impl Spawn {
    /// Builds a request from the fields the modules send over the wire.
    ///
    /// `env` is `None` when the child inherits this process's environment. A supplied list,
    /// even an empty one, replaces it; entries are `KEY=value` strings.
    ///
    /// # Errors
    ///
    /// Returns `ERR_INVALID_ARG_VALUE` when the program name is empty or any field contains
    /// a NUL byte.
    pub fn parse(
        argv: Vec<String>,
        env: Option<Vec<String>>,
        cwd: &str,
    ) -> Result<Self, ChildError> {
        let mut argv = argv.into_iter();
        let program = argv.next().unwrap_or_default();
        if program.is_empty() {
            return Err(ChildError::new("ERR_INVALID_ARG_VALUE", "empty command"));
        }
        check_no_null_bytes(&program, "command")?;
        let mut command_args = Vec::new();
        for arg in argv {
            check_no_null_bytes(&arg, "argument")?;
            command_args.push(arg);
        }
        let (env, inherit_env) = match env {
            None => (Vec::new(), true),
            Some(entries) => {
                let mut env = Vec::with_capacity(entries.len());
                for entry in entries {
                    check_no_null_bytes(&entry, "environment entry")?;
                    if let Some((key, value)) = entry.split_once('=') {
                        if key.starts_with(internal_env::INTERNAL_PREFIX) {
                            continue;
                        }
                        env.push((key.to_owned(), value.to_owned()));
                    }
                }
                (env, false)
            }
        };
        check_no_null_bytes(cwd, "cwd")?;
        Ok(Self {
            program,
            #[cfg(unix)]
            arg0: None,
            args: command_args,
            env,
            inherit_env,
            cwd: (!cwd.is_empty()).then(|| cwd.to_owned()),
            startup_intent: None,
            #[cfg(windows)]
            windows_verbatim_arguments: false,
        })
    }

    /// Attaches an authenticated parent-to-child [`StartupIntent`] for packed self-execs.
    #[must_use]
    pub fn with_startup_intent(mut self, intent: Option<StartupIntent>) -> Self {
        self.startup_intent = intent.filter(|value| !value.is_empty());
        self
    }

    /// Passes arguments verbatim on Windows (`CommandExt::raw_arg`) instead of
    /// applying MSVCRT quoting, matching Node's `windowsVerbatimArguments` option
    /// and `cmd.exe /d /s /c` invocation rules.
    #[cfg(windows)]
    #[must_use]
    pub const fn with_windows_verbatim_arguments(mut self, verbatim: bool) -> Self {
        self.windows_verbatim_arguments = verbatim;
        self
    }

    /// No-op on non-Windows targets; see the Windows variant for semantics.
    #[cfg(not(windows))]
    #[must_use]
    pub const fn with_windows_verbatim_arguments(self, _verbatim: bool) -> Self {
        self
    }

    fn apply_args(&self, command: &mut std::process::Command) {
        #[cfg(windows)]
        if self.windows_verbatim_arguments {
            use std::os::windows::process::CommandExt;
            for arg in &self.args {
                command.raw_arg(arg);
            }
            return;
        }
        command.args(&self.args);
    }

    fn with_payload_program(
        &self,
        state: &thinpack_engine::OpState,
    ) -> Result<Option<Self>, ChildError> {
        let Some(program) = crate::payload::stage_program(state, &self.program)? else {
            return Ok(None);
        };
        let args = crate::payload::stage_arguments(state, &self.args)?;
        Ok(Some(Self {
            program,
            #[cfg(unix)]
            arg0: Some(self.program.clone()),
            args,
            env: self.env.clone(),
            inherit_env: self.inherit_env,
            cwd: self.cwd.clone(),
            startup_intent: self.startup_intent.clone(),
            #[cfg(windows)]
            windows_verbatim_arguments: self.windows_verbatim_arguments,
        }))
    }

    /// Adds an entry the module supplies on top of the inherited environment, late enough to
    /// win over a same-named entry inherited from the parent.
    #[must_use]
    pub fn with_env(mut self, key: &str, value: impl fmt::Display) -> Self {
        self.env.push((key.to_owned(), value.to_string()));
        self
    }

    /// Builds the command both spawn paths start from, with extra Unix pipes/descriptors.
    ///
    /// A request without an environment inherits the parent's; a supplied one, even an
    /// empty one, replaces it, matching the `env` option both modules implement. Entries
    /// added by `with_env` are layered on either.
    fn prepare_command(
        &self,
        stdio: &Stdio,
        inherit: Option<InheritedFd>,
        packed: bool,
        host_conditions: &[String],
    ) -> std::io::Result<Prepared> {
        let mut command = std::process::Command::new(&self.program);
        #[cfg(unix)]
        if let Some(arg0) = &self.arg0 {
            command.arg0(arg0);
        }
        self.apply_args(&mut command);
        command
            .stdin(stdio.stdin.process()?)
            .stdout(stdio.stdout.process()?)
            .stderr(stdio.stderr.process()?);
        if self.inherit_env {
            // Strip parent IPC/cluster/internal bootstrap variables from child processes
            // instead of mutating the live process environment with `unsafe remove_var`.
            for key in [
                "NODE_UNIQUE_ID",
                "NODE_CHANNEL_FD",
                "NODE_CHANNEL_PORT",
                "NODE_CHANNEL_SERIALIZATION_MODE",
            ] {
                command.env_remove(key);
            }
            for key in internal_env::ALL {
                command.env_remove(key);
            }
        } else {
            command.env_clear();
        }
        command.envs(self.env.iter().map(|(key, value)| (key, value)));
        // Unpacked host runs strip `THINPACK_INTERNAL_CONDITIONS` from the OS
        // environment at startup so user code never sees it. Re-inject it when
        // spawning this runtime executable again (`child_process.fork`,
        // `cluster.fork`, or self-exec) so child processes inherit `--conditions`
        // just like Node.js and packed executables.
        if !host_conditions.is_empty() && is_self_exec(&self.program) {
            command.env(
                thinpack_loader::HOST_CONDITIONS_ENV,
                host_conditions.join(","),
            );
        }
        if let Some(cwd) = &self.cwd {
            command.current_dir(cwd);
        }

        let active_intent = if packed && is_self_exec(&self.program) {
            self.startup_intent
                .as_ref()
                .filter(|intent| !intent.is_empty())
        } else {
            None
        };

        #[cfg(unix)]
        let (child_fds, extra_pipes) =
            attach_unix_fds(&mut command, stdio, inherit, active_intent)?;
        #[cfg(windows)]
        let (child_fds, extra_pipes): (ChildFds, Vec<(u32, ParentPipe)>) = {
            let _ = inherit;
            let mut handles = Vec::new();
            if let Some(intent) = active_intent {
                let (read_handle, raw_value) = internal_env::create_intent_channel(intent)?;
                handles.push(read_handle);
                command.env(internal_env::EXEC_FD, raw_value.to_string());
            }
            (handles, Vec::new())
        };
        #[cfg(not(any(unix, windows)))]
        let (child_fds, extra_pipes): (ChildFds, Vec<(u32, ParentPipe)>) = {
            let _ = (inherit, active_intent);
            ((), Vec::new())
        };
        Ok(Prepared {
            command,
            child_fds,
            extra_pipes,
        })
    }
}

#[cfg(unix)]
fn attach_unix_fds(
    command: &mut std::process::Command,
    stdio: &Stdio,
    inherit: Option<InheritedFd>,
    active_intent: Option<&StartupIntent>,
) -> std::io::Result<(ChildFds, Vec<(u32, ParentPipe)>)> {
    let mut child_fds = Vec::new();
    let mut extra_pipes = Vec::new();
    let mut actions = Vec::new();
    if let Some(InheritedFd { source, target }) = inherit {
        actions.push(FdAction::Map { source, target });
    }
    for (index, stream) in stdio.extra.iter().enumerate() {
        let slot = index.saturating_add(3);
        let target = i32::try_from(slot).map_err(|_| {
            std::io::Error::new(
                std::io::ErrorKind::InvalidInput,
                "stdio descriptor number is too large",
            )
        })?;
        let slot = u32::try_from(slot).map_err(|_| {
            std::io::Error::new(
                std::io::ErrorKind::InvalidInput,
                "stdio descriptor number is too large",
            )
        })?;
        match *stream {
            Stream::Piped => {
                let (parent, child) = socket_pair()?;
                let source = child.as_raw_fd();
                child_fds.push(child);
                actions.push(FdAction::Map { source, target });
                extra_pipes.push((slot, parent));
            }
            Stream::Descriptor(fd) => {
                let duplicate = duplicate_fd(fd)?;
                let source = duplicate.as_raw_fd();
                child_fds.push(duplicate);
                actions.push(FdAction::Map { source, target });
            }
            Stream::Inherit => actions.push(FdAction::Inherit { target }),
            Stream::Ignore => {
                // The inherited IPC mapping, when present, replaces this slot's null
                // stream, so do not close its target after installing the channel.
                if inherit.is_none_or(|ipc| ipc.target != target) {
                    actions.push(FdAction::Close { target });
                }
            }
        }
    }
    if let Some(intent) = active_intent {
        let (child_fd, parent_stream) = internal_env::create_intent_channel(intent)?;
        let mut target = i32::try_from(stdio.extra.len().saturating_add(3)).map_err(|_| {
            std::io::Error::new(
                std::io::ErrorKind::InvalidInput,
                "stdio descriptor number is too large",
            )
        })?;
        if let Some(ipc) = inherit
            && ipc.target >= target
        {
            target = ipc.target.saturating_add(1);
        }
        let source = child_fd.as_raw_fd();
        child_fds.push(child_fd);
        // Keep the parent end alive until `spawn()` finishes so peer credentials
        // remain valid on every Unix platform; write-half is already shut down.
        child_fds.push(OwnedFd::from(parent_stream));
        actions.push(FdAction::Map { source, target });
        command.env(internal_env::EXEC_FD, target.to_string());
    }
    if !actions.is_empty() {
        install_fd_actions(command, &actions);
    }
    Ok((child_fds, extra_pipes))
}

/// A prepared child command plus Unix extra stdio resources that must stay alive until spawn.
struct Prepared {
    command: std::process::Command,
    child_fds: ChildFds,
    extra_pipes: Vec<(u32, ParentPipe)>,
}

#[cfg(unix)]
type ChildFds = Vec<OwnedFd>;
#[cfg(windows)]
type ChildFds = Vec<std::os::windows::io::OwnedHandle>;
#[cfg(not(any(unix, windows)))]
type ChildFds = ();

#[cfg(unix)]
type ParentPipe = StdUnixStream;
#[cfg(not(unix))]
#[derive(Debug)]
struct ParentPipe;

/// A child-side descriptor operation run between fork and exec.
#[cfg(unix)]
#[derive(Clone, Copy)]
enum FdAction {
    Map { source: RawFd, target: RawFd },
    Inherit { target: RawFd },
    Close { target: RawFd },
}

/// A spawned process and the table entry that owns it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Spawned {
    pub id: u32,
    pub pid: u32,
}

/// A descriptor the spawned child keeps open across `exec`.
///
/// Unix moves `source` to `target` in the child, which is how a cluster worker is handed the
/// parent end of its IPC channel. Windows has no such inheritance — a worker's channel is a
/// loopback socket it connects to itself — so the layer never receives one there.
#[derive(Clone, Copy, Debug)]
pub struct InheritedFd {
    /// The descriptor in this process.
    pub source: i32,
    /// The descriptor number it has to have in the child.
    pub target: i32,
}

/// Duplicate a parent descriptor with close-on-exec before spawning so redirecting another
/// stdio slot cannot change its source.
#[cfg(unix)]
fn duplicate_fd(fd: RawFd) -> std::io::Result<OwnedFd> {
    if !(0..thinpack_core::FIRST_VIRTUAL_FD).contains(&fd) {
        return Err(std::io::Error::from_raw_os_error(libc::EBADF));
    }
    // SAFETY: fcntl checks the descriptor and returns a newly owned duplicate.
    let duplicate = unsafe { libc::fcntl(fd, libc::F_DUPFD_CLOEXEC, 3) };
    if duplicate == -1 {
        return Err(std::io::Error::last_os_error());
    }
    // SAFETY: the successful fcntl returned an open descriptor not owned elsewhere.
    Ok(unsafe { OwnedFd::from_raw_fd(duplicate) })
}

/// Creates a Unix-domain stream socket pair whose ends are both close-on-exec.
///
/// Matches libuv/Node's extra `stdio` pipe: slots beyond stderr are socketpairs so the
/// parent end is a bidirectional stream (`child.stdio[n]`) like Node's `Socket`.
#[cfg(unix)]
fn socket_pair() -> std::io::Result<(StdUnixStream, OwnedFd)> {
    let (parent, child) = StdUnixStream::pair()?;
    Ok((parent, OwnedFd::from(child)))
}

/// Installs the extra stdio mappings in the child between fork and exec.
///
/// Sources are duplicated above every target descriptor first, so swapping or overlapping
/// slot numbers cannot clobber a source before it has been moved.
#[cfg(unix)]
fn install_fd_actions(command: &mut std::process::Command, actions: &[FdAction]) {
    let max_fd = actions.iter().fold(3, |max, action| match *action {
        FdAction::Map { source, target } => max.max(source).max(target),
        FdAction::Inherit { target } | FdAction::Close { target } => max.max(target),
    });
    let minimum = max_fd.saturating_add(1);
    let actions = actions.to_vec();
    let mut temporaries = vec![-1; actions.len()];
    // SAFETY: the hook runs in the child between fork and exec, where `fcntl`, `dup2` and
    // `close` are async-signal-safe and only touch descriptors, which is what `pre_exec`
    // requires. The vectors are allocated before fork and only mutated in place.
    unsafe {
        command.pre_exec(move || {
            for (index, action) in actions.iter().enumerate() {
                if let FdAction::Map { source, target } = *action
                    && source != target
                {
                    let duplicate = libc::fcntl(source, libc::F_DUPFD_CLOEXEC, minimum);
                    if duplicate == -1 {
                        return Err(std::io::Error::last_os_error());
                    }
                    temporaries[index] = duplicate;
                }
            }
            for (index, action) in actions.iter().enumerate() {
                match *action {
                    FdAction::Map { source, target } => {
                        if source == target {
                            if libc::fcntl(target, libc::F_SETFD, 0) == -1 {
                                return Err(std::io::Error::last_os_error());
                            }
                        } else {
                            let temporary = temporaries[index];
                            if libc::dup2(temporary, target) == -1 {
                                return Err(std::io::Error::last_os_error());
                            }
                            libc::close(temporary);
                        }
                    }
                    FdAction::Inherit { target } => {
                        let flags = libc::fcntl(target, libc::F_GETFD);
                        if flags != -1
                            && libc::fcntl(target, libc::F_SETFD, flags & !libc::FD_CLOEXEC) == -1
                        {
                            return Err(std::io::Error::last_os_error());
                        }
                    }
                    FdAction::Close { target } => {
                        libc::close(target);
                    }
                }
            }
            Ok(())
        });
    }
}

/// Duplicates one of the parent's standard handles for a stdio slot on Windows.
///
/// `stdio` stream objects such as `process.stderr` name fd 2, and callers reuse that
/// descriptor for another slot (nodemon routes the child's stdout onto stderr).
#[cfg(windows)]
fn duplicate_standard_stream(fd: i32) -> std::io::Result<ProcessStdio> {
    use std::os::windows::io::FromRawHandle;
    use windows_sys::Win32::Foundation::{DUPLICATE_SAME_ACCESS, DuplicateHandle, HANDLE};
    use windows_sys::Win32::System::Console::{
        GetStdHandle, STD_ERROR_HANDLE, STD_INPUT_HANDLE, STD_OUTPUT_HANDLE,
    };
    use windows_sys::Win32::System::Threading::GetCurrentProcess;

    let which = match fd {
        0 => STD_INPUT_HANDLE,
        1 => STD_OUTPUT_HANDLE,
        2 => STD_ERROR_HANDLE,
        _ => {
            return Err(std::io::Error::new(
                std::io::ErrorKind::Unsupported,
                "only standard streams can be used as explicit stdio descriptors",
            ));
        }
    };
    // SAFETY: `GetStdHandle` just returns the current process's standard handle.
    let source: HANDLE = unsafe { GetStdHandle(which) };
    if source.is_null() {
        return Err(std::io::Error::last_os_error());
    }
    let process = unsafe { GetCurrentProcess() };
    let mut duplicate: HANDLE = std::ptr::null_mut();
    // SAFETY: both handles belong to the current process, `duplicate` is a valid out
    // pointer, and the new handle is inheritable for the child's stdio slot.
    let duplicated = unsafe {
        DuplicateHandle(
            process,
            source,
            process,
            &raw mut duplicate,
            0,
            1,
            DUPLICATE_SAME_ACCESS,
        )
    };
    if duplicated == 0 {
        return Err(std::io::Error::last_os_error());
    }
    // SAFETY: DuplicateHandle returned a fresh owned handle.
    let handle = unsafe { std::os::windows::io::OwnedHandle::from_raw_handle(duplicate) };
    Ok(ProcessStdio::from(handle))
}

fn host_conditions(state: &thinpack_engine::OpState) -> &'static [String] {
    if state.get::<thinpack_core::VirtualFilesRef>().is_some() {
        return &[];
    }
    thinpack_loader::host_conditions()
}

fn is_self_exec(program: &str) -> bool {
    let program = Path::new(program);
    #[cfg(target_os = "linux")]
    if program == Path::new("/proc/self/exe") {
        return true;
    }
    std::env::args_os()
        .next()
        .is_some_and(|argv0| Path::new(&argv0) == program)
        || std::env::current_exe().is_ok_and(|current| {
            program == current
                || (cfg!(target_os = "macos")
                    && std::fs::canonicalize(&current).is_ok_and(|canonical| program == canonical))
        })
}

/// Spawns the child and registers it in the table.
///
/// # Errors
///
/// Returns the spawn failure as the OS reported it.
pub fn spawn(
    state: &thinpack_engine::OpState,
    request: &Spawn,
    stdio: &Stdio,
    inherit: Option<InheritedFd>,
) -> Result<Spawned, ChildError> {
    let staged = request.with_payload_program(state)?;
    let request = staged.as_ref().unwrap_or(request);
    let packed = state.get::<thinpack_core::VirtualFilesRef>().is_some();
    let Prepared {
        command,
        child_fds,
        extra_pipes,
    } = request
        .prepare_command(stdio, inherit, packed, host_conditions(state))
        .map_err(ChildError::spawn)?;
    #[cfg(unix)]
    let extra_pipes = extra_pipes
        .into_iter()
        .map(|(slot, stream)| {
            stream.set_nonblocking(true).map_err(ChildError::spawn)?;
            let stream = tokio::net::UnixStream::from_std(stream).map_err(ChildError::spawn)?;
            Ok(table::ExtraPipe { slot, stream })
        })
        .collect::<Result<Vec<_>, ChildError>>()?;
    #[cfg(not(unix))]
    let extra_pipes: Vec<table::ExtraPipe> = {
        let _ = extra_pipes;
        Vec::new()
    };
    let mut command = tokio::process::Command::from(command);
    // The table owns the child, not the op call that spawned it: dropping the future must not
    // kill a process the program is still waiting on.
    command.kill_on_drop(false);
    let child = command.spawn().map_err(ChildError::spawn)?;
    drop(child_fds);
    table::register(table::children(state), child, extra_pipes)
}

/// A child that already exited, with everything it wrote.
#[derive(Debug)]
pub struct Completed {
    pub exited: Exited,
    pub pid: u32,
    pub stdout: Vec<u8>,
    pub stderr: Vec<u8>,
    /// Captured output of extra piped slots, keyed by descriptor number.
    pub extra: Vec<(u32, Vec<u8>)>,
}

/// Runs a child to completion with the requested stream connections, writing `input` to
/// its stdin when stdin is piped.
///
/// The synchronous half of the layer: it drives `wait_with_output` itself instead of going
/// through the table, and shares only the request parsing with [`spawn`]. The captured
/// outputs stay empty for streams that are inherited or ignored.
///
/// # Errors
///
/// Returns the spawn failure, a non-broken-pipe stdin write failure, or a failed wait. A
/// child that closes stdin before consuming all input is not an error, matching Node's
/// synchronous spawn.
///
/// # Panics
///
/// Panics if the stdin writer thread panics, which it does not: it only writes to the pipe.
pub fn run_to_completion(
    state: &thinpack_engine::OpState,
    request: &Spawn,
    stdio: &Stdio,
    input: Vec<u8>,
) -> Result<Completed, ChildError> {
    let staged = request.with_payload_program(state)?;
    let request = staged.as_ref().unwrap_or(request);
    let packed = state.get::<thinpack_core::VirtualFilesRef>().is_some();
    let Prepared {
        mut command,
        child_fds,
        extra_pipes,
    } = request
        .prepare_command(stdio, None, packed, host_conditions(state))
        .map_err(ChildError::spawn)?;
    let mut child = command.spawn().map_err(ChildError::spawn)?;
    drop(child_fds);
    let pid = child.id();
    #[cfg(unix)]
    let extra_readers: Vec<(u32, std::thread::JoinHandle<Vec<u8>>)> = {
        let mut readers = Vec::new();
        for (slot, mut stream) in extra_pipes {
            let reader = std::thread::spawn(move || {
                let mut buffer = Vec::new();
                let _ = std::io::Read::read_to_end(&mut stream, &mut buffer);
                buffer
            });
            readers.push((slot, reader));
        }
        readers
    };
    #[cfg(not(unix))]
    let extra_readers: Vec<(u32, std::thread::JoinHandle<Vec<u8>>)> = {
        let _ = extra_pipes;
        Vec::new()
    };
    let input_pipe = child.stdin.take();
    // Writing stdin in-line would deadlock with a child that fills an output pipe while the
    // parent is still writing, so non-empty input is written from a side thread while the
    // parent drains the pipes. Dropping the handle closes the pipe and gives the child EOF.
    let writer = match input_pipe {
        Some(mut pipe) if !input.is_empty() => {
            Some(std::thread::spawn(move || pipe.write_all(&input)))
        }
        pipe => {
            drop(pipe);
            None
        }
    };
    let output = child
        .wait_with_output()
        .map_err(|error| ChildError::io("ECHILD", error))?;
    if let Some(writer) = writer {
        let written = writer.join().expect("the stdin writer thread cannot panic");
        if let Err(error) = written
            && error.kind() != std::io::ErrorKind::BrokenPipe
        {
            return Err(ChildError::io("EPIPE", error));
        }
    }
    #[cfg(unix)]
    let extra = extra_readers
        .into_iter()
        .map(|(slot, reader)| {
            let buffer = reader.join().unwrap_or_default();
            (slot, buffer)
        })
        .collect();
    #[cfg(not(unix))]
    let extra: Vec<(u32, Vec<u8>)> = {
        let _ = extra_readers;
        Vec::new()
    };
    Ok(Completed {
        exited: Exited::new(output.status),
        pid,
        stdout: output.stdout,
        stderr: output.stderr,
        extra,
    })
}

/// The exit status of a reaped child.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Exited {
    pub code: Option<i32>,
    pub signal: i32,
}

impl Exited {
    #[must_use]
    pub fn new(status: std::process::ExitStatus) -> Self {
        Self {
            code: status.code(),
            signal: exit_signal(status),
        }
    }

    /// The payload `op_child_wait` returns to JavaScript.
    #[must_use]
    pub fn to_wire(&self) -> String {
        format!("{}\0{}", self.code.unwrap_or(-1), self.signal)
    }
}

/// The signal number that terminated the child, or 0 for a plain exit.
#[cfg(unix)]
fn exit_signal(status: std::process::ExitStatus) -> i32 {
    use std::os::unix::process::ExitStatusExt as _;
    status.signal().unwrap_or(0)
}

#[cfg(windows)]
const fn exit_signal(_status: std::process::ExitStatus) -> i32 {
    // Windows processes always terminate through their exit code; `TerminateProcess`
    // surfaces as a code, never as a signal number.
    0
}

#[cfg(test)]
mod tests {
    use thinpack_ops::JsErrorBox;

    use super::{Spawn, Stdio, run_to_completion};

    fn error_code(error: crate::ChildError) -> String {
        let boxed = JsErrorBox::from(error);
        boxed
            .get_message()
            .split('\0')
            .next()
            .unwrap_or_default()
            .to_owned()
    }

    #[test]
    fn parse_rejects_nul_bytes_without_splitting_fields() {
        let cases = [
            (vec!["ec\0ho".to_owned()], None, ""),
            (vec!["echo".to_owned(), "a\0b".to_owned()], None, ""),
            (
                vec!["echo".to_owned()],
                Some(vec!["FOO=a\0b".to_owned()]),
                "",
            ),
            (vec!["echo".to_owned()], None, "/tmp\0x"),
        ];
        for (argv, env, cwd) in cases {
            let error = Spawn::parse(argv, env, cwd).expect_err("NUL must be rejected");
            assert_eq!(error_code(error), "ERR_INVALID_ARG_VALUE");
        }
    }

    #[test]
    fn parse_distinguishes_inherited_and_explicit_environments() {
        let inherited = Spawn::parse(vec!["echo".to_owned()], None, "").expect("inherit env");
        assert!(inherited.inherit_env);
        assert_eq!(inherited.env, Vec::<(String, String)>::new());

        let cleared = Spawn::parse(vec!["echo".to_owned()], Some(Vec::new()), "")
            .expect("explicit empty env");
        assert!(!cleared.inherit_env);
        assert_eq!(cleared.env, Vec::<(String, String)>::new());

        let explicit = Spawn::parse(
            vec!["echo".to_owned()],
            Some(vec![
                "FOO=bar".to_owned(),
                "EMPTY=".to_owned(),
                "A=B=C".to_owned(),
            ]),
            "",
        )
        .expect("explicit env");
        assert!(!explicit.inherit_env);
        assert_eq!(
            explicit.env,
            vec![
                ("FOO".to_owned(), "bar".to_owned()),
                ("EMPTY".to_owned(), String::new()),
                ("A".to_owned(), "B=C".to_owned()),
            ]
        );
    }

    #[cfg(unix)]
    fn exit_command(code: i32) -> Vec<String> {
        vec![
            "/bin/sh".to_owned(),
            "-c".to_owned(),
            format!("exit {code}"),
        ]
    }

    #[cfg(windows)]
    fn exit_command(code: i32) -> Vec<String> {
        vec!["cmd".to_owned(), "/C".to_owned(), format!("exit {code}")]
    }

    #[cfg(any(unix, windows))]
    #[test]
    fn run_to_completion_ignores_broken_pipe_from_stdin_writer() {
        let request = Spawn::parse(exit_command(7), None, "").expect("valid request");
        let state = thinpack_engine::OpState::new();
        let completed = run_to_completion(&state, &request, &Stdio::PIPED, vec![b'x'; 1024 * 1024])
            .expect("a child closing stdin early is not an error");
        assert_eq!(completed.exited.code, Some(7));
        assert_eq!(completed.stdout, Vec::<u8>::new());
        assert_eq!(completed.stderr, Vec::<u8>::new());
    }

    #[cfg(unix)]
    #[test]
    fn parse_accepts_extra_stdio_slots() {
        let stdio = Stdio::parse("pipe\0ignore\0inherit\0pipe\0fd:9")
            .expect("extra unix slots are supported");
        assert_eq!(
            stdio.extra,
            vec![super::Stream::Piped, super::Stream::Descriptor(9)]
        );
    }

    #[test]
    fn parse_rejects_unknown_extra_stdio_words() {
        let error = Stdio::parse("pipe\0pipe\0pipe\0wat").expect_err("unknown slot");
        assert_eq!(error_code(error), "ERR_INVALID_ARG_VALUE");
    }

    #[test]
    fn prepare_command_propagates_host_conditions_only_to_self_exec() {
        use std::ffi::OsStr;

        let current = std::env::current_exe()
            .expect("current exe")
            .to_string_lossy()
            .into_owned();
        let conditions = vec!["alpha".to_owned(), "custom".to_owned()];

        let self_explicit = Spawn::parse(
            vec![current.clone()],
            Some(vec![
                "ONLY=1".to_owned(),
                "THINPACK_INTERNAL_SELF_SCRIPT=1".to_owned(),
            ]),
            "",
        )
        .expect("self exec with explicit env");
        let prepared = self_explicit
            .prepare_command(&Stdio::PIPED, None, false, &conditions)
            .expect("prepare self exec");
        let envs: Vec<_> = prepared.command.get_envs().collect();
        assert!(envs.contains(&(OsStr::new("ONLY"), Some(OsStr::new("1")))));
        assert!(envs.contains(&(
            OsStr::new(thinpack_loader::HOST_CONDITIONS_ENV),
            Some(OsStr::new("alpha,custom")),
        )));
        assert!(
            !envs
                .iter()
                .any(|(key, _)| *key == OsStr::new("THINPACK_INTERNAL_SELF_SCRIPT")),
            "user-supplied THINPACK_INTERNAL_* must be scrubbed: {envs:?}"
        );

        let self_empty = Spawn::parse(vec![current], None, "").expect("self exec");
        let prepared = self_empty
            .prepare_command(&Stdio::PIPED, None, false, &[])
            .expect("prepare self exec without conditions");
        assert!(!prepared.command.get_envs().any(|(key, value)| key
            == OsStr::new(thinpack_loader::HOST_CONDITIONS_ENV)
            && value.is_some()));

        let external = Spawn::parse(vec!["echo".to_owned()], None, "").expect("external");
        let prepared = external
            .prepare_command(&Stdio::PIPED, None, false, &conditions)
            .expect("prepare external");
        assert!(!prepared.command.get_envs().any(|(key, value)| key
            == OsStr::new(thinpack_loader::HOST_CONDITIONS_ENV)
            && value.is_some()));
    }

    #[cfg(unix)]
    #[test]
    fn virtual_fd_in_stdio_fails_with_ebadf() {
        let virtual_fd = thinpack_core::FIRST_VIRTUAL_FD;
        let state = thinpack_engine::OpState::new();
        let request = Spawn::parse(exit_command(0), None, "").expect("valid request");
        for spec in [
            format!("fd:{virtual_fd}\0pipe\0pipe"),
            format!("pipe\0pipe\0pipe\0fd:{virtual_fd}"),
        ] {
            let stdio = Stdio::parse(&spec).expect("valid stdio spec");
            let error = run_to_completion(&state, &request, &stdio, Vec::new())
                .expect_err("virtual fd must fail with EBADF");
            let boxed = JsErrorBox::from(error);
            let code = boxed.get_message().split('\0').next().unwrap_or_default();
            assert_eq!(code, "EBADF", "spec={spec}");
            assert_eq!(
                boxed.property("errno"),
                Some(thinpack_core::uv::UV_EBADF.to_string().as_str()),
                "spec={spec}",
            );
        }
    }
}
