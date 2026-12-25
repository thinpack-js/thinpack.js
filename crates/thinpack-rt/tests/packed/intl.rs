//! Packed Intl.DateTimeFormat regressions: IANA time zones, requested
//! components, formatToParts and the default host / TZ time zone.

use std::process::Command;

use super::super::{Cli, Outcome};
use super::{TempDir, build_packed_payload, run_command};

pub(super) struct IntlTest {
    pub(super) name: &'static str,
    directory: &'static str,
}

const EXPLICIT_NAME: &str = "packed::intl-datetimeformat-explicit";
const DEFAULT_NAME: &str = "packed::intl-datetimeformat-default-timezone";
const DISPLAY_NAMES_NAME: &str = "packed::intl-displaynames-collator";
const NO_LEGACY_TZDATA_NAME: &str = "packed::intl-datetimeformat-no-legacy-tzdata";

const TESTS: &[IntlTest] = &[
    IntlTest {
        name: EXPLICIT_NAME,
        directory: "intl-datetimeformat-explicit",
    },
    IntlTest {
        name: DEFAULT_NAME,
        directory: "intl-datetimeformat-default-timezone",
    },
    IntlTest {
        name: DISPLAY_NAMES_NAME,
        directory: "intl-displaynames-collator",
    },
    IntlTest {
        name: NO_LEGACY_TZDATA_NAME,
        directory: "intl-datetimeformat-no-legacy-tzdata",
    },
];

const EXPLICIT_SOURCE: &str = r"
const assert = require('node:assert/strict');

const instant = new Date('2026-12-21T12:34:56.000Z');
const tokyo = new Intl.DateTimeFormat('en-US', {
  year: 'numeric', month: '2-digit', day: '2-digit',
  hour: '2-digit', minute: '2-digit',
  timeZone: 'Asia/Tokyo', timeZoneName: 'short',
});
assert.equal(tokyo.format(instant), '12/21/2026, 09:34 PM GMT+9');
assert.deepEqual(tokyo.formatToParts(instant), [
  { type: 'month', value: '12' },
  { type: 'literal', value: '/' },
  { type: 'day', value: '21' },
  { type: 'literal', value: '/' },
  { type: 'year', value: '2026' },
  { type: 'literal', value: ', ' },
  { type: 'hour', value: '09' },
  { type: 'literal', value: ':' },
  { type: 'minute', value: '34' },
  { type: 'literal', value: ' ' },
  { type: 'dayPeriod', value: 'PM' },
  { type: 'literal', value: ' ' },
  { type: 'timeZoneName', value: 'GMT+9' },
]);
assert.deepEqual(tokyo.resolvedOptions(), {
  locale: 'en-US', calendar: 'gregory', numberingSystem: 'latn',
  timeZone: 'Asia/Tokyo', hourCycle: 'h12', hour12: true,
  year: 'numeric', month: '2-digit', day: '2-digit',
  hour: '2-digit', minute: '2-digit', timeZoneName: 'short',
});

// clever-tools@5.8.0 style: hour12 false plus longOffset in formatToParts.
const clever = new Intl.DateTimeFormat('en', {
  year: 'numeric', month: '2-digit', day: '2-digit',
  hour: '2-digit', minute: '2-digit', second: '2-digit',
  hour12: false, timeZoneName: 'longOffset', timeZone: 'Asia/Tokyo',
});
const parts = Object.fromEntries(clever.formatToParts(instant).map((p) => [p.type, p.value]));
assert.equal(parts.timeZoneName, 'GMT+09:00');
assert.equal(
  `${parts.year}-${parts.month}-${parts.day}T${parts.hour}:${parts.minute}:${parts.second}${parts.timeZoneName.replace('GMT', '')}`,
  '2026-12-21T21:34:56+09:00',
);

