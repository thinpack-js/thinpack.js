'use strict';

// Node-compatible Intl.DateTimeFormat fallback behavior for time zones,
// requested components, formatToParts and invalid identifiers. Expected values
// follow Node.js v26.13.1 (ICU 78.3 / CLDR 48.0).

const assert = require('node:assert/strict');

const instant = new Date('2026-12-21T12:34:56.000Z');

// Issue #517: Asia/Tokyo numeric date/time with a short time zone name.
const tokyo = new Intl.DateTimeFormat('en-US', {
  year: 'numeric',
  month: '2-digit',
  day: '2-digit',
  hour: '2-digit',
  minute: '2-digit',
  timeZone: 'Asia/Tokyo',
  timeZoneName: 'short',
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
  locale: 'en-US',
  calendar: 'gregory',
  numberingSystem: 'latn',
  timeZone: 'Asia/Tokyo',
  hourCycle: 'h12',
  hour12: true,
  year: 'numeric',
  month: '2-digit',
  day: '2-digit',
  hour: '2-digit',
  minute: '2-digit',
  timeZoneName: 'short',
});

// clever-tools@5.8.0 reads the longOffset timeZoneName part and strips "GMT".
const clever = new Intl.DateTimeFormat('en', {
  year: 'numeric',
  month: '2-digit',
  day: '2-digit',
  hour: '2-digit',
  minute: '2-digit',
  second: '2-digit',
  hour12: false,
  timeZoneName: 'longOffset',
  timeZone: 'Asia/Tokyo',
});
const cleverParts = Object.fromEntries(
  clever.formatToParts(instant).map((part) => [part.type, part.value]),
);
assert.equal(cleverParts.timeZoneName, 'GMT+09:00');
assert.equal(
  `${cleverParts.year}-${cleverParts.month}-${cleverParts.day}T${cleverParts.hour}:` +
    `${cleverParts.minute}:${cleverParts.second}${cleverParts.timeZoneName.replace('GMT', '')}`,
  '2026-12-21T21:34:56+09:00',
);

// DST and half-hour offsets.
const winter = new Date('2026-01-15T12:00:00Z');
const summer = new Date('2026-07-15T12:00:00Z');
const newYork = new Intl.DateTimeFormat('en-US', {
  hour: '2-digit',
  minute: '2-digit',
  hour12: false,
  timeZone: 'America/New_York',
  timeZoneName: 'longOffset',
});
assert.equal(newYork.format(winter), '07:00 GMT-05:00');
assert.equal(newYork.format(summer), '08:00 GMT-04:00');
const kolkata = new Intl.DateTimeFormat('en-US', {
  year: 'numeric',
  month: '2-digit',
  day: '2-digit',
  hour: '2-digit',
  minute: '2-digit',
  hour12: false,
  timeZone: 'Asia/Kolkata',
  timeZoneName: 'short',
});
assert.equal(kolkata.format(instant), '12/21/2026, 18:04 GMT+5:30');
assert.equal(kolkata.resolvedOptions().timeZone, 'Asia/Calcutta');

// timeZoneName styles for UTC and a named zone.
for (const [style, expected] of [
  ['short', 'UTC'],
  ['long', 'Coordinated Universal Time'],
  ['shortOffset', 'GMT+0'],
  ['longOffset', 'GMT+00:00'],
]) {
  const timeZoneName = new Intl.DateTimeFormat('en-US', {
    year: 'numeric',
    timeZone: 'UTC',
    timeZoneName: style,
  }).formatToParts(instant).find((part) => part.type === 'timeZoneName');
  assert.deepEqual(timeZoneName, { type: 'timeZoneName', value: expected });
}

// Only requested components are emitted; no unrequested era, seconds or zone.
const dateOnly = new Intl.DateTimeFormat('en-US', {
  year: 'numeric',
  month: '2-digit',
  day: '2-digit',
  timeZone: 'UTC',
});
assert.equal(dateOnly.format(instant), '12/21/2026');
assert.deepEqual(
  dateOnly.formatToParts(instant).map((part) => part.type),
  ['month', 'literal', 'day', 'literal', 'year'],
);
const timeOnly = new Intl.DateTimeFormat('en-US', {
  hour: 'numeric',
  minute: '2-digit',
  timeZone: 'Asia/Tokyo',
});
assert.equal(timeOnly.format(instant), '9:34 PM');
assert.deepEqual(
  timeOnly.formatToParts(instant).map((part) => part.type),
  ['hour', 'literal', 'minute', 'literal', 'dayPeriod'],
);
const zoneOnly = new Intl.DateTimeFormat('en-US', {
  timeZone: 'Asia/Tokyo',
  timeZoneName: 'short',
});
assert.equal(zoneOnly.format(instant), '12/21/2026, GMT+9');
assert.deepEqual(
  zoneOnly.formatToParts(instant).map((part) => part.type),
  ['month', 'literal', 'day', 'literal', 'year', 'literal', 'timeZoneName'],
);
assert.deepEqual(zoneOnly.resolvedOptions(), {
  locale: 'en-US',
  calendar: 'gregory',
  numberingSystem: 'latn',
  timeZone: 'Asia/Tokyo',
  year: 'numeric',
  month: 'numeric',
  day: 'numeric',
  timeZoneName: 'short',
});

