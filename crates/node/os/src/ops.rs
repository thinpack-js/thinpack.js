use std::fmt::Write as _;
use std::net::IpAddr;

use thinpack_ops::{JsErrorBox, OpDecl, OpValue, op2};

pub(crate) const OPS: &[OpDecl] = &[
    op_os_system_info(),
    op_os_hostname(),
    op_os_available_parallelism(),
    op_os_freemem(),
    op_os_uptime(),
    op_os_loadavg(),
    op_os_cpus(),
    op_os_network_interfaces(),
    op_os_homedir(),
    op_os_tmpdir(),
];

#[expect(
    clippy::cast_precision_loss,
    reason = "JS numbers are IEEE 754 f64; Node reports OS memory, uptime, and CPU counters as JS numbers"
)]
const fn u64_to_f64(value: u64) -> f64 {
    value as f64
}

#[cfg(target_os = "linux")]
const fn c_ulong_to_u64(value: libc::c_ulong) -> u64 {
    #[cfg(target_pointer_width = "64")]
    {
        value
    }
    #[cfg(not(target_pointer_width = "64"))]
    {
        value as u64
    }
}

#[cfg(target_os = "linux")]
struct Uname {
    release: String,
    version: String,
    nodename: String,
}

#[cfg(target_os = "linux")]
fn uts_field(field: &[libc::c_char]) -> String {
    // SAFETY: `c_char` has the same size and alignment as `u8`, and `field` is
    // initialized by `std::mem::zeroed()` followed by `libc::uname`.
    let bytes = unsafe { std::slice::from_raw_parts(field.as_ptr().cast::<u8>(), field.len()) };
    let slice = std::ffi::CStr::from_bytes_until_nul(bytes).map_or(bytes, std::ffi::CStr::to_bytes);
    String::from_utf8_lossy(slice).into_owned()
}

#[cfg(target_os = "linux")]
fn uname_info() -> Option<Uname> {
    // SAFETY: `libc::utsname` is a plain C struct of fixed-size `c_char` arrays,
    // so all-zero is a valid initialized value.
    let mut info: libc::utsname = unsafe { std::mem::zeroed() };
    // SAFETY: `&raw mut info` points to a valid, writable `libc::utsname`.
    if unsafe { libc::uname(&raw mut info) } != 0 {
        return None;
    }
    Some(Uname {
        release: uts_field(&info.release),
        version: uts_field(&info.version),
        nodename: uts_field(&info.nodename),
    })
}

#[cfg(target_os = "linux")]
fn linux_sysinfo() -> Option<libc::sysinfo> {
    // SAFETY: `libc::sysinfo` is a plain C struct of integer fields and padding,
    // so all-zero is a valid initialized value.
    let mut info: libc::sysinfo = unsafe { std::mem::zeroed() };
    // SAFETY: `&raw mut info` points to a valid, writable `libc::sysinfo`.
    if unsafe { libc::sysinfo(&raw mut info) } != 0 {
        return None;
    }
    Some(info)
}

#[cfg(target_os = "linux")]
fn system_info() -> (u64, String, String) {
    let total = linux_sysinfo().map_or(0, |info| {
        c_ulong_to_u64(info.totalram).saturating_mul(u64::from(info.mem_unit).max(1))
    });
    let (release, version) = uname_info().map_or_else(
        || (String::from("unknown"), String::from("unknown")),
        |info| (info.release, info.version),
    );
    (total, release, version)
}

#[cfg(target_os = "linux")]
fn hostname() -> String {
    uname_info().map_or_else(|| String::from("localhost"), |info| info.nodename)
}

#[cfg(target_os = "linux")]
fn freemem() -> u64 {
    linux_sysinfo().map_or(0, |info| {
        c_ulong_to_u64(info.freeram).saturating_mul(u64::from(info.mem_unit).max(1))
    })
}

#[cfg(target_os = "linux")]
fn uptime() -> f64 {
    linux_sysinfo().map_or(0.0, |info| {
        u64::try_from(info.uptime).map_or(0.0, u64_to_f64)
    })
}