// DST and half-hour offsets.
const winter = new Date('2026-01-15T12:00:00Z');
const summer = new Date('2026-07-15T12:00:00Z');
const ny = new Intl.DateTimeFormat('en-US', {
  hour: '2-digit', minute: '2-digit', hour12: false,
  timeZone: 'America/New_York', timeZoneName: 'longOffset',
});
assert.equal(ny.format(winter), '07:00 GMT-05:00');
assert.equal(ny.format(summer), '08:00 GMT-04:00');
const kolkata = new Intl.DateTimeFormat('en-US', {
  year: 'numeric', month: '2-digit', day: '2-digit',
  hour: '2-digit', minute: '2-digit', hour12: false, timeZone: 'Asia/Kolkata',
  timeZoneName: 'short',
});
assert.equal(kolkata.format(instant), '12/21/2026, 18:04 GMT+5:30');
assert.equal(kolkata.resolvedOptions().timeZone, 'Asia/Calcutta');
assert.deepEqual(
  new Intl.DateTimeFormat('en-US', { timeZone: 'UTC', year: 'numeric', timeZoneName: 'long' })
    .formatToParts(instant).find((part) => part.type === 'timeZoneName'),
  { type: 'timeZoneName', value: 'Coordinated Universal Time' },
);

// Requested components only: no unrequested era, seconds or timeZoneName.
const dateOnly = new Intl.DateTimeFormat('en-US', {
  year: 'numeric', month: '2-digit', day: '2-digit', timeZone: 'UTC',
});
assert.equal(dateOnly.format(instant), '12/21/2026');
assert.deepEqual(dateOnly.formatToParts(instant).map((p) => p.type),
  ['month', 'literal', 'day', 'literal', 'year']);
const timeOnly = new Intl.DateTimeFormat('en-US', {
  hour: 'numeric', minute: '2-digit', timeZone: 'Asia/Tokyo',
});
assert.equal(timeOnly.format(instant), '9:34 PM');
assert.deepEqual(timeOnly.formatToParts(instant).map((p) => p.type),
  ['hour', 'literal', 'minute', 'literal', 'dayPeriod']);
const withZone = new Intl.DateTimeFormat('en-US', {
  timeZone: 'Asia/Tokyo', timeZoneName: 'short',
});
assert.equal(withZone.format(instant), '12/21/2026, GMT+9');
assert.equal(withZone.resolvedOptions().year, 'numeric');
assert.equal(withZone.resolvedOptions().month, 'numeric');
assert.equal(withZone.resolvedOptions().day, 'numeric');
const fractional = new Intl.DateTimeFormat('en-US', {
  hour: 'numeric', minute: 'numeric', second: 'numeric',
  fractionalSecondDigits: 3, timeZone: 'Asia/Tokyo',
});
assert.equal(fractional.format(new Date('2026-12-21T12:34:56.789Z')), '9:34:56.789 PM');

// Invalid timeZone identifiers throw RangeError at construction.
assert.throws(
  () => new Intl.DateTimeFormat('en-US', { timeZone: 'Invalid/Zone' }),
  { name: 'RangeError', message: 'Invalid time zone specified: Invalid/Zone' },
);
assert.throws(
  () => new Intl.DateTimeFormat('en-US', { timeZone: 'GMT+9' }),
  { name: 'RangeError', message: 'Invalid time zone specified: GMT+9' },
);
assert.throws(
  () => new Intl.DateTimeFormat('en-US', { timeZone: '+24:00' }),
  { name: 'RangeError', message: 'Invalid time zone specified: +24:00' },
);
assert.equal(
  new Intl.DateTimeFormat('en-US', { timeZone: '+0930' }).resolvedOptions().timeZone,
  '+09:30',
);
console.log('explicit ok');
";

const DISPLAY_NAMES_SOURCE: &str = r"
const assert = require('node:assert/strict');

