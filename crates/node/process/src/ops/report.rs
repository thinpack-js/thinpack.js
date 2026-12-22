//! Host metadata and file output for `process.report`.
//!
//! Report assembly lives in `process.js`; this module supplies the values the
//! runtime cannot derive from process state alone and writes report files
//! directly, without depending on the optional `fs` or `path` capabilities.

use std::net::IpAddr;

use thinpack_ops::{OpValue, op2};

use super::platform;

#[expect(
    clippy::cast_precision_loss,
    reason = "JavaScript report numbers are IEEE 754 f64"
)]
const fn number(value: u64) -> OpValue {
    OpValue::Number(value as f64)
}

fn text(value: impl Into<String>) -> OpValue {
    OpValue::Text(value.into())
}

fn object(entries: Vec<(&str, OpValue)>) -> OpValue {
    OpValue::Object(
        entries
            .into_iter()
            .map(|(key, value)| (key.to_owned(), value))
            .collect(),
    )
}

#[op2]
pub(crate) fn op_process_report_metadata() -> OpValue {
    let mut entries: Vec<(String, OpValue)> = Vec::new();

    #[cfg(unix)]
    {
        if let Some(info) = crate::sysinfo::uname() {
            entries.push(("osName".into(), text(info.sysname)));
            entries.push(("osRelease".into(), text(info.release)));
            entries.push(("osVersion".into(), text(info.version)));
            entries.push(("osMachine".into(), text(info.machine)));
            entries.push(("host".into(), text(info.nodename)));
        }
    }
    #[cfg(windows)]
    {
        entries.push(("osName".into(), text("Windows_NT")));
        entries.push(("osMachine".into(), text(windows_machine())));
        let host = std::env::var("COMPUTERNAME").unwrap_or_else(|_| String::from("localhost"));
        entries.push(("host".into(), text(host)));
    }
    if let Some(version) = glibc_version() {
        entries.push(("glibcVersionRuntime".into(), text(version)));
    }
    entries.push(("wordSize".into(), OpValue::Number(f64::from(usize::BITS))));
    entries.push(("cpus".into(), cpus()));
    entries.push(("networkInterfaces".into(), network_interfaces()));
    entries.push(("userLimits".into(), user_limits()));
    entries.push(("sharedObjects".into(), shared_objects()));
    let available = platform::available_memory();
    entries.push(("freeMemory".into(), number(available)));
    entries.push(("availableMemory".into(), number(available)));
    entries.push(("totalMemory".into(), number(platform::total_memory())));

    OpValue::Object(entries)
}

#[op2]
pub(crate) fn op_process_report_write(#[string] path: &str, #[string] contents: &str) -> i32 {
    std::fs::write(path, contents).map_or_else(|error| error.raw_os_error().unwrap_or(1), |()| 0)
}

#[cfg(all(unix, target_env = "gnu"))]
fn glibc_version() -> Option<String> {
    unsafe extern "C" {
        fn gnu_get_libc_version() -> *const libc::c_char;
    }
    // SAFETY: the glibc symbol takes no arguments and returns a static C string.
    let pointer = unsafe { gnu_get_libc_version() };
    if pointer.is_null() {
        return None;
    }
    // SAFETY: glibc's version string is a static NUL-terminated buffer.
    Some(
        unsafe { std::ffi::CStr::from_ptr(pointer) }
            .to_string_lossy()
            .into_owned(),
    )
}

#[cfg(not(all(unix, target_env = "gnu")))]
fn glibc_version() -> Option<String> {
    None
}

#[cfg(windows)]
fn windows_machine() -> &'static str {
    match std::env::consts::ARCH {
        "x86_64" => "AMD64",
        "aarch64" => "ARM64",
        "x86" => "x86",
        other => other,
    }
}

#[cfg(target_os = "linux")]
fn cpus() -> OpValue {
    let entries = crate::sysinfo::linux_cpus()
        .into_iter()
        .map(|cpu| {
            object(vec![
                ("model", text(cpu.model)),
                ("speed", number(cpu.speed)),
                ("user", number(cpu.user)),
                ("nice", number(cpu.nice)),
                ("sys", number(cpu.sys)),
                ("idle", number(cpu.idle)),
                ("irq", number(cpu.irq)),
            ])
        })
        .collect();
    OpValue::Array(entries)
}

