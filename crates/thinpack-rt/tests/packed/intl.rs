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

const TESTS: &[IntlTest] = &[
    IntlTest {
        name: EXPLICIT_NAME,
        directory: "intl-datetimeformat-explicit",
    },
    IntlTest {
        name: DEFAULT_NAME,
        directory: "intl-datetimeformat-default-timezone",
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
    let files = [("/app/main.js", source)];
    let binary = build_packed_payload("/app/main.js", &files, &["assert"], temp.path())
        .map_err(|error| format!("cannot build packed test executable: {error}"))?;
    Ok((temp, binary))
}

fn run_explicit(directory: &str) -> Result<(), String> {
    let (_temp, binary) = build(directory, EXPLICIT_SOURCE)?;
    let mut command = Command::new(&binary);
    command.current_dir(
        binary
            .parent()
            .ok_or("packed executable has no parent directory")?,
    );
    match run_command(command, None, Some("explicit ok"), None) {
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
