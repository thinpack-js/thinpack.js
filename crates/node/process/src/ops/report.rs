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
        if let Some(info) = unix::uname() {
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
const fn windows_machine() -> &'static str {
    match std::env::consts::ARCH {
        "x86_64" => "AMD64",
        "aarch64" => "ARM64",
        "x86" => "x86",
        other => other,
    }
}

#[cfg(unix)]
mod unix {
    pub(super) struct Uname {
        pub(super) sysname: String,
        pub(super) release: String,
        pub(super) version: String,
        pub(super) machine: String,
        pub(super) nodename: String,
    }

    fn field(field: &[libc::c_char]) -> String {
        // SAFETY: `c_char` has the same size and alignment as `u8`, and the
        // field comes from a zero-initialized `libc::utsname`.
        let bytes = unsafe { std::slice::from_raw_parts(field.as_ptr().cast::<u8>(), field.len()) };
        let slice =
            std::ffi::CStr::from_bytes_until_nul(bytes).map_or(bytes, std::ffi::CStr::to_bytes);
        String::from_utf8_lossy(slice).into_owned()
    }

    pub(super) fn uname() -> Option<Uname> {
        // SAFETY: `libc::utsname` is a plain C struct of fixed-size `c_char`
        // arrays, so all-zero is a valid initialized value.
        let mut info: libc::utsname = unsafe { std::mem::zeroed() };
        // SAFETY: `&raw mut info` points to a valid, writable `libc::utsname`.
        if unsafe { libc::uname(&raw mut info) } != 0 {
            return None;
        }
        Some(Uname {
            sysname: field(&info.sysname),
            release: field(&info.release),
            version: field(&info.version),
            machine: field(&info.machine),
            nodename: field(&info.nodename),
        })
    }
}

#[cfg(target_os = "linux")]
#[expect(
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    reason = "`cpu MHz` is a small non-negative frequency, so rounding makes the cast exact"
)]
const fn rounded_mhz(mhz: f64) -> u64 {
    mhz.round() as u64
}

#[cfg(target_os = "linux")]
fn clk_tck() -> u64 {
    // SAFETY: `sysconf(_SC_CLK_TCK)` takes no pointers and is always safe to call.
    let ticks = unsafe { libc::sysconf(libc::_SC_CLK_TCK) };
    u64::try_from(ticks).ok().filter(|&n| n > 0).unwrap_or(100)
}

#[cfg(target_os = "linux")]
fn parse_cpuinfo(cpuinfo: &str) -> (Vec<(String, u64)>, String) {
    let mut models: Vec<(String, u64)> = Vec::new();
    let mut current: Option<(String, u64)> = None;
    let mut fallback_model = String::new();

    for line in cpuinfo.lines() {
        let Some((key, value)) = line.split_once(':') else {
            continue;
        };
        let value = value.trim();
        match key.trim() {
            "processor" => {
                if let Some(entry) = current.take() {
                    models.push(entry);
                }
                current = Some((String::new(), 0));
            }
            "model name" => {
                if let Some((model, _)) = &mut current {
                    value.clone_into(model);
                }
            }
            "Model" | "Processor" => {
                if let Some((model, _)) = &mut current
                    && model.is_empty()
                {
                    value.clone_into(model);
                } else if fallback_model.is_empty() {
                    value.clone_into(&mut fallback_model);
                }
            }
            "Hardware" => {
                if fallback_model.is_empty() {
                    value.clone_into(&mut fallback_model);
                }
            }
            "cpu MHz" => {
                if let Some((_, speed)) = &mut current {
                    *speed = value.parse::<f64>().map_or(0, rounded_mhz);
                }
            }
            _ => {}
        }
    }
    if let Some(entry) = current {
        models.push(entry);
    }
    (models, fallback_model)
}

#[cfg(target_os = "linux")]
fn cpus() -> OpValue {
    const MILLISECONDS: u64 = 1000;

    let user_hz = clk_tck();
    let cpuinfo = std::fs::read_to_string("/proc/cpuinfo").unwrap_or_default();
    let (models, fallback_model) = parse_cpuinfo(&cpuinfo);
    let default_model = if fallback_model.is_empty() {
        "unknown"
    } else {
        fallback_model.as_str()
    };

    let stat = std::fs::read_to_string("/proc/stat").unwrap_or_default();
    let mut cpus = Vec::new();
    let mut index = 0;
    for line in stat.lines() {
        if !line.starts_with("cpu") || line.starts_with("cpu ") {
            continue;
        }
        let mut values = line
            .split_whitespace()
            .skip(1)
            .filter_map(|value| value.parse::<u64>().ok());
        let user = values.next().unwrap_or(0);
        let nice = values.next().unwrap_or(0);
        let system = values.next().unwrap_or(0);
        let idle = values.next().unwrap_or(0);
        let iowait = values.next().unwrap_or(0);
        let irq = values.next().unwrap_or(0);
        let softirq = values.next().unwrap_or(0);
        let (model, speed) = models.get(index).map_or((default_model, 0), |(m, s)| {
            (
                if m.is_empty() {
                    default_model
                } else {
                    m.as_str()
                },
                *s,
            )
        });
        index += 1;
        let to_ms = |ticks: u64| number(ticks.saturating_mul(MILLISECONDS) / user_hz);
        cpus.push(object(vec![
            ("model", text(model)),
            ("speed", number(speed)),
            ("user", to_ms(user)),
            ("nice", to_ms(nice)),
            ("sys", to_ms(system)),
            ("idle", to_ms(idle + iowait)),
            ("irq", to_ms(irq + softirq)),
        ]));
    }
    OpValue::Array(cpus)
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
    let Ok(interfaces) = netif::up() else {
        return OpValue::Array(Vec::new());
    };
    let entries = interfaces
        .into_iter()
        .map(|interface| {
            let address = interface.address();
            let family = match address {
                IpAddr::V4(_) => "IPv4",
                IpAddr::V6(_) => "IPv6",
            };
            let [b0, b1, b2, b3, b4, b5] = interface.mac();
            let mut fields = vec![
                ("name", text(interface.name())),
                ("internal", OpValue::Bool(address.is_loopback())),
                (
                    "mac",
                    text(format!(
                        "{b0:02x}:{b1:02x}:{b2:02x}:{b3:02x}:{b4:02x}:{b5:02x}"
                    )),
                ),
                ("address", text(address.to_string())),
                ("netmask", text(interface.netmask().to_string())),
                ("family", text(family)),
            ];
            if address.is_ipv6() {
                fields.push((
                    "scopeid",
                    number(u64::from(interface.scope_id().unwrap_or(0))),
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