#[cfg(not(target_os = "linux"))]
fn cpus() -> OpValue {
    let count = std::thread::available_parallelism().map_or(1, std::num::NonZeroUsize::get);
    let mut cpus = Vec::with_capacity(count);
    for _ in 0..count {
        cpus.push(object(vec![
            ("model", text("unknown")),
            ("speed", number(0)),
            ("user", number(0)),
            ("nice", number(0)),
            ("sys", number(0)),
            ("idle", number(0)),
            ("irq", number(0)),
        ]));
    }
    OpValue::Array(cpus)
}

fn network_interfaces() -> OpValue {
    let Ok(interfaces) = crate::sysinfo::network_interfaces() else {
        return OpValue::Array(Vec::new());
    };
    let entries = interfaces
        .into_iter()
        .map(|interface| {
            let family = match interface.address {
                IpAddr::V4(_) => "IPv4",
                IpAddr::V6(_) => "IPv6",
            };
            let [b0, b1, b2, b3, b4, b5] = interface.mac;
            let mut fields = vec![
                ("name", text(interface.name)),
                ("internal", OpValue::Bool(interface.address.is_loopback())),
                (
                    "mac",
                    text(format!(
                        "{b0:02x}:{b1:02x}:{b2:02x}:{b3:02x}:{b4:02x}:{b5:02x}"
                    )),
                ),
                ("address", text(interface.address.to_string())),
                ("netmask", text(interface.netmask.to_string())),
                ("family", text(family)),
            ];
            if interface.address.is_ipv6() {
                fields.push((
                    "scopeid",
                    number(u64::from(interface.scope_id.unwrap_or(0))),
                ));
            }
            object(fields)
        })
        .collect();
    OpValue::Array(entries)
}

#[cfg(unix)]
#[expect(
    clippy::cast_precision_loss,
    reason = "JavaScript report numbers are IEEE 754 f64"
)]
fn rlimit_value(value: libc::rlim_t) -> OpValue {
    if value == libc::RLIM_INFINITY {
        OpValue::Text(String::from("unlimited"))
    } else {
        OpValue::Number(value as f64)
    }
}

#[cfg(unix)]
fn user_limits() -> OpValue {
    let limits = [
        ("core_file_size_blocks", libc::RLIMIT_CORE),
        ("data_seg_size_bytes", libc::RLIMIT_DATA),
        ("file_size_blocks", libc::RLIMIT_FSIZE),
        ("max_locked_memory_bytes", libc::RLIMIT_MEMLOCK),
        ("max_memory_size_bytes", libc::RLIMIT_RSS),
        ("open_files", libc::RLIMIT_NOFILE),
        ("stack_size_bytes", libc::RLIMIT_STACK),
        ("cpu_time_seconds", libc::RLIMIT_CPU),
        ("max_user_processes", libc::RLIMIT_NPROC),
        ("virtual_memory_bytes", libc::RLIMIT_AS),
    ];
    let mut entries = Vec::new();
    for (name, resource) in limits {
        // SAFETY: `getrlimit` writes a plain `rlimit` struct into the provided pointer.
        let mut limit: libc::rlimit = unsafe { std::mem::zeroed() };
        // SAFETY: `&raw mut limit` is a valid writable pointer for `getrlimit`.
        if unsafe { libc::getrlimit(resource, &raw mut limit) } == 0 {
            entries.push((
                name.to_owned(),
                object(vec![
                    ("soft", rlimit_value(limit.rlim_cur)),
                    ("hard", rlimit_value(limit.rlim_max)),
                ]),
            ));
        }
    }
    OpValue::Object(entries)
}

#[cfg(not(unix))]
fn user_limits() -> OpValue {
    OpValue::Object(Vec::new())
}

#[cfg(target_os = "linux")]
fn shared_objects() -> OpValue {
    let contents = std::fs::read_to_string("/proc/self/maps").unwrap_or_default();
    let mut seen = std::collections::HashSet::new();
    let mut objects = Vec::new();
    if contents.lines().any(|line| line.contains("[vdso]")) {
        objects.push(text("linux-vdso.so.1"));
    }
    for line in contents.lines() {
        let Some(path) = line.split_whitespace().nth(5) else {
            continue;
        };
        if path.starts_with('/') && path.contains(".so") && seen.insert(path.to_owned()) {
            objects.push(text(path));
        }
    }
    OpValue::Array(objects)
}

#[cfg(not(target_os = "linux"))]
fn shared_objects() -> OpValue {
    OpValue::Array(Vec::new())
}
