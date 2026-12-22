//! Shared platform system-info helpers used by `node:process` and `node:os`.

use std::net::IpAddr;

#[cfg(unix)]
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Uname {
    pub sysname: String,
    pub release: String,
    pub version: String,
    pub machine: String,
    pub nodename: String,
}

#[cfg(unix)]
fn uts_field(field: &[libc::c_char]) -> String {
    // SAFETY: `c_char` has the same size and alignment as `u8`, and the
    // field comes from a zero-initialized `libc::utsname`.
    let bytes = unsafe { std::slice::from_raw_parts(field.as_ptr().cast::<u8>(), field.len()) };
    let slice = std::ffi::CStr::from_bytes_until_nul(bytes).map_or(bytes, std::ffi::CStr::to_bytes);
    String::from_utf8_lossy(slice).into_owned()
}

/// Calls `uname(2)` and returns the decoded fields.
#[cfg(unix)]
#[must_use]
pub fn uname() -> Option<Uname> {
    // SAFETY: `libc::utsname` is a plain C struct of fixed-size `c_char`
    // arrays, so all-zero is a valid initialized value.
    let mut info: libc::utsname = unsafe { std::mem::zeroed() };
    // SAFETY: `&raw mut info` points to a valid, writable `libc::utsname`.
    if unsafe { libc::uname(&raw mut info) } != 0 {
        return None;
    }
    Some(Uname {
        sysname: uts_field(&info.sysname),
        release: uts_field(&info.release),
        version: uts_field(&info.version),
        machine: uts_field(&info.machine),
        nodename: uts_field(&info.nodename),
    })
}

/// Rounds a `cpu MHz` reading from `/proc/cpuinfo` to the nearest integer MHz.
#[cfg(target_os = "linux")]
#[expect(
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    reason = "`cpu MHz` is a small non-negative frequency, so rounding makes the cast exact"
)]
#[must_use]
pub const fn rounded_mhz(mhz: f64) -> u64 {
    mhz.round() as u64
}

/// Returns the kernel clock tick rate (`_SC_CLK_TCK`), defaulting to `100`.
#[cfg(target_os = "linux")]
#[must_use]
pub fn clk_tck() -> u64 {
    // SAFETY: `sysconf(_SC_CLK_TCK)` takes no pointers and is always safe to call.
    let ticks = unsafe { libc::sysconf(libc::_SC_CLK_TCK) };
    u64::try_from(ticks).ok().filter(|&n| n > 0).unwrap_or(100)
}

#[cfg(target_os = "linux")]
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CpuModel {
    pub model: String,
    pub speed: u64,
}

#[cfg(target_os = "linux")]
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CpuInfo {
    pub models: Vec<CpuModel>,
    pub fallback_model: String,
}

/// Parses `/proc/cpuinfo` into per-CPU model/speed entries and a fallback model.
#[cfg(target_os = "linux")]
#[must_use]
pub fn parse_cpuinfo(cpuinfo: &str) -> CpuInfo {
    let mut models: Vec<CpuModel> = Vec::new();
    let mut current: Option<CpuModel> = None;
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
                current = Some(CpuModel {
                    model: String::new(),
                    speed: 0,
                });
            }
            "model name" => {
                if let Some(entry) = &mut current {
                    value.clone_into(&mut entry.model);
                }
            }
            "Model" | "Processor" => {
                if let Some(entry) = &mut current
                    && entry.model.is_empty()
                {
                    value.clone_into(&mut entry.model);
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
                if let Some(entry) = &mut current {
                    entry.speed = value.parse::<f64>().map_or(0, rounded_mhz);
                }
            }
            _ => {}
        }
    }
    if let Some(entry) = current {
        models.push(entry);
    }
    CpuInfo {
        models,
        fallback_model,
    }
}

/// Raw per-CPU tick buckets parsed from `/proc/stat`.
#[cfg(target_os = "linux")]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CpuTimes {
    pub user: u64,
    pub nice: u64,
    pub sys: u64,
    pub idle: u64,
    pub irq: u64,
}