#[cfg(target_os = "linux")]
fn loadavg() -> [f64; 3] {
    let mut loads = [0.0_f64; 3];
    // SAFETY: `loads` has room for 3 `c_double` entries, matching the count `3`.
    if unsafe { libc::getloadavg(loads.as_mut_ptr(), 3) } < 0 {
        return [0.0; 3];
    }
    loads
}

#[cfg(not(target_os = "linux"))]
fn memory_info() -> Result<sysinfo::System, sysinfo::Error> {
    use sysinfo::{MemoryRefreshKind, RefreshKind, System};

    System::new_with_specifics(RefreshKind::nothing().with_memory(MemoryRefreshKind::everything()))
}

#[cfg(not(target_os = "linux"))]
fn system_info() -> (u64, String, String) {
    use sysinfo::System;

    #[cfg(windows)]
    let release = System::os_version();
    #[cfg(not(windows))]
    let release = System::kernel_version();

    (
        memory_info().map_or(0, |system| system.total_memory()),
        release.unwrap_or_default(),
        System::long_os_version().unwrap_or_default(),
    )
}

#[cfg(not(target_os = "linux"))]
fn hostname() -> String {
    sysinfo::System::host_name().unwrap_or_default()
}

#[cfg(not(target_os = "linux"))]
fn freemem() -> u64 {
    memory_info().map_or(0, |system| system.available_memory())
}

#[cfg(not(target_os = "linux"))]
fn uptime() -> f64 {
    u64_to_f64(sysinfo::System::uptime().unwrap_or_default())
}

#[cfg(not(target_os = "linux"))]
fn loadavg() -> [f64; 3] {
    #[cfg(windows)]
    {
        [0.0; 3]
    }
    #[cfg(not(windows))]
    {
        sysinfo::System::load_average()
            .map_or([0.0; 3], |loads| [loads.one, loads.five, loads.fifteen])
    }
}

#[op2]
pub(crate) fn op_os_system_info() -> OpValue {
    let (total, release, version) = system_info();
    OpValue::Array(vec![
        OpValue::Number(u64_to_f64(total)),
        OpValue::Text(release),
        OpValue::Text(version),
    ])
}

#[op2]
#[string]
pub(crate) fn op_os_hostname() -> String {
    hostname()
}

#[op2(fast)]
#[number]
pub(crate) fn op_os_available_parallelism() -> usize {
    std::thread::available_parallelism().map_or(1, std::num::NonZeroUsize::get)
}

#[op2(fast)]
#[number]
pub(crate) fn op_os_freemem() -> u64 {
    freemem()
}

#[op2(fast)]
pub(crate) fn op_os_uptime() -> f64 {
    uptime()
}

#[op2]
pub(crate) fn op_os_loadavg() -> OpValue {
    let [one, five, fifteen] = loadavg();
    OpValue::Array(vec![
        OpValue::Number(one),
        OpValue::Number(five),
        OpValue::Number(fifteen),
    ])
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
fn cpus() -> Vec<OpValue> {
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
    let mut fields: Vec<OpValue> = Vec::with_capacity(models.len() * 7);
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
        let to_ms =
            |ticks: u64| OpValue::Number(u64_to_f64(ticks.saturating_mul(MILLISECONDS) / user_hz));
        fields.push(OpValue::Text(model.to_owned()));
        fields.push(OpValue::Number(u64_to_f64(speed)));
        fields.push(to_ms(user));
        fields.push(to_ms(nice));
        fields.push(to_ms(system));
        fields.push(to_ms(idle + iowait));
        fields.push(to_ms(irq + softirq));
    }
    fields
}

// Shared by every non-Linux target: per-cpu brand and frequency are real, but
// per-cpu times are not collected (the Windows build reports zeros the same
// way).
#[cfg(not(target_os = "linux"))]
fn cpus() -> Vec<OpValue> {
    use sysinfo::{CpuRefreshKind, RefreshKind, System};

    let Ok(system) = System::new_with_specifics(
        RefreshKind::nothing().with_cpu(CpuRefreshKind::nothing().with_frequency()),
    ) else {
        return Vec::new();
    };
    let cpus = system.cpus();
    if cpus.is_empty() {
        return vec![
            OpValue::Text(String::from("unknown")),
            OpValue::Number(0.0),
            OpValue::Number(0.0),
            OpValue::Number(0.0),
            OpValue::Number(0.0),
            OpValue::Number(0.0),
            OpValue::Number(0.0),
        ];
    }
    let mut fields = Vec::with_capacity(cpus.len() * 7);
    for cpu in cpus {
        let brand = cpu.brand();
        fields.push(OpValue::Text(if brand.is_empty() {
            String::from("unknown")
        } else {
            brand.to_owned()
        }));
        fields.push(OpValue::Number(u64_to_f64(cpu.frequency())));
        fields.extend(std::iter::repeat_n(OpValue::Number(0.0), 5));
    }
    fields
}

