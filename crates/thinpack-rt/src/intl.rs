//! Native time-zone data for the JavaScript `Intl.DateTimeFormat` fallback.
//!
//! QuickJS-NG ships without ICU. The fallback formatter in
//! `bootstrap/intl_fallback.js` implements ECMA-402 formatting with CLDR data;
//! these ops supply the IANA transition rules and default time-zone lookup from
//! Jiff (which reads the host zoneinfo database and honors `TZ`).

use std::cell::RefCell;
use std::cmp::Ordering;

use jiff::Timestamp;
use jiff::tz::{Offset, TimeZone, TimeZoneDatabase};
use thinpack_ops::{JsErrorBox, OpDecl, op2};

pub(crate) const OPS: &[OpDecl] = &[op_intl_default_time_zone(), op_intl_time_zone_offset()];

const UNKNOWN_TIME_ZONE: &str = "Etc/Unknown";

/// Fallback map from CLDR/ICU canonical time-zone names that are IANA `Link`
/// entries (or POSIX zones moved to Debian's `tzdata-legacy`) to their modern
/// IANA zoneinfo identifiers.
///
/// Kept sorted in ASCII-lowercase order for allocation-free binary search.
/// Four entries chain through their `zone.tab` rename before their
/// `zone1970.tab` primary zone (e.g. `Pacific/Truk` -> `Pacific/Chuuk` ->
/// `Pacific/Port_Moresby`) so hosts with either full `tzdata` or minimal
/// `zone1970.tab`-only zoneinfo resolve cleanly.
const ZONEINFO_FALLBACKS: &[(&str, &str)] = &[
    ("Africa/Accra", "Africa/Abidjan"),
    ("Africa/Addis_Ababa", "Africa/Nairobi"),
    ("Africa/Asmara", "Africa/Nairobi"),
    ("Africa/Asmera", "Africa/Asmara"),
    ("Africa/Bamako", "Africa/Abidjan"),
    ("Africa/Bangui", "Africa/Lagos"),
    ("Africa/Banjul", "Africa/Abidjan"),
    ("Africa/Blantyre", "Africa/Maputo"),
    ("Africa/Brazzaville", "Africa/Lagos"),
    ("Africa/Bujumbura", "Africa/Maputo"),
    ("Africa/Conakry", "Africa/Abidjan"),
    ("Africa/Dakar", "Africa/Abidjan"),
    ("Africa/Dar_es_Salaam", "Africa/Nairobi"),
    ("Africa/Djibouti", "Africa/Nairobi"),
    ("Africa/Douala", "Africa/Lagos"),
    ("Africa/Freetown", "Africa/Abidjan"),
    ("Africa/Gaborone", "Africa/Maputo"),
    ("Africa/Harare", "Africa/Maputo"),
    ("Africa/Kampala", "Africa/Nairobi"),
    ("Africa/Kigali", "Africa/Maputo"),
    ("Africa/Kinshasa", "Africa/Lagos"),
    ("Africa/Libreville", "Africa/Lagos"),
    ("Africa/Lome", "Africa/Abidjan"),
    ("Africa/Luanda", "Africa/Lagos"),
    ("Africa/Lubumbashi", "Africa/Maputo"),
    ("Africa/Lusaka", "Africa/Maputo"),
    ("Africa/Malabo", "Africa/Lagos"),
    ("Africa/Maseru", "Africa/Johannesburg"),
    ("Africa/Mbabane", "Africa/Johannesburg"),
    ("Africa/Mogadishu", "Africa/Nairobi"),
    ("Africa/Niamey", "Africa/Lagos"),
    ("Africa/Nouakchott", "Africa/Abidjan"),
    ("Africa/Ouagadougou", "Africa/Abidjan"),
    ("Africa/Porto-Novo", "Africa/Lagos"),
    ("America/Anguilla", "America/Puerto_Rico"),
    ("America/Antigua", "America/Puerto_Rico"),
    ("America/Aruba", "America/Puerto_Rico"),
    ("America/Atikokan", "America/Panama"),
    ("America/Blanc-Sablon", "America/Puerto_Rico"),
    ("America/Buenos_Aires", "America/Argentina/Buenos_Aires"),
    ("America/Catamarca", "America/Argentina/Catamarca"),
    ("America/Cayman", "America/Panama"),
    ("America/Coral_Harbour", "America/Atikokan"),
    ("America/Cordoba", "America/Argentina/Cordoba"),
    ("America/Creston", "America/Phoenix"),
    ("America/Curacao", "America/Puerto_Rico"),
    ("America/Dominica", "America/Puerto_Rico"),
    ("America/Godthab", "America/Nuuk"),
    ("America/Grenada", "America/Puerto_Rico"),
    ("America/Guadeloupe", "America/Puerto_Rico"),
    ("America/Indianapolis", "America/Indiana/Indianapolis"),
    ("America/Jujuy", "America/Argentina/Jujuy"),
    ("America/Kralendijk", "America/Puerto_Rico"),
    ("America/Louisville", "America/Kentucky/Louisville"),
    ("America/Lower_Princes", "America/Puerto_Rico"),
    ("America/Marigot", "America/Puerto_Rico"),
    ("America/Mendoza", "America/Argentina/Mendoza"),
    ("America/Montserrat", "America/Puerto_Rico"),
    ("America/Nassau", "America/Toronto"),
    ("America/Port_of_Spain", "America/Puerto_Rico"),
    ("America/St_Barthelemy", "America/Puerto_Rico"),
    ("America/St_Kitts", "America/Puerto_Rico"),
    ("America/St_Lucia", "America/Puerto_Rico"),
    ("America/St_Thomas", "America/Puerto_Rico"),
    ("America/St_Vincent", "America/Puerto_Rico"),
    ("America/Tortola", "America/Puerto_Rico"),
    ("Antarctica/DumontDUrville", "Pacific/Port_Moresby"),
    ("Antarctica/McMurdo", "Pacific/Auckland"),
    ("Antarctica/Syowa", "Asia/Riyadh"),
    ("Arctic/Longyearbyen", "Europe/Berlin"),
    ("Asia/Aden", "Asia/Riyadh"),
    ("Asia/Bahrain", "Asia/Qatar"),
    ("Asia/Brunei", "Asia/Kuching"),
    ("Asia/Calcutta", "Asia/Kolkata"),
    ("Asia/Katmandu", "Asia/Kathmandu"),
    ("Asia/Kuala_Lumpur", "Asia/Singapore"),
    ("Asia/Kuwait", "Asia/Riyadh"),
    ("Asia/Muscat", "Asia/Dubai"),
    ("Asia/Phnom_Penh", "Asia/Bangkok"),
    ("Asia/Rangoon", "Asia/Yangon"),
    ("Asia/Saigon", "Asia/Ho_Chi_Minh"),
    ("Asia/Vientiane", "Asia/Bangkok"),
    ("Atlantic/Faeroe", "Atlantic/Faroe"),
    ("Atlantic/Reykjavik", "Africa/Abidjan"),
    ("Atlantic/St_Helena", "Africa/Abidjan"),
    ("CST6CDT", "America/Chicago"),
    ("EST5EDT", "America/New_York"),
    ("Europe/Amsterdam", "Europe/Brussels"),
    ("Europe/Bratislava", "Europe/Prague"),
    ("Europe/Busingen", "Europe/Zurich"),
    ("Europe/Copenhagen", "Europe/Berlin"),
    ("Europe/Guernsey", "Europe/London"),
    ("Europe/Isle_of_Man", "Europe/London"),
    ("Europe/Jersey", "Europe/London"),
    ("Europe/Kiev", "Europe/Kyiv"),
    ("Europe/Ljubljana", "Europe/Belgrade"),
    ("Europe/Luxembourg", "Europe/Brussels"),
    ("Europe/Mariehamn", "Europe/Helsinki"),
    ("Europe/Monaco", "Europe/Paris"),
    ("Europe/Oslo", "Europe/Berlin"),
    ("Europe/Podgorica", "Europe/Belgrade"),
    ("Europe/San_Marino", "Europe/Rome"),
    ("Europe/Sarajevo", "Europe/Belgrade"),
    ("Europe/Skopje", "Europe/Belgrade"),
    ("Europe/Stockholm", "Europe/Berlin"),
    ("Europe/Vaduz", "Europe/Zurich"),
    ("Europe/Vatican", "Europe/Rome"),
    ("Europe/Zagreb", "Europe/Belgrade"),
    ("Indian/Antananarivo", "Africa/Nairobi"),
    ("Indian/Christmas", "Asia/Bangkok"),
    ("Indian/Cocos", "Asia/Yangon"),
    ("Indian/Comoro", "Africa/Nairobi"),
    ("Indian/Kerguelen", "Indian/Maldives"),
    ("Indian/Mahe", "Asia/Dubai"),
    ("Indian/Mayotte", "Africa/Nairobi"),
    ("Indian/Reunion", "Asia/Dubai"),
    ("MST7MDT", "America/Denver"),
    ("Pacific/Chuuk", "Pacific/Port_Moresby"),
    ("Pacific/Enderbury", "Pacific/Kanton"),
    ("Pacific/Funafuti", "Pacific/Tarawa"),
    ("Pacific/Majuro", "Pacific/Tarawa"),
    ("Pacific/Midway", "Pacific/Pago_Pago"),
    ("Pacific/Pohnpei", "Pacific/Guadalcanal"),
    ("Pacific/Ponape", "Pacific/Pohnpei"),
    ("Pacific/Saipan", "Pacific/Guam"),
    ("Pacific/Truk", "Pacific/Chuuk"),
    ("Pacific/Wake", "Pacific/Tarawa"),
    ("Pacific/Wallis", "Pacific/Tarawa"),
    ("PST8PDT", "America/Los_Angeles"),
    ("UTC", "Etc/UTC"),
];