// Hour cycles, weekday/era and fractional seconds.
assert.equal(
  new Intl.DateTimeFormat('en-US', {
    weekday: 'long',
    year: 'numeric',
    month: 'long',
    day: 'numeric',
    timeZone: 'UTC',
  }).format(instant),
  'Monday, December 21, 2026',
);
assert.equal(
  new Intl.DateTimeFormat('en-US', {
    year: 'numeric',
    era: 'short',
    timeZone: 'UTC',
  }).format(instant),
  '2026 AD',
);
assert.equal(
  new Intl.DateTimeFormat('en-US', {
    hour: 'numeric',
    minute: 'numeric',
    second: 'numeric',
    fractionalSecondDigits: 3,
    timeZone: 'Asia/Tokyo',
  }).format(new Date('2026-12-21T12:34:56.789Z')),
  '9:34:56.789 PM',
);
assert.equal(
  new Intl.DateTimeFormat('en-US', {
    hour: '2-digit',
    minute: '2-digit',
    second: '2-digit',
    hour12: false,
    timeZone: 'America/New_York',
  }).format(instant),
  '07:34:56',
);

// The default formatter resolves the host/default zone, and new formatters
// observe a changed process.env.TZ while existing ones keep their zone.
const defaultZone = new Intl.DateTimeFormat('en-US').resolvedOptions().timeZone;
assert.equal(typeof defaultZone, 'string');
assert.ok(defaultZone.length > 0);
const previousTz = process.env.TZ;
try {
  process.env.TZ = 'America/New_York';
  const defaultFormat = new Intl.DateTimeFormat('en-US', {
    hour: 'numeric',
    minute: '2-digit',
    timeZoneName: 'longOffset',
  });
  assert.equal(defaultFormat.resolvedOptions().timeZone, 'America/New_York');
  assert.equal(defaultFormat.format(instant), '7:34 AM GMT-05:00');
  process.env.TZ = 'Asia/Tokyo';
  const tokyoDefault = new Intl.DateTimeFormat('en-US', {
    hour: 'numeric',
    minute: '2-digit',
    timeZoneName: 'short',
  });
  assert.equal(tokyoDefault.resolvedOptions().timeZone, 'Asia/Tokyo');
  assert.equal(tokyoDefault.format(instant), '9:34 PM GMT+9');
} finally {
  if (previousTz === undefined) delete process.env.TZ;
  else process.env.TZ = previousTz;
}

// Invalid timeZone identifiers are rejected at construction.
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
assert.equal(
  new Intl.DateTimeFormat('en-US', { timeZone: 'US/Eastern' }).resolvedOptions().timeZone,
  'America/New_York',
);

// #691: modern IANA names and legacy CLDR canonical aliases both format and
// canonicalize consistently without requiring tzdata-legacy entries on disk.
for (const [modern, legacy, expected] of [
  ['Asia/Kolkata', 'Asia/Calcutta', '12/21/2026, 18:04 GMT+5:30'],
  ['Europe/Kyiv', 'Europe/Kiev', '12/21/2026, 14:34 GMT+2'],
  ['Asia/Ho_Chi_Minh', 'Asia/Saigon', '12/21/2026, 19:34 GMT+7'],
  ['Asia/Yangon', 'Asia/Rangoon', '12/21/2026, 19:04 GMT+6:30'],
  ['America/Nuuk', 'America/Godthab', '12/21/2026, 10:34 GMT-2'],
  ['America/Argentina/Buenos_Aires', 'America/Buenos_Aires', '12/21/2026, 09:34 GMT-3'],
]) {
  for (const input of [modern, legacy]) {
    const formatter = new Intl.DateTimeFormat('en-US', {
      year: 'numeric',
      month: '2-digit',
      day: '2-digit',
      hour: '2-digit',
      minute: '2-digit',
      hour12: false,
      timeZone: input,
      timeZoneName: 'short',
    });
    assert.equal(formatter.format(instant), expected);
    assert.equal(formatter.resolvedOptions().timeZone, legacy);
  }
}

// Every zone returned by Intl.supportedValuesOf('timeZone') constructs and formats.
for (const zone of Intl.supportedValuesOf('timeZone')) {
  const formatter = new Intl.DateTimeFormat('en-US', {
    year: 'numeric',
    month: '2-digit',
    day: '2-digit',
    hour: '2-digit',
    minute: '2-digit',
    hour12: false,
    timeZone: zone,
    timeZoneName: 'short',
  });
  assert.equal(formatter.resolvedOptions().timeZone, zone);
  assert.ok(formatter.format(winter).length > 0);
  assert.ok(formatter.format(summer).length > 0);
}

