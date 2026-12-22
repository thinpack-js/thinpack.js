//! Native time-zone data for the JavaScript `Intl.DateTimeFormat` fallback.
//!
//! QuickJS-NG ships without ICU. The fallback formatter in
//! `bootstrap/intl_fallback.js` implements ECMA-402 formatting with CLDR data;
//! these ops supply the IANA transition rules and default time-zone lookup from
//! Jiff (which reads the host zoneinfo database and honors `TZ`).

use std::cell::RefCell;

use jiff::Timestamp;
use jiff::tz::{Offset, TimeZone};
use thinpack_ops::{JsErrorBox, OpDecl, op2};

pub(crate) const OPS: &[OpDecl] = &[op_intl_default_time_zone(), op_intl_time_zone_offset()];

const UNKNOWN_TIME_ZONE: &str = "Etc/Unknown";

thread_local! {
    static LAST_TIME_ZONE: RefCell<Option<(String, TimeZone)>> = const { RefCell::new(None) };
}

/// Parses the fixed-offset identifiers accepted by ECMA-402 (`+09:00`,
/// `+0930`, `+09`) into seconds east of UTC.
fn parse_offset_identifier(text: &str) -> Option<i32> {
    let bytes = text.as_bytes();
    if bytes.len() < 3 || bytes.len() > 6 {
        return None;
    }
    let sign = match bytes[0] {
        b'+' => 1,
        b'-' => -1,
        _ => return None,
    };
    let rest = &bytes[1..];
    let (hours, minutes) = match rest.len() {
        2 => (&rest[..2], None),
        4 => (&rest[..2], Some(&rest[2..4])),
        5 if rest[2] == b':' => (&rest[..2], Some(&rest[3..5])),
        _ => return None,
    };
    let digits = |part: &[u8]| -> Option<i32> {
        part.iter().all(u8::is_ascii_digit).then(|| {
            part.iter()
                .fold(0i32, |value, digit| value * 10 + i32::from(digit - b'0'))
        })
    };
    let hours = digits(hours)?;
    let minutes = minutes.map_or(Some(0), digits)?;
    if hours > 23 || minutes > 59 {
        return None;
    }
    Some(sign * (hours * 3600 + minutes * 60))
}

fn format_offset_identifier(seconds: i32) -> String {
    let sign = if seconds < 0 { '-' } else { '+' };
    let total = seconds.unsigned_abs();
    let hours = total / 3600;
    let minutes = (total % 3600) / 60;
    format!("{sign}{hours:02}:{minutes:02}")
}

fn resolve_time_zone(name: &str) -> Result<TimeZone, JsErrorBox> {
    if name == UNKNOWN_TIME_ZONE {
        return Ok(TimeZone::unknown());
    }
    if let Some(seconds) = parse_offset_identifier(name) {
        let offset = Offset::from_seconds(seconds).map_err(|error| {
            JsErrorBox::range_error(format!("Invalid time zone specified: {name}: {error}"))
        })?;
        return Ok(TimeZone::fixed(offset));
    }
    TimeZone::get(name)
        .map_err(|_| JsErrorBox::range_error(format!("Invalid time zone specified: {name}")))
}

