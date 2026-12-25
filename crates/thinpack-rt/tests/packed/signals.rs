//! Unix signal handlers in packed executables.
//!
//! Each case builds a packed runtime, waits for the app to install its
//! listeners, sends a real signal, and checks the handler output and process
//! exit status (success, explicit failure, or default signal termination).

use std::io::{BufRead, BufReader, Read};
use std::path::Path;
use std::process::{Child, Command, ExitStatus, Stdio};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError};
use std::thread;
use std::time::Instant;

use std::os::unix::process::ExitStatusExt as _;

use super::super::wait::PollDelay;
use super::super::{
    Cli, Outcome, configure_process_group, describe_status, kill_process_group, truncate,
};
use super::{TEST_TIMEOUT, TempDir, build_packed_payload};

const HANDLER_SOURCE: &str = r"
const signal = process.argv[2];
const signum = Number(process.argv[3]);
if (process.listenerCount(signal) !== 0) throw new Error('unexpected initial listeners');
process.on(signal, function(name, code) {
  if (this !== process) throw new Error('listener `this` is not process');
  if (name !== signal || code !== signum) throw new Error(`unexpected ${name} ${code}`);
  console.log(`handled ${name} ${code}`);
  process.exit(0);
});
if (process.listenerCount(signal) !== 1) throw new Error('listener was not counted');
console.log('ready');
setInterval(() => {}, 1000);
";

const LIFECYCLE_SOURCE: &str = r"
const mode = process.argv[2];
if (mode === 'once') {
  const once = (name, code) => console.log(`once ${name} ${code}`);
  process.on('SIGTERM', () => {
    console.log(`on ${process.listenerCount('SIGTERM')}`);
    setTimeout(() => {
      console.log(`after ${process.listenerCount('SIGTERM')}`);
      process.exit(0);
    }, 20);
  });
  process.once('SIGTERM', once);
  if (process.listenerCount('SIGTERM') !== 2) throw new Error('once was not counted');
  if (process.listeners('SIGTERM')[1] !== once) throw new Error('listeners did not unwrap once');
  if (process.rawListeners('SIGTERM')[1].listener !== once) {
    throw new Error('rawListeners did not expose the once wrapper');
  }
  console.log('ready');
  setInterval(() => {}, 1000);
} else if (mode === 'remove-one') {
  const removed = () => console.log('removed');
  process.on('SIGTERM', removed);
  process.on('SIGTERM', () => {
    console.log('kept');
    process.exit(0);
  });
  process.removeListener('SIGTERM', removed);
  if (process.listenerCount('SIGTERM') !== 1) throw new Error('removeListener count');
  console.log('ready');
  setInterval(() => {}, 1000);
} else if (mode === 'remove-all') {
  process.on('SIGTERM', () => console.log('removed'));
  process.removeAllListeners('SIGTERM');
  if (process.listenerCount('SIGTERM') !== 0) throw new Error('removeAllListeners count');
  console.log('ready');
  setInterval(() => {}, 1000);
} else if (mode === 'readd') {
  const listener = () => console.log('removed');
  process.on('SIGTERM', listener);
  process.removeListener('SIGTERM', listener);
  process.on('SIGTERM', (name, code) => {
    console.log(`readded ${name} ${code}`);
    process.exit(0);
  });
  console.log('ready');
  setInterval(() => {}, 1000);
} else if (mode === 'throw') {
  process.on('SIGTERM', () => {
    throw new Error('signal boom');
  });
  console.log('ready');
  setInterval(() => {}, 1000);
} else if (mode === 'unref') {
  process.on('SIGTERM', () => console.log('unexpected signal'));
  console.log('ready');
} else {
  throw new Error(`unknown mode ${mode}`);
}
";

const DEFAULT_SOURCE: &str = r"
console.log('ready');
setInterval(() => {}, 1000);
";

pub(super) struct SignalTest {
    pub(super) name: &'static str,
    run: fn() -> Result<(), String>,
}

const TESTS: &[SignalTest] = &[
    SignalTest {
        name: "packed::signals-handlers",
        run: run_handlers,
    },
    SignalTest {
        name: "packed::signals-lifecycle",
        run: run_lifecycle,
    },
    SignalTest {
        name: "packed::signals-default-termination",
        run: run_default_termination,
    },
];

pub(super) fn selected(cli: &Cli) -> Vec<&'static SignalTest> {
    TESTS.iter().filter(|test| cli.matches(test.name)).collect()
}

pub(super) fn print_list(cli: &Cli) {
    for test in selected(cli) {
        println!("{}", test.name);
    }
}

pub(super) fn run_test(test: &SignalTest) -> Outcome {
    match (test.run)() {
        Ok(()) => Outcome::Passed,
        Err(report) => Outcome::Failed(report),
    }
}