// #623: librarium constructs DisplayNames with a required type and fallback none.
assert.equal(typeof Intl.DisplayNames, 'function');
const languageNames = new Intl.DisplayNames(['en'], { type: 'language', fallback: 'none' });
assert.equal(languageNames.of('en'), 'English');
assert.equal(languageNames.of('fr'), 'French');
assert.equal(languageNames.of('fr-CA'), 'Canadian French');
assert.equal(languageNames.of('xx'), undefined);
assert.deepEqual(languageNames.resolvedOptions(), {
  locale: 'en', style: 'long', type: 'language', fallback: 'none', languageDisplay: 'dialect',
});
assert.equal(
  new Intl.DisplayNames(['en'], { type: 'language', languageDisplay: 'standard' }).of('en-US'),
  'English (United States)',
);
assert.equal(
  new Intl.DisplayNames(['en'], { type: 'language', style: 'short' }).of('en-US'),
  'US English',
);
assert.equal(new Intl.DisplayNames(['en'], { type: 'region' }).of('US'), 'United States');
assert.equal(new Intl.DisplayNames(['en'], { type: 'region', style: 'short' }).of('GB'), 'UK');
assert.equal(new Intl.DisplayNames(['en'], { type: 'region', fallback: 'none' }).of('XX'), undefined);
assert.equal(new Intl.DisplayNames(['en'], { type: 'script' }).of('Latn'), 'Latin');
assert.equal(new Intl.DisplayNames(['en'], { type: 'currency' }).of('usd'), 'US Dollar');
assert.equal(new Intl.DisplayNames(['en'], { type: 'calendar' }).of('gregory'), 'Gregorian Calendar');
assert.equal(
  new Intl.DisplayNames(['en'], { type: 'dateTimeField', style: 'short' }).of('year'),
  'yr.',
);
assert.deepEqual(
  new Intl.DisplayNames(['en'], { type: 'currency' }).resolvedOptions(),
  { locale: 'en', style: 'long', type: 'currency', fallback: 'code' },
);
assert.throws(() => new Intl.DisplayNames(['en'], {}), TypeError);
assert.throws(() => new Intl.DisplayNames(['en'], { type: 'bogus' }), RangeError);
assert.throws(() => Intl.DisplayNames('en', { type: 'language' }), TypeError);
assert.throws(() => new Intl.DisplayNames(['en'], { type: 'language', fallback: 'bogus' }), RangeError);
assert.throws(() => languageNames.of('en_US'), RangeError);

// #624: socket detaches Collator.prototype.compare.
const { compare } = new Intl.Collator(undefined, { numeric: true, sensitivity: 'base' });
assert.equal(compare('a2', 'a10'), -1);
assert.equal(compare('a', 'b'), -1);
const collator = new Intl.Collator('en', { numeric: true });
assert.equal(collator.compare, collator.compare);
assert.equal(collator.compare('2', '10'), -1);
assert.equal(collator.compare.name, '');
assert.equal(collator.compare.length, 2);
assert.throws(() => Intl.Collator.prototype.compare, TypeError);

// Other standard Intl bound-function getters behave the same when detached.
const { format: formatDate } = new Intl.DateTimeFormat('en-US', {
  year: 'numeric', timeZone: 'UTC',
});
assert.equal(formatDate(new Date(0)), '1970');
const { format: formatNumber } = new Intl.NumberFormat('en');
assert.equal(formatNumber(42), '42');

// #698: Intl.supportedValuesOf matches Node.js v26.13.1 in packed executables.
assert.equal(typeof Intl.supportedValuesOf, 'function');
assert.equal(Intl.supportedValuesOf('calendar').length, 18);
assert.equal(Intl.supportedValuesOf('collation').length, 12);
assert.equal(Intl.supportedValuesOf('currency').length, 162);
assert.equal(Intl.supportedValuesOf('numberingSystem').length, 78);
assert.equal(Intl.supportedValuesOf('timeZone').length, 418);
assert.equal(Intl.supportedValuesOf('unit').length, 45);
assert.ok(Intl.supportedValuesOf('calendar').includes('gregory'));
assert.ok(Intl.supportedValuesOf('collation').includes('emoji'));
assert.ok(Intl.supportedValuesOf('currency').includes('USD'));
assert.ok(!Intl.supportedValuesOf('currency').includes('DEM'));
assert.ok(Intl.supportedValuesOf('numberingSystem').includes('latn'));
assert.ok(Intl.supportedValuesOf('timeZone').includes('Asia/Calcutta'));
assert.throws(() => Intl.supportedValuesOf('invalid'), {
  name: 'RangeError',
  message: 'Invalid key : invalid',
});
console.log('displaynames collator ok');
";

const NO_LEGACY_TZDATA_SOURCE: &str = r"
const assert = require('node:assert/strict');
const instant = new Date('2026-12-21T12:34:56.000Z');