/// Returns the host's default IANA time zone, or `""` when it cannot be
/// determined (or an explicit `TZ` value is invalid).
///
/// `tz_env` carries `process.env.TZ` when the JavaScript process object exists
/// (`process_env` is then `true`; `None` means `TZ` is unset and resolves the
/// host zone). Without a process object, `None` reads the process environment.
#[op2]
#[string]
pub(crate) fn op_intl_default_time_zone(
    #[string] tz_env: Option<&str>,
    process_env: bool,
) -> String {
    let inherited_env = if process_env || tz_env.is_some() {
        None
    } else {
        std::env::var_os("TZ")
    };
    let env_value = tz_env.map_or_else(
        || inherited_env.as_ref().map(|value| value.as_encoded_bytes()),
        |value| Some(value.as_bytes()),
    );
    let time_zone = if let Some(value) = env_value {
        if value.is_empty() {
            return UNKNOWN_TIME_ZONE.to_owned();
        }
        let value = value.strip_prefix(b":").unwrap_or(value);
        if let Ok(text) = std::str::from_utf8(value)
            && let Some(seconds) = parse_offset_identifier(text)
        {
            return format_offset_identifier(seconds);
        }
        match TimeZone::try_system_with_tz_env(Some(value)) {
            Ok(zone) => zone,
            Err(_) => return String::new(),
        }
    } else {
        match TimeZone::try_system() {
            Ok(zone) => zone,
            Err(_) => return String::new(),
        }
    };
    if let Some(name) = time_zone.iana_name() {
        return name.to_owned();
    }
    // POSIX TZ strings and paths resolve to rules without an IANA name; keep
    // the original identifier when it names a zoneinfo entry Node exposes.
    match env_value.and_then(|value| std::str::from_utf8(value).ok()) {
        Some(value) if !value.is_empty() && TimeZone::get(value).is_ok() => value.to_owned(),
        _ => String::new(),
    }
}

fn with_resolved_time_zone<R>(name: &str, f: impl FnOnce(&TimeZone) -> R) -> Result<R, JsErrorBox> {
    LAST_TIME_ZONE.with(|cache| {
        let mut guard = cache.borrow_mut();
        if let Some((cached_name, zone)) = guard.as_ref()
            && cached_name == name
        {
            return Ok(f(zone));
        }
        let zone = resolve_time_zone(name)?;
        let result = f(&zone);
        *guard = Some((name.to_owned(), zone));
        Ok(result)
    })
}

/// Returns `(offset_seconds << 1) | dst` (via `offset * 2 + dst` so negative
/// offsets decode cleanly with `packed >> 1` and `(packed & 1) === 1` in JS).
///
/// `jiff::tz::Offset` is bounded to `±93_599` seconds, so the packed value
/// stays well within `i32`.
#[op2]
pub(crate) fn op_intl_time_zone_offset(
    #[string] time_zone: &str,
    epoch_ms: f64,
) -> Result<i32, JsErrorBox> {
    let truncated = epoch_ms.trunc();
    if !truncated.is_finite() || truncated.abs() > 8_640_000_000_000_000.0 {
        return Err(JsErrorBox::range_error("Invalid time value"));
    }
    #[expect(
        clippy::cast_possible_truncation,
        reason = "the range check above keeps the millisecond value within i64"
    )]
    let millis = truncated as i64;
    let timestamp = Timestamp::from_millisecond(millis)
        .map_err(|_| JsErrorBox::range_error("Invalid time value"))?;
    with_resolved_time_zone(time_zone, |zone| {
        let info = zone.to_offset_info(timestamp);
        let offset = info.offset().seconds();
        let dst = i32::from(info.dst().is_dst());
        offset * 2 + dst
    })
}

#[cfg(test)]
mod tests {
    use super::{format_offset_identifier, parse_offset_identifier};

    #[test]
    fn parses_ecma402_offset_identifiers() {
        assert_eq!(parse_offset_identifier("+09:00"), Some(9 * 3600));
        assert_eq!(parse_offset_identifier("+0930"), Some(9 * 3600 + 30 * 60));
        assert_eq!(parse_offset_identifier("+09"), Some(9 * 3600));
        assert_eq!(parse_offset_identifier("-05:30"), Some(-5 * 3600 - 30 * 60));
        assert_eq!(parse_offset_identifier("+24:00"), None);
        assert_eq!(parse_offset_identifier("+9:00"), None);
        assert_eq!(format_offset_identifier(0), "+00:00");
        assert_eq!(format_offset_identifier(-(3 * 3600 + 30 * 60)), "-03:30");
    }
}