fn build(slot: &str, source: &str) -> Result<(TempDir, std::path::PathBuf), String> {
    let directory =
        TempDir::new(slot).map_err(|error| format!("cannot create test dir: {error}"))?;
    let files = [("/__thinpack__/main.js", source)];
    let binary = build_packed_payload("/__thinpack__/main.js", &files, &[], directory.path())
        .map_err(|error| format!("cannot build packed test executable: {error}"))?;
    Ok((directory, binary))
}

fn run_handlers() -> Result<(), String> {
    let (directory, binary) = build("signals-handlers", HANDLER_SOURCE)?;
    for (name, number, signal) in [
        ("SIGTERM", "15", libc::SIGTERM),
        ("SIGINT", "2", libc::SIGINT),
        ("SIGHUP", "1", libc::SIGHUP),
    ] {
        let result = run_packed(
            directory.path(),
            &binary,
            &[name, number],
            Some("ready"),
            Some(signal),
        )
        .map_err(|error| format!("{name}: {error}"))?;
        if !result.status.success() {
            return Err(format!(
                "{name}: exited with {}\n{}",
                describe_status(result.status),
                truncate(&result.output)
            ));
        }
        let expected = format!("handled {name} {number}");
        if !result.output.contains(&expected) {
            return Err(format!(
                "{name}: output did not contain `{expected}`\n{}",
                truncate(&result.output)
            ));
        }
    }
    Ok(())
}

fn run_lifecycle() -> Result<(), String> {
    let (directory, binary) = build("signals-lifecycle", LIFECYCLE_SOURCE)?;

    let once = run_packed(
        directory.path(),
        &binary,
        &["once"],
        Some("ready"),
        Some(libc::SIGTERM),
    )
    .map_err(|error| format!("once: {error}"))?;
    if !once.status.success()
        || !once.output.contains("on 2")
        || !once.output.contains("once SIGTERM 15")
        || !once.output.contains("after 1")
    {
        return Err(format!(
            "once: exited with {}\n{}",
            describe_status(once.status),
            truncate(&once.output)
        ));
    }

    let removed_one = run_packed(
        directory.path(),
        &binary,
        &["remove-one"],
        Some("ready"),
        Some(libc::SIGTERM),
    )
    .map_err(|error| format!("remove-one: {error}"))?;
    if !removed_one.status.success()
        || !removed_one.output.contains("kept")
        || removed_one.output.contains("removed")
    {
        return Err(format!(
            "remove-one: exited with {}\n{}",
            describe_status(removed_one.status),
            truncate(&removed_one.output)
        ));
    }

    let removed_all = run_packed(
        directory.path(),
        &binary,
        &["remove-all"],
        Some("ready"),
        Some(libc::SIGTERM),
    )
    .map_err(|error| format!("remove-all: {error}"))?;
    if removed_all.status.signal() != Some(libc::SIGTERM) || removed_all.output.contains("removed")
    {
        return Err(format!(
            "remove-all: expected SIGTERM termination, got {}\n{}",
            describe_status(removed_all.status),
            truncate(&removed_all.output)
        ));
    }

    let readded = run_packed(
        directory.path(),
        &binary,
        &["readd"],
        Some("ready"),
        Some(libc::SIGTERM),
    )
    .map_err(|error| format!("readd: {error}"))?;
    if !readded.status.success() || !readded.output.contains("readded SIGTERM 15") {
        return Err(format!(
            "readd: exited with {}\n{}",
            describe_status(readded.status),
            truncate(&readded.output)
        ));
    }

    let thrown = run_packed(
        directory.path(),
        &binary,
        &["throw"],
        Some("ready"),
        Some(libc::SIGTERM),
    )
    .map_err(|error| format!("throw: {error}"))?;
    if thrown.status.code() != Some(1) || !thrown.output.contains("signal boom") {
        return Err(format!(
            "throw: expected exit code 1 with the listener error, got {}\n{}",
            describe_status(thrown.status),
            truncate(&thrown.output)
        ));
    }

    let unref = run_packed(directory.path(), &binary, &["unref"], None, None)
        .map_err(|error| format!("unref: {error}"))?;
    if !unref.status.success() || !unref.output.contains("ready") {
        return Err(format!(
            "unref: signal listener held the loop open or failed: {}\n{}",
            describe_status(unref.status),
            truncate(&unref.output)
        ));
    }
    Ok(())
}

fn run_default_termination() -> Result<(), String> {
    let (directory, binary) = build("signals-default-termination", DEFAULT_SOURCE)?;
    let result = run_packed(
        directory.path(),
        &binary,
        &[],
        Some("ready"),
        Some(libc::SIGTERM),
    )?;
    if result.status.signal() != Some(libc::SIGTERM) {
        return Err(format!(
            "expected default SIGTERM termination, got {}\n{}",
            describe_status(result.status),
            truncate(&result.output)
        ));
    }
    Ok(())
}