fn cmp_ascii_ignore_case(left: &str, right: &str) -> Ordering {
    left.bytes()
        .map(|byte| byte.to_ascii_lowercase())
        .cmp(right.bytes().map(|byte| byte.to_ascii_lowercase()))
}

fn zoneinfo_fallback(name: &str) -> Option<&'static str> {
    ZONEINFO_FALLBACKS
        .binary_search_by(|(key, _)| cmp_ascii_ignore_case(key, name))
        .ok()
        .map(|index| ZONEINFO_FALLBACKS[index].1)
}

fn zoneinfo_fallback_exact(name: &str) -> Option<&'static str> {
    ZONEINFO_FALLBACKS
        .binary_search_by(|(key, _)| cmp_ascii_ignore_case(key, name))
        .ok()
        .and_then(|index| {
            let (key, target) = ZONEINFO_FALLBACKS[index];
            (key == name).then_some(target)
        })
}

/// Parses `UTC`, `GMT`, and `Etc/GMT[±N]` fixed-offset zone identifiers
/// (with POSIX/IANA sign inversion: `Etc/GMT+5` is UTC-05:00, `Etc/GMT-5`
/// is UTC+05:00) into seconds east of UTC.
fn parse_etc_gmt_identifier(text: &str, ignore_case: bool) -> Option<i32> {
    let matches = |expected: &str| {
        if ignore_case {
            text.eq_ignore_ascii_case(expected)
        } else {
            text == expected
        }
    };
    if matches("UTC")
        || matches("Etc/UTC")
        || matches("GMT")
        || matches("Etc/GMT")
        || matches("Etc/GMT+0")
        || matches("Etc/GMT-0")
        || matches("Etc/GMT0")
    {
        return Some(0);
    }
    let prefix = text.get(..7)?;
    let prefix_ok = if ignore_case {
        prefix.eq_ignore_ascii_case("Etc/GMT")
    } else {
        prefix == "Etc/GMT"
    };
    if !prefix_ok {
        return None;
    }
    let rest = text.as_bytes().get(7..)?;
    let (&sign_byte, digits) = rest.split_first()?;
    if digits.is_empty() || digits.len() > 2 || digits[0] == b'0' {
        return None;
    }
    if !digits.iter().all(u8::is_ascii_digit) {
        return None;
    }
    let hours = digits
        .iter()
        .fold(0i32, |value, digit| value * 10 + i32::from(digit - b'0'));
    match sign_byte {
        b'+' if (1..=12).contains(&hours) => Some(-hours * 3600),
        b'-' if (1..=14).contains(&hours) => Some(hours * 3600),
        _ => None,
    }
}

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