// Europe/Dublin negative DST matches Node/CLDR (GMT in winter, Irish Standard Time in summer).
{
  const dublinShort = new Intl.DateTimeFormat('en-US', {
    hour: '2-digit',
    minute: '2-digit',
    hour12: false,
    timeZone: 'Europe/Dublin',
    timeZoneName: 'short',
  });
  const dublinLong = new Intl.DateTimeFormat('en-US', {
    hour: '2-digit',
    minute: '2-digit',
    hour12: false,
    timeZone: 'Europe/Dublin',
    timeZoneName: 'long',
  });
  assert.equal(dublinShort.format(winter), '12:00 GMT');
  assert.equal(dublinShort.format(summer), '13:00 GMT+1');
  assert.equal(dublinLong.format(winter), '12:00 Greenwich Mean Time');
  assert.equal(dublinLong.format(summer), '13:00 Irish Standard Time');
}

// UTC, GMT, Etc/GMT*, fixed-offset zones and case variations match Node.js v26.13.1.
for (const [input, expectedCanonical, expectedShort, expectedLong] of [
  ['UTC', 'UTC', '12:00 UTC', '12:00 Coordinated Universal Time'],
  ['GMT', 'UTC', '12:00 UTC', '12:00 Coordinated Universal Time'],
  ['Etc/UTC', 'UTC', '12:00 UTC', '12:00 Coordinated Universal Time'],
  ['Etc/GMT', 'UTC', '12:00 UTC', '12:00 Coordinated Universal Time'],
  ['Etc/GMT+0', 'UTC', '12:00 GMT', '12:00 Greenwich Mean Time'],
  ['Etc/GMT-0', 'UTC', '12:00 GMT', '12:00 Greenwich Mean Time'],
  ['Etc/GMT0', 'UTC', '12:00 GMT', '12:00 Greenwich Mean Time'],
  ['Etc/GMT+5', 'Etc/GMT+5', '07:00 GMT-5', '07:00 GMT-05:00'],
  ['Etc/GMT-5', 'Etc/GMT-5', '17:00 GMT+5', '17:00 GMT+05:00'],
  ['+05:30', '+05:30', '17:30 GMT+5:30', '17:30 GMT+05:30'],
  ['-04:00', '-04:00', '08:00 GMT-4', '08:00 GMT-04:00'],
  ['+00:00', '+00:00', '12:00 GMT', '12:00 Greenwich Mean Time'],
  ['-00:00', '+00:00', '12:00 GMT', '12:00 Greenwich Mean Time'],
  ['asia/kolkata', 'Asia/Calcutta', '17:30 GMT+5:30', '17:30 India Standard Time'],
  ['ASIA/CALCUTTA', 'Asia/Calcutta', '17:30 GMT+5:30', '17:30 India Standard Time'],
  ['etc/gmt+5', 'Etc/GMT+5', '07:00 GMT-5', '07:00 GMT-05:00'],
  ['us/pacific', 'America/Los_Angeles', '04:00 PST', '04:00 Pacific Standard Time'],
]) {
  const fShort = new Intl.DateTimeFormat('en-US', {
    hour: '2-digit',
    minute: '2-digit',
    hour12: false,
    timeZone: input,
    timeZoneName: 'short',
  });
  const fLong = new Intl.DateTimeFormat('en-US', {
    hour: '2-digit',
    minute: '2-digit',
    hour12: false,
    timeZone: input,
    timeZoneName: 'long',
  });
  assert.equal(fShort.resolvedOptions().timeZone, expectedCanonical, `canonical for ${input}`);
  assert.equal(fShort.format(winter), expectedShort, `short for ${input}`);
  assert.equal(fLong.format(winter), expectedLong, `long for ${input}`);
}

// process.env.TZ edge cases match Node.js v26.13.1.
const savedTz = process.env.TZ;
try {
  for (const [tzEnv, expectedCanonical, expectedFormat] of [
    ['Asia/Kolkata', 'Asia/Calcutta', '17:30 GMT+5:30'],
    [':Asia/Kolkata', 'Asia/Calcutta', '17:30 GMT+5:30'],
    ['Asia/Calcutta', 'Asia/Calcutta', '17:30 GMT+5:30'],
    ['US/Eastern', 'America/New_York', '07:00 EST'],
    ['UTC', 'UTC', '12:00 UTC'],
    ['GMT', '+00:00', '12:00 GMT'],
    ['Etc/GMT', 'UTC', '12:00 GMT'],
    ['Etc/GMT+5', 'Etc/GMT+5', '07:00 GMT-5'],
    ['Etc/GMT-5', 'Etc/GMT-5', '17:00 GMT+5'],
    ['EST5EDT', 'EST5EDT', '07:00 GMT-5'],
    ['asia/kolkata', undefined, '12:00 GMT+0'],
  ]) {
    process.env.TZ = tzEnv;
    const f = new Intl.DateTimeFormat('en-US', {
      hour: '2-digit',
      minute: '2-digit',
      hour12: false,
      timeZoneName: 'short',
    });
    assert.equal(f.resolvedOptions().timeZone, expectedCanonical, `TZ=${tzEnv} canonical`);
    assert.equal(f.format(winter), expectedFormat, `TZ=${tzEnv} format`);
  }
} finally {
  if (savedTz === undefined) delete process.env.TZ;
  else process.env.TZ = savedTz;
}