// #691: modern and legacy IANA names resolve when host zoneinfo lacks tzdata-legacy links.
for (const [input, expectedCanonical, expectedFormat] of [
  ['Asia/Kolkata', 'Asia/Calcutta', '12/21/2026, 18:04 GMT+5:30'],
  ['Asia/Calcutta', 'Asia/Calcutta', '12/21/2026, 18:04 GMT+5:30'],
  ['Europe/Kyiv', 'Europe/Kiev', '12/21/2026, 14:34 GMT+2'],
  ['Europe/Kiev', 'Europe/Kiev', '12/21/2026, 14:34 GMT+2'],
  ['Asia/Ho_Chi_Minh', 'Asia/Saigon', '12/21/2026, 19:34 GMT+7'],
  ['Asia/Saigon', 'Asia/Saigon', '12/21/2026, 19:34 GMT+7'],
  ['America/Argentina/Buenos_Aires', 'America/Buenos_Aires', '12/21/2026, 09:34 GMT-3'],
  ['America/Buenos_Aires', 'America/Buenos_Aires', '12/21/2026, 09:34 GMT-3'],
  ['EST5EDT', 'EST5EDT', '12/21/2026, 07:34 GMT-5'],
  ['Pacific/Chuuk', 'Pacific/Truk', '12/21/2026, 22:34 GMT+10'],
  ['Pacific/Truk', 'Pacific/Truk', '12/21/2026, 22:34 GMT+10'],
  ['Europe/Amsterdam', 'Europe/Amsterdam', '12/21/2026, 13:34 GMT+1'],
  ['Europe/Dublin', 'Europe/Dublin', '12/21/2026, 12:34 GMT'],
  ['US/Eastern', 'America/New_York', '12/21/2026, 07:34 EST'],
  ['US/Pacific', 'America/Los_Angeles', '12/21/2026, 04:34 PST'],
  ['UTC', 'UTC', '12/21/2026, 12:34 UTC'],
  ['GMT', 'UTC', '12/21/2026, 12:34 UTC'],
  ['Etc/UTC', 'UTC', '12/21/2026, 12:34 UTC'],
  ['Etc/GMT', 'UTC', '12/21/2026, 12:34 UTC'],
  ['Etc/GMT+0', 'UTC', '12/21/2026, 12:34 GMT'],
  ['Etc/GMT+5', 'Etc/GMT+5', '12/21/2026, 07:34 GMT-5'],
  ['Etc/GMT-5', 'Etc/GMT-5', '12/21/2026, 17:34 GMT+5'],
  ['+05:30', '+05:30', '12/21/2026, 18:04 GMT+5:30'],
  ['-04:00', '-04:00', '12/21/2026, 08:34 GMT-4'],
  ['+00:00', '+00:00', '12/21/2026, 12:34 GMT'],
  ['asia/kolkata', 'Asia/Calcutta', '12/21/2026, 18:04 GMT+5:30'],
  ['etc/gmt+5', 'Etc/GMT+5', '12/21/2026, 07:34 GMT-5'],
]) {
  const formatter = new Intl.DateTimeFormat('en-US', {
    year: 'numeric', month: '2-digit', day: '2-digit',
    hour: '2-digit', minute: '2-digit', hour12: false,
    timeZone: input, timeZoneName: 'short',
  });
  assert.equal(formatter.format(instant), expectedFormat, `format mismatch for ${input}`);
  assert.equal(formatter.resolvedOptions().timeZone, expectedCanonical, `canonical mismatch for ${input}`);
}