fn resolve_time_zone_in_db(db: &TimeZoneDatabase, name: &str) -> Result<TimeZone, JsErrorBox> {
    if name == UNKNOWN_TIME_ZONE {
        return Ok(TimeZone::unknown());
    }
    if let Some(seconds) = parse_offset_identifier(name) {
        let offset = Offset::from_seconds(seconds).map_err(|error| {
            JsErrorBox::range_error(format!("Invalid time zone specified: {name}: {error}"))
        })?;
        return Ok(TimeZone::fixed(offset));
    }
    if let Ok(zone) = db.get(name) {
        return Ok(zone);
    }
    let mut candidate = name;
    for _ in 0..3 {
        let Some(fallback) = zoneinfo_fallback(candidate) else {
            break;
        };
        if let Ok(zone) = db.get(fallback) {
            return Ok(zone);
        }
        candidate = fallback;
    }
    if let Some(seconds) = parse_etc_gmt_identifier(candidate, true) {
        if seconds == 0 {
            return Ok(TimeZone::UTC);
        }
        let offset = Offset::from_seconds(seconds).map_err(|error| {
            JsErrorBox::range_error(format!("Invalid time zone specified: {name}: {error}"))
        })?;
        return Ok(TimeZone::fixed(offset));
    }
    Err(JsErrorBox::range_error(format!(
        "Invalid time zone specified: {name}"
    )))
}