#[op2]
pub(crate) fn op_os_cpus() -> OpValue {
    OpValue::Array(cpus())
}

#[op2]
#[string]
pub(crate) fn op_os_network_interfaces() -> Result<String, JsErrorBox> {
    let interfaces = netif::up().map_err(|error| {
        let errno = error.raw_os_error().unwrap_or(5);
        JsErrorBox::new("Error", (-errno).to_string())
    })?;
    let mut out = String::new();
    for (index, interface) in interfaces.into_iter().enumerate() {
        if index != 0 {
            out.push('\n');
        }
        let address = interface.address();
        let family = match address {
            IpAddr::V4(_) => "IPv4",
            IpAddr::V6(_) => "IPv6",
        };
        let (cidr, prefix) = interface.cidr();
        let [b0, b1, b2, b3, b4, b5] = interface.mac();
        let _ = write!(
            out,
            "{}\0{address}\0{}\0{family}\0{b0:02x}:{b1:02x}:{b2:02x}:{b3:02x}:{b4:02x}:{b5:02x}\0{}\0{cidr}/{prefix}\0{}",
            interface.name(),
            interface.netmask(),
            u8::from(address.is_loopback()),
            interface.scope_id().unwrap_or(0),
        );
    }
    Ok(out)
}

#[op2]
#[string]
pub(crate) fn op_os_homedir() -> String {
    dirs::home_dir().map_or_else(String::new, |path| path.to_string_lossy().into_owned())
}

#[op2]
#[string]
pub(crate) fn op_os_tmpdir() -> String {
    std::env::temp_dir().to_string_lossy().into_owned()
}

#[cfg(test)]
mod tests {
    use thinpack_ops::OpValue;

    use super::{cpus, freemem, hostname, loadavg, system_info, uptime};

    #[test]
    fn host_metrics_report_valid_values() {
        let (total, release, version) = system_info();
        assert!(total > 0);
        assert_ne!(release, "");
        assert_ne!(version, "");
        assert_ne!(hostname(), "");

        let free = freemem();
        assert!(free <= total);
        let up = uptime();
        assert!(up.is_finite() && up >= 0.0);

        let loads = loadavg();
        assert!(loads.iter().all(|value| value.is_finite() && *value >= 0.0));

        let cpu_fields = cpus();
        let (chunks, remainder) = cpu_fields.as_chunks::<7>();
        assert_ne!(chunks.len(), 0);
        assert_eq!(remainder.len(), 0);
        for chunk in chunks {
            assert!(matches!(chunk[0], OpValue::Text(_)));
            assert!(chunk[1..].iter().all(|v| matches!(v, OpValue::Number(_))));
        }
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn parse_cpuinfo_handles_x86_and_arm64() {
        use super::parse_cpuinfo;

        let x86 = "\
processor\t: 0
model name\t: Intel Core
cpu MHz\t\t: 2400.4

processor\t: 1
model name\t: Intel Core
cpu MHz\t\t: 2400.6
";
        let (models, fallback) = parse_cpuinfo(x86);
        assert_eq!(
            models,
            vec![
                (String::from("Intel Core"), 2400),
                (String::from("Intel Core"), 2401),
            ]
        );
        assert_eq!(fallback, "");

        let arm64 = "\
processor\t: 0
BogoMIPS\t: 100.00
CPU part\t: 0xd0c

processor\t: 1
BogoMIPS\t: 100.00
CPU part\t: 0xd0c
Hardware\t: ARM Neoverse
";
        let (models, fallback) = parse_cpuinfo(arm64);
        assert_eq!(models, vec![(String::new(), 0), (String::new(), 0)]);
        assert_eq!(fallback, "ARM Neoverse");
    }
}