// Default TZ via process.env.TZ also resolves without legacy entries.
for (const [tzEnv, expectedCanonical, expectedFormat] of [
  ['Asia/Kolkata', 'Asia/Calcutta', '12/21/2026, 18:04 GMT+5:30'],
  [':Asia/Kolkata', 'Asia/Calcutta', '12/21/2026, 18:04 GMT+5:30'],
  ['Asia/Calcutta', 'Asia/Calcutta', '12/21/2026, 18:04 GMT+5:30'],
  ['Europe/Amsterdam', 'Europe/Amsterdam', '12/21/2026, 13:34 GMT+1'],
  ['EST5EDT', 'EST5EDT', '12/21/2026, 07:34 GMT-5'],
  ['US/Eastern', 'America/New_York', '12/21/2026, 07:34 EST'],
  ['US/Pacific', 'America/Los_Angeles', '12/21/2026, 04:34 PST'],
  ['UTC', 'UTC', '12/21/2026, 12:34 UTC'],
  ['GMT', '+00:00', '12/21/2026, 12:34 GMT'],
  ['Etc/GMT', 'UTC', '12/21/2026, 12:34 GMT'],
  ['Etc/GMT+5', 'Etc/GMT+5', '12/21/2026, 07:34 GMT-5'],
  ['Etc/GMT-5', 'Etc/GMT-5', '12/21/2026, 17:34 GMT+5'],
]) {
  process.env.TZ = tzEnv;
  const formatter = new Intl.DateTimeFormat('en-US', {
    year: 'numeric', month: '2-digit', day: '2-digit',
    hour: '2-digit', minute: '2-digit', hour12: false,
    timeZoneName: 'short',
  });
  assert.equal(formatter.resolvedOptions().timeZone, expectedCanonical, `TZ=${tzEnv} canonical`);
  assert.equal(formatter.format(instant), expectedFormat, `TZ=${tzEnv} format`);
}

// Confirm TZDIR isolation: Asia/Tokyo was intentionally omitted from the test zoneinfo dir.
assert.throws(
  () => new Intl.DateTimeFormat('en-US', { timeZone: 'Asia/Tokyo' }).format(instant),
  { name: 'RangeError', message: 'Invalid time zone specified: Asia/Tokyo' },
);
assert.throws(
  () => new Intl.DateTimeFormat('en-US', { timeZone: 'Invalid/Zone' }),
  { name: 'RangeError', message: 'Invalid time zone specified: Invalid/Zone' },
);
console.log('no legacy tzdata ok');
";

const DEFAULT_SOURCE: &str = r"
const assert = require('node:assert/strict');
const instant = new Date('2026-12-21T12:34:56.000Z');
const defaultZone = new Intl.DateTimeFormat('en-US').resolvedOptions().timeZone;
assert.equal(typeof defaultZone, 'string');
assert.ok(defaultZone.length > 0);
const clever = new Intl.DateTimeFormat('en', {
  year: 'numeric', month: '2-digit', day: '2-digit',
  hour: '2-digit', minute: '2-digit', second: '2-digit',
  hour12: false, timeZoneName: 'longOffset',
});
const parts = Object.fromEntries(clever.formatToParts(instant).map((p) => [p.type, p.value]));
const iso = `${parts.year}-${parts.month}-${parts.day}T${parts.hour}:${parts.minute}:${parts.second}${parts.timeZoneName.replace('GMT', '')}`;
const formatted = new Intl.DateTimeFormat('en-US', {
  year: 'numeric', month: '2-digit', day: '2-digit',
  hour: '2-digit', minute: '2-digit', timeZoneName: 'short',
}).format(instant);
console.log(`TZ=${defaultZone}|ISO=${iso}|FMT=${formatted}`);
";

pub(super) fn selected(cli: &Cli) -> Vec<&'static IntlTest> {
    TESTS.iter().filter(|test| cli.matches(test.name)).collect()
}

pub(super) fn print_list(cli: &Cli) {
    for test in selected(cli) {
        println!("{}", test.name);
    }
}

pub(super) fn run_test(test: &IntlTest) -> Outcome {
    let result = match test.name {
        EXPLICIT_NAME => run_explicit(test.directory),
        DEFAULT_NAME => run_default(test.directory),
        DISPLAY_NAMES_NAME => run_source(
            test.directory,
            DISPLAY_NAMES_SOURCE,
            "displaynames collator ok",
        ),
        NO_LEGACY_TZDATA_NAME => run_no_legacy_tzdata(test.directory),
        _ => Err(format!("unknown intl test: {}", test.name)),
    };
    match result {
        Ok(()) => Outcome::Passed,
        Err(report) => Outcome::Failed(report),
    }
}