/// Parses per-CPU tick counters from `/proc/stat` (combining `idle + iowait` and `irq + softirq`).
#[cfg(target_os = "linux")]
#[must_use]
pub fn parse_cpu_times(stat: &str) -> Vec<CpuTimes> {
    stat.lines()
        .filter(|line| line.starts_with("cpu") && !line.starts_with("cpu "))
        .map(|line| {
            let mut values = line
                .split_whitespace()
                .skip(1)
                .filter_map(|value| value.parse::<u64>().ok());
            let user = values.next().unwrap_or(0);
            let nice = values.next().unwrap_or(0);
            let sys = values.next().unwrap_or(0);
            let idle = values.next().unwrap_or(0);
            let iowait = values.next().unwrap_or(0);
            let irq = values.next().unwrap_or(0);
            let softirq = values.next().unwrap_or(0);
            CpuTimes {
                user,
                nice,
                sys,
                idle: idle + iowait,
                irq: irq + softirq,
            }
        })
        .collect()
}

/// Combined Linux CPU entry with times converted to milliseconds.
#[cfg(target_os = "linux")]
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Cpu {
    pub model: String,
    pub speed: u64,
    pub user: u64,
    pub nice: u64,
    pub sys: u64,
    pub idle: u64,
    pub irq: u64,
}

/// Reads `/proc/cpuinfo` and `/proc/stat` into per-CPU entries with millisecond counters.
#[cfg(target_os = "linux")]
#[must_use]
pub fn linux_cpus() -> Vec<Cpu> {
    const MILLISECONDS: u64 = 1000;

    let user_hz = clk_tck();
    let cpuinfo = std::fs::read_to_string("/proc/cpuinfo").unwrap_or_default();
    let info = parse_cpuinfo(&cpuinfo);
    let default_model = if info.fallback_model.is_empty() {
        "unknown"
    } else {
        info.fallback_model.as_str()
    };

    let stat = std::fs::read_to_string("/proc/stat").unwrap_or_default();
    let to_ms = |ticks: u64| ticks.saturating_mul(MILLISECONDS) / user_hz;
    parse_cpu_times(&stat)
        .into_iter()
        .enumerate()
        .map(|(index, times)| {
            let (model, speed) = info.models.get(index).map_or((default_model, 0), |entry| {
                (
                    if entry.model.is_empty() {
                        default_model
                    } else {
                        entry.model.as_str()
                    },
                    entry.speed,
                )
            });
            Cpu {
                model: model.to_owned(),
                speed,
                user: to_ms(times.user),
                nice: to_ms(times.nice),
                sys: to_ms(times.sys),
                idle: to_ms(times.idle),
                irq: to_ms(times.irq),
            }
        })
        .collect()
}

/// Parses a KiB entry from `/proc/meminfo` and returns its value in bytes.
#[cfg(target_os = "linux")]
#[must_use]
pub fn parse_meminfo_kb(contents: &str, field: &str) -> Option<u64> {
    contents.lines().find_map(|line| {
        let (key, rest) = line.split_once(':')?;
        if key.trim() != field {
            return None;
        }
        let value = rest.split_whitespace().next()?.parse::<u64>().ok()?;
        Some(value.saturating_mul(1024))
    })
}

/// Reads `MemAvailable` from `/proc/meminfo` in bytes.
#[cfg(target_os = "linux")]
#[must_use]
pub fn mem_available() -> Option<u64> {
    std::fs::read_to_string("/proc/meminfo")
        .ok()
        .and_then(|contents| parse_meminfo_kb(&contents, "MemAvailable"))
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NetworkInterface {
    pub name: String,
    pub mac: [u8; 6],
    pub address: IpAddr,
    pub netmask: IpAddr,
    pub scope_id: Option<u32>,
    pub cidr_prefix: u8,
}

/// Lists active network interfaces reported by the operating system.
///
/// # Errors
///
/// Returns the OS error if enumerating interfaces fails.
pub fn network_interfaces() -> std::io::Result<Vec<NetworkInterface>> {
    Ok(netif::up()?
        .map(|interface| NetworkInterface {
            name: interface.name().to_owned(),
            mac: interface.mac(),
            address: *interface.address(),
            netmask: *interface.netmask(),
            scope_id: interface.scope_id(),
            cidr_prefix: interface.cidr().1,
        })
        .collect())
}