fn resolve_time_zone(name: &str) -> Result<TimeZone, JsErrorBox> {
    resolve_time_zone_in_db(jiff::tz::db(), name)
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
        if let Ok(text) = std::str::from_utf8(value) {
            if let Some(seconds) = parse_offset_identifier(text) {
                return format_offset_identifier(seconds);
            }
            if parse_etc_gmt_identifier(text, false).is_some() {
                return text.to_owned();
            }
        }
        match TimeZone::try_system_with_tz_env(Some(value)) {
            Ok(zone) => zone,
            Err(_) => {
                // Without tzdata-legacy symlinks, preserve the requested IANA
                // zone name when it maps to an installed modern zoneinfo entry.
                return std::str::from_utf8(value)
                    .ok()
                    .filter(|text| {
                        zoneinfo_fallback_exact(text).is_some()
                            && resolve_time_zone_in_db(jiff::tz::db(), text).is_ok()
                    })
                    .map(str::to_owned)
                    .unwrap_or_default();
            }
        }
    } else {
        match TimeZone::try_system() {
            Ok(zone) => zone,
            Err(_) => return String::new(),
        }
    };
    if let Some(name) = time_zone.iana_name() {
        // Jiff's zoneinfo index matches IANA names ASCII-case-insensitively,
        // while Node/ICU on Unix treats `TZ` names case-sensitively.
        if let Some(requested) = env_value
            .map(|value| value.strip_prefix(b":").unwrap_or(value))
            .and_then(|value| std::str::from_utf8(value).ok())
            && name.eq_ignore_ascii_case(requested)
            && name != requested
        {
            return String::new();
        }
        return name.to_owned();
    }
    // POSIX TZ strings and paths resolve to rules without an IANA name; keep
    // the original identifier when it names a zoneinfo entry Node exposes.
    match env_value
        .map(|value| value.strip_prefix(b":").unwrap_or(value))
        .and_then(|value| std::str::from_utf8(value).ok())
    {
        Some(value) if !value.is_empty() && resolve_time_zone(value).is_ok() => value.to_owned(),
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
    use std::cmp::Ordering;
    use std::fs;
    use std::path::Path;

    use jiff::Timestamp;
    use jiff::tz::TimeZoneDatabase;

    use super::{
        ZONEINFO_FALLBACKS, cmp_ascii_ignore_case, format_offset_identifier,
        parse_etc_gmt_identifier, parse_offset_identifier, resolve_time_zone_in_db,
        zoneinfo_fallback, zoneinfo_fallback_exact,
    };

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

    #[test]
    fn parses_etc_gmt_identifiers() {
        assert_eq!(parse_etc_gmt_identifier("UTC", false), Some(0));
        assert_eq!(parse_etc_gmt_identifier("Etc/UTC", false), Some(0));
        assert_eq!(parse_etc_gmt_identifier("GMT", false), Some(0));
        assert_eq!(parse_etc_gmt_identifier("Etc/GMT", false), Some(0));
        assert_eq!(parse_etc_gmt_identifier("Etc/GMT+0", false), Some(0));
        assert_eq!(parse_etc_gmt_identifier("Etc/GMT-0", false), Some(0));
        assert_eq!(parse_etc_gmt_identifier("Etc/GMT0", false), Some(0));
        assert_eq!(
            parse_etc_gmt_identifier("Etc/GMT+5", false),
            Some(-5 * 3600)
        );
        assert_eq!(parse_etc_gmt_identifier("Etc/GMT-5", false), Some(5 * 3600));
        assert_eq!(
            parse_etc_gmt_identifier("Etc/GMT+12", false),
            Some(-12 * 3600)
        );
        assert_eq!(
            parse_etc_gmt_identifier("Etc/GMT-14", false),
            Some(14 * 3600)
        );
        assert_eq!(parse_etc_gmt_identifier("etc/gmt+5", false), None);
        assert_eq!(parse_etc_gmt_identifier("etc/gmt+5", true), Some(-5 * 3600));
        assert_eq!(parse_etc_gmt_identifier("Etc/GMT+01", true), None);
        assert_eq!(parse_etc_gmt_identifier("Etc/GMT+13", true), None);
        assert_eq!(parse_etc_gmt_identifier("Etc/GMT-15", true), None);
        assert_eq!(parse_etc_gmt_identifier("GMT+5", true), None);
        assert_eq!(
            zoneinfo_fallback_exact("Asia/Calcutta"),
            Some("Asia/Kolkata")
        );
        assert_eq!(zoneinfo_fallback_exact("asia/calcutta"), None);
    }

    #[test]
    fn zoneinfo_fallback_table_is_sorted_and_acyclic() {
        for pair in ZONEINFO_FALLBACKS.windows(2) {
            assert_eq!(
                cmp_ascii_ignore_case(pair[0].0, pair[1].0),
                Ordering::Less,
                "ZONEINFO_FALLBACKS out of order at {:?} and {:?}",
                pair[0].0,
                pair[1].0,
            );
        }
        for &(source, _) in ZONEINFO_FALLBACKS {
            let mut current = source;
            let mut hops = 0;
            while let Some(next) = zoneinfo_fallback(current) {
                hops += 1;
                assert!(hops <= 2, "fallback chain too deep for {source}");
                current = next;
            }
        }
    }

    #[test]
    fn resolves_legacy_canonical_zones_without_legacy_zoneinfo_entries() {
        let host_zoneinfo = Path::new("/usr/share/zoneinfo");
        if !host_zoneinfo.join("Asia/Kolkata").is_file() {
            return;
        }
        let temp =
            std::env::temp_dir().join(format!("thinpack-intl-no-legacy-{}", std::process::id()));
        let _ = fs::remove_dir_all(&temp);
        for modern in [
            "Asia/Kolkata",
            "Europe/Kyiv",
            "Asia/Ho_Chi_Minh",
            "America/Argentina/Buenos_Aires",
            "America/New_York",
            "Pacific/Port_Moresby",
        ] {
            let src = host_zoneinfo.join(modern);
            let dst = temp.join(modern);
            fs::create_dir_all(dst.parent().expect("zone parent")).expect("create zone dir");
            fs::copy(&src, &dst).expect("copy modern zoneinfo file");
        }

        let db = TimeZoneDatabase::from_dir(&temp).expect("open minimal zoneinfo dir");
        assert!(db.get("Asia/Calcutta").is_err());
        assert!(db.get("Europe/Kiev").is_err());
        assert!(db.get("Asia/Saigon").is_err());
        assert!(db.get("America/Buenos_Aires").is_err());
        assert!(db.get("EST5EDT").is_err());
        assert!(db.get("Pacific/Truk").is_err());
        assert!(db.get("Pacific/Chuuk").is_err());

        let winter = Timestamp::from_millisecond(1_768_478_400_000).expect("2026-01-15T12:00:00Z");
        let summer = Timestamp::from_millisecond(1_784_116_800_000).expect("2026-07-15T12:00:00Z");

        let kolkata = resolve_time_zone_in_db(&db, "Asia/Calcutta").expect("Asia/Calcutta");
        assert_eq!(kolkata.to_offset_info(winter).offset().seconds(), 19_800);
        assert!(!kolkata.to_offset_info(winter).dst().is_dst());

        let kiev = resolve_time_zone_in_db(&db, "Europe/Kiev").expect("Europe/Kiev");
        assert_eq!(kiev.to_offset_info(winter).offset().seconds(), 7_200);
        assert!(!kiev.to_offset_info(winter).dst().is_dst());
        assert_eq!(kiev.to_offset_info(summer).offset().seconds(), 10_800);
        assert!(kiev.to_offset_info(summer).dst().is_dst());

        let saigon = resolve_time_zone_in_db(&db, "Asia/Saigon").expect("Asia/Saigon");
        assert_eq!(saigon.to_offset_info(winter).offset().seconds(), 25_200);

        let ba =
            resolve_time_zone_in_db(&db, "America/Buenos_Aires").expect("America/Buenos_Aires");
        assert_eq!(ba.to_offset_info(winter).offset().seconds(), -10_800);

        let est = resolve_time_zone_in_db(&db, "EST5EDT").expect("EST5EDT");
        assert_eq!(est.to_offset_info(winter).offset().seconds(), -18_000);
        assert_eq!(est.to_offset_info(summer).offset().seconds(), -14_400);

        // Two-hop fallback: Pacific/Truk -> Pacific/Chuuk -> Pacific/Port_Moresby.
        let truk = resolve_time_zone_in_db(&db, "Pacific/Truk").expect("Pacific/Truk");
        assert_eq!(truk.to_offset_info(winter).offset().seconds(), 36_000);

        // UTC and Etc/GMT* succeed even when no Etc/* files exist on disk.
        let utc = resolve_time_zone_in_db(&db, "UTC").expect("UTC");
        assert_eq!(utc.to_offset_info(winter).offset().seconds(), 0);
        assert!(!utc.to_offset_info(winter).dst().is_dst());

        let gmt_plus5 = resolve_time_zone_in_db(&db, "Etc/GMT+5").expect("Etc/GMT+5");
        assert_eq!(gmt_plus5.to_offset_info(winter).offset().seconds(), -18_000);
        assert!(!gmt_plus5.to_offset_info(winter).dst().is_dst());

        let gmt_minus5 = resolve_time_zone_in_db(&db, "Etc/GMT-5").expect("Etc/GMT-5");
        assert_eq!(gmt_minus5.to_offset_info(winter).offset().seconds(), 18_000);

        let gmt_minus14 = resolve_time_zone_in_db(&db, "Etc/GMT-14").expect("Etc/GMT-14");
        assert_eq!(
            gmt_minus14.to_offset_info(winter).offset().seconds(),
            50_400
        );

        // Case-insensitive fallback works for explicit timeZone lookups.
        let lower = resolve_time_zone_in_db(&db, "asia/calcutta").expect("asia/calcutta");
        assert_eq!(lower.to_offset_info(winter).offset().seconds(), 19_800);

        assert!(resolve_time_zone_in_db(&db, "Etc/GMT+13").is_err());
        assert!(resolve_time_zone_in_db(&db, "Invalid/Zone").is_err());

        let _ = fs::remove_dir_all(&temp);
    }
}