struct RunOutput {
    status: ExitStatus,
    output: String,
}

fn run_packed(
    directory: &Path,
    binary: &Path,
    args: &[&str],
    ready: Option<&str>,
    signal: Option<i32>,
) -> Result<RunOutput, String> {
    let mut command = Command::new(binary);
    command
        .args(args)
        .current_dir(directory)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    configure_process_group(&mut command);
    let mut child = command
        .spawn()
        .map_err(|error| format!("cannot spawn packed executable: {error}"))?;
    let pid = child.id();
    let stdout = child
        .stdout
        .take()
        .ok_or_else(|| "packed executable stdout is not piped".to_owned())?;
    let stderr = child
        .stderr
        .take()
        .ok_or_else(|| "packed executable stderr is not piped".to_owned())?;
    let (sender, receiver) = mpsc::channel();
    let stdout_reader = spawn_reader(stdout, false, sender.clone());
    let stderr_reader = spawn_reader(stderr, true, sender);
    let mut output = String::new();

    let outcome = drive(
        &mut child,
        &receiver,
        &mut output,
        ready,
        signal,
        Instant::now() + TEST_TIMEOUT,
    );
    if outcome.is_err() {
        kill_process_group(pid);
        let _ = child.kill();
        let _ = child.wait();
    }
    let _ = stdout_reader.join();
    let _ = stderr_reader.join();
    for (_, line) in receiver.try_iter() {
        output.push_str(&line);
        output.push('\n');
    }
    match outcome {
        Ok(status) => {
            kill_process_group(pid);
            Ok(RunOutput { status, output })
        }
        Err(error) => Err(format!("{error}\n{}", truncate(&output))),
    }
}

fn drive(
    child: &mut Child,
    receiver: &Receiver<(bool, String)>,
    output: &mut String,
    ready: Option<&str>,
    signal: Option<i32>,
    deadline: Instant,
) -> Result<ExitStatus, String> {
    if let Some(marker) = ready {
        wait_for_line(receiver, marker, deadline, output)?;
    }
    if let Some(signal) = signal {
        send_signal(child.id(), signal)?;
    }
    wait_for_exit(child, deadline)
}

fn wait_for_line(
    receiver: &Receiver<(bool, String)>,
    marker: &str,
    deadline: Instant,
    output: &mut String,
) -> Result<(), String> {
    loop {
        let remaining = deadline
            .checked_duration_since(Instant::now())
            .unwrap_or_default();
        if remaining.is_zero() {
            return Err(format!("timed out waiting for `{marker}`"));
        }
        match receiver.recv_timeout(remaining) {
            Ok((is_err, line)) => {
                output.push_str(&line);
                output.push('\n');
                if !is_err && line == marker {
                    return Ok(());
                }
            }
            Err(RecvTimeoutError::Timeout) => {
                return Err(format!("timed out waiting for `{marker}`"));
            }
            Err(RecvTimeoutError::Disconnected) => {
                return Err(format!("exited before printing `{marker}`"));
            }
        }
    }
}

fn wait_for_exit(child: &mut Child, deadline: Instant) -> Result<ExitStatus, String> {
    let mut poll = PollDelay::new();
    loop {
        match child.try_wait() {
            Ok(Some(status)) => return Ok(status),
            Ok(None) => {}
            Err(error) => return Err(format!("cannot wait for packed executable: {error}")),
        }
        if Instant::now() >= deadline {
            return Err(format!("timed out after {} ms", TEST_TIMEOUT.as_millis()));
        }
        poll.sleep();
    }
}

fn send_signal(pid: u32, signal: i32) -> Result<(), String> {
    let pid =
        libc::pid_t::try_from(pid).map_err(|_| format!("child pid {pid} does not fit in pid_t"))?;
    // SAFETY: `pid` is the child spawned by this test; kill only sends a signal.
    if unsafe { libc::kill(pid, signal) } != 0 {
        return Err(format!(
            "cannot send signal {signal}: {}",
            std::io::Error::last_os_error()
        ));
    }
    Ok(())
}

fn spawn_reader(
    stream: impl Read + Send + 'static,
    is_err: bool,
    sender: mpsc::Sender<(bool, String)>,
) -> thread::JoinHandle<()> {
    thread::spawn(move || {
        let mut reader = BufReader::new(stream);
        let mut line = String::new();
        loop {
            line.clear();
            match reader.read_line(&mut line) {
                Ok(0) | Err(_) => break,
                Ok(_) => {
                    let text = line.trim_end_matches(['\r', '\n']).to_owned();
                    if sender.send((is_err, text)).is_err() {
                        break;
                    }
                }
            }
        }
    })
}