fn build(directory: &str, source: &str) -> Result<(TempDir, std::path::PathBuf), String> {
    let temp = TempDir::new(directory)
        .map_err(|error| format!("cannot create test directory: {error}"))?;
    let files = [("/__thinpack__/main.js", source)];
    let binary = build_packed_payload(
        "/__thinpack__/main.js",
        &files,
        &["assert", "intl"],
        temp.path(),
    )
    .map_err(|error| format!("cannot build packed test executable: {error}"))?;
    Ok((temp, binary))
}

fn run_explicit(directory: &str) -> Result<(), String> {
    run_source(directory, EXPLICIT_SOURCE, "explicit ok")
}

fn run_source(directory: &str, source: &str, expected: &str) -> Result<(), String> {
    let (_temp, binary) = build(directory, source)?;
    let mut command = Command::new(&binary);
    command.current_dir(
        binary
            .parent()
            .ok_or("packed executable has no parent directory")?,
    );
    match run_command(command, None, Some(expected), None) {
        Outcome::Passed => Ok(()),
        Outcome::Failed(report) => Err(report),
    }
}

fn run_default(directory: &str) -> Result<(), String> {
    let (temp, binary) = build(directory, DEFAULT_SOURCE)?;
    let runs: [(&str, Option<&str>, &str); 3] = [
        (
            "TZ=America/New_York",
            Some("America/New_York"),
            "TZ=America/New_York|ISO=2026-12-21T07:34:56-05:00|FMT=12/21/2026, 07:34 AM EST",
        ),
        (
            "TZ=Asia/Tokyo",
            Some("Asia/Tokyo"),
            "TZ=Asia/Tokyo|ISO=2026-12-21T21:34:56+09:00|FMT=12/21/2026, 09:34 PM GMT+9",
        ),
        ("unset TZ", None, "ISO=2026-12-21T"),
    ];
    for (name, tz, expected) in runs {
        let run_directory = temp.path().join(name.replace(['=', '/', ' '], "-"));
        std::fs::create_dir_all(&run_directory)
            .map_err(|error| format!("cannot create {}: {error}", run_directory.display()))?;
        let mut command = Command::new(&binary);
        command.current_dir(&run_directory);
        match tz {
            Some(value) => {
                command.env("TZ", value);
            }
            None => {
                command.env_remove("TZ");
            }
        }
        match run_command(command, None, Some(expected), None) {
            Outcome::Passed => {}
            Outcome::Failed(report) => {
                return Err(format!(
                    "{name} run failed (wanted {expected:?}):\n{report}"
                ));
            }
        }
    }
    Ok(())
}

fn run_no_legacy_tzdata(directory: &str) -> Result<(), String> {
    let host_zoneinfo = std::path::Path::new("/usr/share/zoneinfo");
    let modern_zones = [
        "Asia/Kolkata",
        "Europe/Kyiv",
        "Europe/Brussels",
        "Europe/Dublin",
        "Asia/Ho_Chi_Minh",
        "America/Argentina/Buenos_Aires",
        "America/New_York",
        "America/Los_Angeles",
        "Pacific/Port_Moresby",
    ];
    if !modern_zones
        .iter()
        .all(|zone| host_zoneinfo.join(zone).is_file())
    {
        return Ok(());
    }
    let (temp, binary) = build(directory, NO_LEGACY_TZDATA_SOURCE)?;
    let tzdir = temp.path().join("zoneinfo");
    for modern in modern_zones {
        let src = host_zoneinfo.join(modern);
        let dst = tzdir.join(modern);
        let parent = dst.parent().ok_or("zoneinfo entry has no parent")?;
        std::fs::create_dir_all(parent)
            .map_err(|error| format!("cannot create {}: {error}", parent.display()))?;
        std::fs::copy(&src, &dst).map_err(|error| {
            format!(
                "cannot copy {} to {}: {error}",
                src.display(),
                dst.display()
            )
        })?;
    }
    let mut command = Command::new(&binary);
    command.current_dir(
        binary
            .parent()
            .ok_or("packed executable has no parent directory")?,
    );
    command.env("TZDIR", &tzdir);
    command.env_remove("TZ");
    match run_command(command, None, Some("no legacy tzdata ok"), None) {
        Outcome::Passed => Ok(()),
        Outcome::Failed(report) => Err(report),
    }
}
