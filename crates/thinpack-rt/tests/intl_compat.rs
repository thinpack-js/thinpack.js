//! ECMA-402 compatibility tests for `Intl.NumberFormat`, `Intl.PluralRules`,
//! `Intl.RelativeTimeFormat`, `Intl.Segmenter`, and `Intl.ListFormat`.
//!
//! Expected outputs are verified against Node.js v26.13.1 (ICU 78.3 / CLDR 48.0).

#![allow(
    unused_crate_dependencies,
    reason = "integration test drives the thinpack-rt binary directly"
)]

use std::process::Command;

fn run_js(script: &str) {
    let output = Command::new(env!("CARGO_BIN_EXE_thinpack-rt"))
        .arg("-e")
        .arg(script)
        .env("NO_COLOR", "1")
        .env_remove("NODE_OPTIONS")
        .env_remove("NODE_PATH")
        .output()
        .expect("spawn thinpack-rt");

    assert!(
        output.status.success(),
        "thinpack-rt exited with {}\n----- stdout -----\n{}\n----- stderr -----\n{}",
        output.status,
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr),
    );
}

const NUMBER_FORMAT_CORE_SCRIPT: &str = r"
'use strict';
const assert = require('node:assert/strict');

// Core #709 regressions: no longer silently returns String(value).
assert.equal(
  new Intl.NumberFormat('en-US', { style: 'currency', currency: 'USD' }).format(12345.67),
  '$12,345.67',
);
assert.equal(new Intl.NumberFormat('en-US', { style: 'percent' }).format(0.256), '26%');
assert.equal(new Intl.NumberFormat('en-US', { notation: 'compact' }).format(1500000), '1.5M');

// Locale decimal, grouping, percent, and currency formatting across major locales.
const localeCases = [
  ['en-US', '1,234,567.89', '26%', '$1,234.56', '-$1,234.56', '($1,234.56)', 'USD\u00a01,234.56', '1,234.56 US dollars', '€1,234.56', '¥1,235'],
  ['en-GB', '1,234,567.89', '26%', 'US$1,234.56', '-US$1,234.56', '(US$1,234.56)', 'USD\u00a01,234.56', '1,234.56 US dollars', '€1,234.56', 'JP¥1,235'],
  ['de-DE', '1.234.567,89', '26\u00a0%', '1.234,56\u00a0$', '-1.234,56\u00a0$', '-1.234,56\u00a0$', '1.234,56\u00a0USD', '1.234,56 US-Dollar', '1.234,56\u00a0€', '1.235\u00a0¥'],
  ['fr-FR', '1\u202f234\u202f567,89', '26\u00a0%', '1\u202f234,56\u00a0$US', '-1\u202f234,56\u00a0$US', '(1\u202f234,56\u00a0$US)', '1\u202f234,56\u00a0USD', '1\u202f234,56 dollars des États-Unis', '1\u202f234,56\u00a0€', '1\u202f235\u00a0JPY'],
  ['ja-JP', '1,234,567.89', '26%', '$1,234.56', '-$1,234.56', '($1,234.56)', 'USD\u00a01,234.56', '1,234.56米ドル', '€1,234.56', '￥1,235'],
  ['zh-CN', '1,234,567.89', '26%', 'US$1,234.56', '-US$1,234.56', '(US$1,234.56)', 'USD\u00a01,234.56', '1,234.56美元', '€1,234.56', 'JP¥1,235'],
  ['es-ES', '1.234.567,89', '26\u00a0%', '1234,56\u00a0US$', '-1234,56\u00a0US$', '-1234,56\u00a0US$', '1234,56\u00a0USD', '1234,56 dólares estadounidenses', '1234,56\u00a0€', '1235\u00a0JPY'],
  ['pt-BR', '1.234.567,89', '26%', 'US$\u00a01.234,56', '-US$\u00a01.234,56', '-US$\u00a01.234,56', 'USD\u00a01.234,56', '1.234,56 Dólares americanos', '€\u00a01.234,56', 'JP¥\u00a01.235'],
  ['it-IT', '1.234.567,89', '26%', '1234,56\u00a0USD', '-1234,56\u00a0USD', '-1234,56\u00a0USD', '1234,56\u00a0USD', '1234,56 dollari statunitensi', '1234,56\u00a0€', '1235\u00a0JPY'],
  ['ru-RU', '1\u00a0234\u00a0567,89', '26\u00a0%', '1\u00a0234,56\u00a0$', '-1\u00a0234,56\u00a0$', '-1\u00a0234,56\u00a0$', '1\u00a0234,56\u00a0USD', '1\u00a0234,56 доллара США', '1\u00a0234,56\u00a0€', '1\u00a0235\u00a0¥'],
  ['ko-KR', '1,234,567.89', '26%', 'US$1,234.56', '-US$1,234.56', '(US$1,234.56)', 'USD\u00a01,234.56', '1,234.56 미국 달러', '€1,234.56', 'JP¥1,235'],
];
for (const [loc, dec, pct, usd, usdNeg, usdAcc, usdCode, usdName, eur, jpy] of localeCases) {
  assert.equal(new Intl.NumberFormat(loc).format(1234567.89), dec, `${loc} decimal`);
  assert.equal(new Intl.NumberFormat(loc, { style: 'percent' }).format(0.256), pct, `${loc} percent`);
  assert.equal(new Intl.NumberFormat(loc, { style: 'currency', currency: 'USD' }).format(1234.56), usd, `${loc} USD`);
  assert.equal(new Intl.NumberFormat(loc, { style: 'currency', currency: 'USD' }).format(-1234.56), usdNeg, `${loc} -USD`);
  assert.equal(new Intl.NumberFormat(loc, { style: 'currency', currency: 'USD', currencySign: 'accounting' }).format(-1234.56), usdAcc, `${loc} accounting`);
  assert.equal(new Intl.NumberFormat(loc, { style: 'currency', currency: 'USD', currencyDisplay: 'code' }).format(1234.56), usdCode, `${loc} code`);
  assert.equal(new Intl.NumberFormat(loc, { style: 'currency', currency: 'USD', currencyDisplay: 'name' }).format(1234.56), usdName, `${loc} name`);
  assert.equal(new Intl.NumberFormat(loc, { style: 'currency', currency: 'EUR' }).format(1234.56), eur, `${loc} EUR`);
  assert.equal(new Intl.NumberFormat(loc, { style: 'currency', currency: 'JPY' }).format(1234.56), jpy, `${loc} JPY`);
}

// Currency minor-unit digits (0, 2, 3) and narrowSymbol.
for (const code of ['JPY', 'KRW', 'VND', 'CLP']) {
  const ro = new Intl.NumberFormat('en-US', { style: 'currency', currency: code }).resolvedOptions();
  assert.equal(ro.minimumFractionDigits, 0, code);
  assert.equal(ro.maximumFractionDigits, 0, code);
}
for (const code of ['KWD', 'BHD', 'OMR', 'JOD', 'TND']) {
  const ro = new Intl.NumberFormat('en-US', { style: 'currency', currency: code }).resolvedOptions();
  assert.equal(ro.minimumFractionDigits, 3, code);
  assert.equal(ro.maximumFractionDigits, 3, code);
  assert.equal(
    new Intl.NumberFormat('en-US', { style: 'currency', currency: code }).format(12.3),
    `${code}\u00a012.300`,
  );
}
assert.equal(
  new Intl.NumberFormat('en-US', { style: 'currency', currency: 'CNY', currencyDisplay: 'narrowSymbol' }).format(100),
  '¥100.00',
);
assert.equal(
  new Intl.NumberFormat('zh-CN', { style: 'currency', currency: 'CNY' }).format(1234.56),
  '¥1,234.56',
);
assert.equal(
  new Intl.NumberFormat('en-US', { style: 'currency', currency: 'CAD', currencyDisplay: 'narrowSymbol' }).format(50),
  '$50.00',
);

// Unit formatting across long / short / narrow, locales, and compound units.
assert.equal(new Intl.NumberFormat('en-US', { style: 'unit', unit: 'byte', unitDisplay: 'long' }).format(1), '1 byte');
assert.equal(new Intl.NumberFormat('en-US', { style: 'unit', unit: 'byte', unitDisplay: 'long' }).format(2), '2 bytes');
assert.equal(new Intl.NumberFormat('en-US', { style: 'unit', unit: 'kilobyte', unitDisplay: 'short' }).format(5), '5 kB');
assert.equal(new Intl.NumberFormat('en-US', { style: 'unit', unit: 'megabyte', unitDisplay: 'narrow' }).format(5), '5MB');
assert.equal(new Intl.NumberFormat('en-US', { style: 'unit', unit: 'gigabyte', unitDisplay: 'short' }).format(16), '16 GB');
assert.equal(new Intl.NumberFormat('en-US', { style: 'unit', unit: 'millisecond', unitDisplay: 'short' }).format(42), '42 ms');
assert.equal(new Intl.NumberFormat('en-US', { style: 'unit', unit: 'celsius', unitDisplay: 'short' }).format(22), '22°C');
assert.equal(new Intl.NumberFormat('en-US', { style: 'unit', unit: 'fahrenheit', unitDisplay: 'long' }).format(72), '72 degrees Fahrenheit');
assert.equal(new Intl.NumberFormat('en-US', { style: 'unit', unit: 'kilometer-per-hour', unitDisplay: 'short' }).format(60), '60 km/h');
assert.equal(new Intl.NumberFormat('en-US', { style: 'unit', unit: 'kilometer-per-hour', unitDisplay: 'long' }).format(1), '1 kilometer per hour');
assert.equal(new Intl.NumberFormat('en-US', { style: 'unit', unit: 'kilometer-per-hour', unitDisplay: 'narrow' }).format(60), '60km/h');
assert.equal(new Intl.NumberFormat('de-DE', { style: 'unit', unit: 'second', unitDisplay: 'long' }).format(2), '2 Sekunden');
assert.equal(new Intl.NumberFormat('fr-FR', { style: 'unit', unit: 'byte', unitDisplay: 'long' }).format(2), '2\u00a0octets');
assert.equal(new Intl.NumberFormat('ja-JP', { style: 'unit', unit: 'celsius', unitDisplay: 'long' }).format(-10), '摂氏 -10 度');
assert.equal(new Intl.NumberFormat('zh-CN', { style: 'unit', unit: 'kilometer', unitDisplay: 'long' }).format(5), '5公里');
assert.equal(new Intl.NumberFormat('zh-CN', { style: 'unit', unit: 'second', unitDisplay: 'short' }).format(3), '3秒');
";

const NUMBER_FORMAT_ADVANCED_SCRIPT: &str = r"
'use strict';
const assert = require('node:assert/strict');

// Compact notation across en-US, de-DE, ja-JP, zh-CN, fr-FR (including carry-over & compact currency).
assert.deepEqual(
  [999.9, 1000, 1500, 999999, 1500000, 1e9, 1.5e12].map(
    (v) => new Intl.NumberFormat('en-US', { notation: 'compact' }).format(v),
  ),
  ['1K', '1K', '1.5K', '1M', '1.5M', '1B', '1.5T'],
);
assert.deepEqual(
  [1000, 1e6, 1e9, 1e12].map(
    (v) => new Intl.NumberFormat('en-US', { notation: 'compact', compactDisplay: 'long' }).format(v),
  ),
  ['1 thousand', '1 million', '1 billion', '1 trillion'],
);
assert.deepEqual(
  [1000, 10000, 1500000, 1e9].map(
    (v) => new Intl.NumberFormat('de-DE', { notation: 'compact' }).format(v),
  ),
  ['1000', '10.000', '1,5\u00a0Mio.', '1\u00a0Mrd.'],
);
assert.deepEqual(
  [1000, 10000, 1500000, 1e8, 1e12].map(
    (v) => new Intl.NumberFormat('zh-CN', { notation: 'compact' }).format(v),
  ),
  ['1000', '1万', '150万', '1亿', '1万亿'],
);
assert.deepEqual(
  [1000, 10000, 1500000, 1e8, 1e12].map(
    (v) => new Intl.NumberFormat('ja-JP', { notation: 'compact' }).format(v),
  ),
  ['1000', '1万', '150万', '1億', '1兆'],
);
assert.equal(new Intl.NumberFormat('en-US', { style: 'currency', currency: 'USD', notation: 'compact' }).format(1500000), '$1.5M');
assert.equal(new Intl.NumberFormat('de-DE', { style: 'currency', currency: 'USD', notation: 'compact' }).format(1500000), '1,5\u00a0Mio.\u00a0$');
assert.equal(new Intl.NumberFormat('zh-CN', { style: 'currency', currency: 'USD', notation: 'compact' }).format(1500000), 'US$150万');
assert.equal(new Intl.NumberFormat('fr-FR', { notation: 'compact', compactDisplay: 'long' }).format(1000), 'mille');
assert.equal(new Intl.NumberFormat('fr-FR', { notation: 'compact', compactDisplay: 'long' }).format(1500), '1,5 millier');

// Scientific & engineering notation + parts.
assert.deepEqual(
  [0, -0, 12.34, 12345, 0.00123, -987654, 9.9999].map(
    (v) => new Intl.NumberFormat('en-US', { notation: 'scientific' }).format(v),
  ),
  ['0E0', '-0E0', '1.234E1', '1.235E4', '1.23E-3', '-9.877E5', '1E1'],
);
assert.deepEqual(
  [0, 12.34, 12345, 0.00123, -987654].map(
    (v) => new Intl.NumberFormat('en-US', { notation: 'engineering' }).format(v),
  ),
  ['0E0', '12.34E0', '12.345E3', '1.23E-3', '-987.654E3'],
);
assert.deepEqual(
  new Intl.NumberFormat('en-US', { notation: 'scientific' }).formatToParts(0.00123),
  [
    { type: 'integer', value: '1' },
    { type: 'decimal', value: '.' },
    { type: 'fraction', value: '23' },
    { type: 'exponentSeparator', value: 'E' },
    { type: 'exponentMinusSign', value: '-' },
    { type: 'exponentInteger', value: '3' },
  ],
);

// All 9 rounding modes.
const roundVals = [-2.5, -1.5, -1.4, -0.5, -0.1, 0.1, 0.5, 1.4, 1.5, 2.5];
const roundExpected = {
  ceil:       ['-2', '-1', '-1', '-0', '-0', '1', '1', '2', '2', '3'],
  floor:      ['-3', '-2', '-2', '-1', '-1', '0', '0', '1', '1', '2'],
  expand:     ['-3', '-2', '-2', '-1', '-1', '1', '1', '2', '2', '3'],
  trunc:      ['-2', '-1', '-1', '-0', '-0', '0', '0', '1', '1', '2'],
  halfCeil:   ['-2', '-1', '-1', '-0', '-0', '0', '1', '1', '2', '3'],
  halfFloor:  ['-3', '-2', '-1', '-1', '-0', '0', '0', '1', '1', '2'],
  halfExpand: ['-3', '-2', '-1', '-1', '-0', '0', '1', '1', '2', '3'],
  halfTrunc:  ['-2', '-1', '-1', '-0', '-0', '0', '0', '1', '1', '2'],
  halfEven:   ['-2', '-2', '-1', '-0', '-0', '0', '0', '1', '2', '2'],
};
for (const [mode, expected] of Object.entries(roundExpected)) {
  const f = new Intl.NumberFormat('en-US', { maximumFractionDigits: 0, roundingMode: mode });
  assert.deepEqual(roundVals.map((v) => f.format(v)), expected, `roundingMode ${mode}`);
}

// Exact decimal rounding, roundingIncrement, roundingPriority, trailingZeroDisplay, useGrouping, digits.
assert.equal(new Intl.NumberFormat('en-US', { minimumFractionDigits: 2, maximumFractionDigits: 2 }).format(1.005), '1.01');
assert.equal(new Intl.NumberFormat('en-US', { minimumFractionDigits: 2, maximumFractionDigits: 2, roundingMode: 'halfEven' }).format(1.005), '1.00');
assert.equal(new Intl.NumberFormat('en-US', { minimumFractionDigits: 2, maximumFractionDigits: 2, roundingIncrement: 5 }).format(1.23), '1.25');
// Odd roundingIncrement halfway & sub-unit remainders.
assert.equal(new Intl.NumberFormat('en-US', { minimumFractionDigits: 2, maximumFractionDigits: 2, roundingIncrement: 5 }).format(1.025), '1.05');
assert.equal(new Intl.NumberFormat('en-US', { minimumFractionDigits: 2, maximumFractionDigits: 2, roundingIncrement: 5 }).format(1.026), '1.05');
assert.equal(new Intl.NumberFormat('en-US', { minimumFractionDigits: 2, maximumFractionDigits: 2, roundingIncrement: 5 }).format(1.024), '1.00');
assert.equal(new Intl.NumberFormat('en-US', { minimumFractionDigits: 2, maximumFractionDigits: 2, roundingIncrement: 5 }).format(-1.025), '-1.05');
assert.equal(new Intl.NumberFormat('en-US', { minimumFractionDigits: 2, maximumFractionDigits: 2, roundingIncrement: 5, roundingMode: 'halfEven' }).format(1.025), '1.00');
assert.equal(new Intl.NumberFormat('en-US', { minimumFractionDigits: 2, maximumFractionDigits: 2, roundingIncrement: 5, roundingMode: 'halfEven' }).format(1.075), '1.10');
assert.equal(new Intl.NumberFormat('en-US', { minimumFractionDigits: 2, maximumFractionDigits: 2, roundingIncrement: 25 }).format(1.125), '1.25');
// roundingPriority with only fraction OR only significant digits.
assert.equal(new Intl.NumberFormat('en-US', { minimumFractionDigits: 2, roundingPriority: 'morePrecision' }).format(1.23456), '1.23456');
assert.equal(new Intl.NumberFormat('en-US', { minimumFractionDigits: 2, roundingPriority: 'morePrecision' }).resolvedOptions().maximumSignificantDigits, 21);
assert.equal(new Intl.NumberFormat('en-US', { maximumSignificantDigits: 2, roundingPriority: 'morePrecision' }).format(1.23456), '1.235');
assert.equal(new Intl.NumberFormat('en-US', { maximumSignificantDigits: 2, roundingPriority: 'morePrecision' }).resolvedOptions().maximumFractionDigits, 3);
assert.equal(new Intl.NumberFormat('en-US', { notation: 'compact', roundingPriority: 'lessPrecision' }).resolvedOptions().maximumSignificantDigits, 21);
assert.equal(new Intl.NumberFormat('en-US', { minimumFractionDigits: 2, maximumFractionDigits: 2, maximumSignificantDigits: 2, roundingPriority: 'morePrecision' }).format(1.234), '1.23');
assert.equal(new Intl.NumberFormat('en-US', { minimumFractionDigits: 2, maximumFractionDigits: 2, maximumSignificantDigits: 2, roundingPriority: 'lessPrecision' }).format(1.234), '1.2');
assert.equal(new Intl.NumberFormat('en-US', { minimumFractionDigits: 2, trailingZeroDisplay: 'stripIfInteger' }).format(1.0), '1');
assert.equal(new Intl.NumberFormat('en-US', { minimumFractionDigits: 2, trailingZeroDisplay: 'stripIfInteger' }).format(1.5), '1.50');
assert.equal(new Intl.NumberFormat('en-US', { minimumIntegerDigits: 4 }).format(7), '0,007');
assert.equal(new Intl.NumberFormat('en-US', { useGrouping: false }).format(123456), '123456');
assert.equal(new Intl.NumberFormat('en-US', { useGrouping: 'min2' }).format(1234), '1234');
assert.equal(new Intl.NumberFormat('en-US', { useGrouping: 'min2' }).format(12345), '12,345');
assert.equal(new Intl.NumberFormat('en-US', { useGrouping: true }).resolvedOptions().useGrouping, 'always');
assert.equal(new Intl.NumberFormat('en-US', { minimumSignificantDigits: 3, maximumSignificantDigits: 5 }).format(1.2), '1.20');

// All 5 signDisplay values on negative, -0, 0, positive, NaN, Infinity, -Infinity.
const signVals = [-5, -0, 0, 5, NaN, Infinity, -Infinity];
assert.deepEqual(signVals.map((v) => new Intl.NumberFormat('en-US', { signDisplay: 'auto' }).format(v)), ['-5', '-0', '0', '5', 'NaN', '∞', '-∞']);
assert.deepEqual(signVals.map((v) => new Intl.NumberFormat('en-US', { signDisplay: 'never' }).format(v)), ['5', '0', '0', '5', 'NaN', '∞', '∞']);
assert.deepEqual(signVals.map((v) => new Intl.NumberFormat('en-US', { signDisplay: 'always' }).format(v)), ['-5', '-0', '+0', '+5', '+NaN', '+∞', '-∞']);
assert.deepEqual(signVals.map((v) => new Intl.NumberFormat('en-US', { signDisplay: 'exceptZero' }).format(v)), ['-5', '0', '0', '+5', 'NaN', '+∞', '-∞']);
assert.deepEqual(signVals.map((v) => new Intl.NumberFormat('en-US', { signDisplay: 'negative' }).format(v)), ['-5', '0', '0', '5', 'NaN', '∞', '-∞']);

// BigInt and decimal string inputs.
assert.equal(new Intl.NumberFormat('en-US').format(123456789012345678901234567890n), '123,456,789,012,345,678,901,234,567,890');
assert.equal(new Intl.NumberFormat('en-US', { style: 'currency', currency: 'USD' }).format(12345678901234567890n), '$12,345,678,901,234,567,890.00');
assert.equal(new Intl.NumberFormat('en-US', { notation: 'compact' }).format(1500000000000n), '1.5T');
assert.equal(new Intl.NumberFormat('en-US').format('1234.56'), '1,234.56');
assert.equal(new Intl.NumberFormat('en-US').format('1e100000000'), '∞');
assert.equal(new Intl.NumberFormat('en-US').format('-1e100000000'), '-∞');
assert.equal(new Intl.NumberFormat('en-US').format('1e309'), '∞');
assert.equal(new Intl.NumberFormat('en-US').format('1e-100000000'), '0');
assert.equal(new Intl.NumberFormat('en-US', { notation: 'scientific' }).format('1e-500'), '1E-500');
assert.equal(new Intl.NumberFormat('en-US', { notation: 'scientific' }).format(10n ** 400n), '1E400');

// formatToParts, formatRange, formatRangeToParts across locales.
assert.deepEqual(
  new Intl.NumberFormat('en-US', { style: 'currency', currency: 'USD' }).formatToParts(-1234.56),
  [
    { type: 'minusSign', value: '-' },
    { type: 'currency', value: '$' },
    { type: 'integer', value: '1' },
    { type: 'group', value: ',' },
    { type: 'integer', value: '234' },
    { type: 'decimal', value: '.' },
    { type: 'fraction', value: '56' },
  ],
);
assert.equal(new Intl.NumberFormat('en-US').formatRange(3, 5), '3–5');
assert.equal(new Intl.NumberFormat('en-US').formatRange(3, 3), '~3');
assert.equal(new Intl.NumberFormat('en-US', { style: 'currency', currency: 'USD' }).formatRange(10, 20), '$10.00 – $20.00');
assert.equal(new Intl.NumberFormat('en-US', { style: 'currency', currency: 'USD' }).formatRange(10, 10), '~$10.00');
assert.equal(new Intl.NumberFormat('de-DE', { style: 'currency', currency: 'USD' }).formatRange(10, 20), '10,00–20,00\u00a0$');
assert.equal(new Intl.NumberFormat('de-DE').formatRange(3, 3), '≈3');
assert.equal(new Intl.NumberFormat('ja-JP').formatRange(3, 5), '3～5');
assert.equal(new Intl.NumberFormat('ja-JP').formatRange(3, 3), '約3');
assert.equal(new Intl.NumberFormat('zh-CN', { style: 'currency', currency: 'USD' }).formatRange(10, 20), 'US$10.00-20.00');
assert.deepEqual(
  new Intl.NumberFormat('en-US').formatRangeToParts(3, 3),
  [
    { type: 'approximatelySign', value: '~', source: 'shared' },
    { type: 'integer', value: '3', source: 'shared' },
  ],
);
assert.deepEqual(
  new Intl.NumberFormat('en-US').formatRangeToParts(-0, 0),
  [
    { type: 'minusSign', value: '-', source: 'startRange' },
    { type: 'integer', value: '0', source: 'startRange' },
    { type: 'literal', value: ' – ', source: 'shared' },
    { type: 'integer', value: '0', source: 'endRange' },
  ],
);

// Complete resolvedOptions() and option validation.
assert.deepEqual(new Intl.NumberFormat('en-US', { notation: 'compact' }).resolvedOptions(), {
  locale: 'en-US',
  numberingSystem: 'latn',
  style: 'decimal',
  minimumIntegerDigits: 1,
  minimumFractionDigits: 0,
  maximumFractionDigits: 0,
  minimumSignificantDigits: 1,
  maximumSignificantDigits: 2,
  useGrouping: 'min2',
  notation: 'compact',
  compactDisplay: 'short',
  signDisplay: 'auto',
  roundingIncrement: 1,
  roundingMode: 'halfExpand',
  roundingPriority: 'morePrecision',
  trailingZeroDisplay: 'auto',
});
assert.throws(() => new Intl.NumberFormat('en-US', { style: 'currency' }), TypeError);
assert.throws(() => new Intl.NumberFormat('en-US', { style: 'currency', currency: 'US' }), RangeError);
assert.throws(() => new Intl.NumberFormat('en-US', { style: 'unit' }), TypeError);
assert.throws(() => new Intl.NumberFormat('en-US', { style: 'unit', unit: 'bogus' }), RangeError);
assert.throws(() => new Intl.NumberFormat('en-US', { style: 'bogus' }), RangeError);
assert.throws(() => new Intl.NumberFormat('en-US', { useGrouping: 'bogus' }), RangeError);
assert.throws(() => new Intl.NumberFormat('en-US', { minimumFractionDigits: 4, maximumFractionDigits: 2 }), RangeError);
assert.throws(() => new Intl.NumberFormat('en-US', { maximumSignificantDigits: 3, roundingIncrement: 5 }), TypeError);
assert.throws(() => new Intl.NumberFormat('en-US', { notation: 'compact', roundingIncrement: 5 }), TypeError);
assert.throws(() => new Intl.NumberFormat('en-US', { minimumFractionDigits: 2, maximumFractionDigits: 2, roundingIncrement: 5, roundingPriority: 'morePrecision' }), TypeError);
assert.throws(() => new Intl.NumberFormat('en-US', { minimumFractionDigits: 1, maximumFractionDigits: 2, roundingIncrement: 5 }), RangeError);
assert.throws(() => new Intl.NumberFormat('en-US', { roundingMode: 'bogus' }), RangeError);
assert.throws(() => new Intl.NumberFormat('en-US').formatRange(NaN, 5), RangeError);
assert.throws(() => new Intl.NumberFormat('en-US').formatRange(undefined, 5), TypeError);
assert.throws(() => Intl.NumberFormat.prototype.format, TypeError);

// Call-without-new and ES6 subclassing for callable Intl constructors.
assert.equal(Intl.NumberFormat('en-US').format(1234), '1,234');
assert.equal(Intl.DateTimeFormat('en-US', { timeZone: 'UTC', year: 'numeric' }).format(new Date(0)), '1970');
assert.equal(Intl.Collator('en-US', { numeric: true }).compare('a2', 'a10'), -1);
class SubNF extends Intl.NumberFormat {}
class SubDTF extends Intl.DateTimeFormat {}
class SubCol extends Intl.Collator {}
const subNf = new SubNF('en-US');
assert.ok(subNf instanceof SubNF && subNf instanceof Intl.NumberFormat);
assert.equal(subNf.format(42), '42');
const subDtf = new SubDTF('en-US', { timeZone: 'UTC', year: 'numeric' });
assert.ok(subDtf instanceof SubDTF && subDtf instanceof Intl.DateTimeFormat);
assert.equal(subDtf.format(new Date(0)), '1970');
const subCol = new SubCol('en-US', { numeric: true });
assert.ok(subCol instanceof SubCol && subCol instanceof Intl.Collator);
assert.equal(subCol.compare('a2', 'a10'), -1);
";

const PLURAL_RULES_SCRIPT: &str = r"
'use strict';
const assert = require('node:assert/strict');

// Core #709 regression: English 1 must return 'one', not 'other'.
const enCard = new Intl.PluralRules('en-US');
assert.equal(enCard.select(0), 'other');
assert.equal(enCard.select(1), 'one');
assert.equal(enCard.select(-1), 'one');
assert.equal(enCard.select(2), 'other');
assert.equal(new Intl.PluralRules('en-US', { minimumFractionDigits: 1 }).select(1), 'other');
assert.equal(enCard.select(NaN), 'other');
assert.equal(enCard.select(Infinity), 'other');

// English ordinals.
const enOrd = new Intl.PluralRules('en-US', { type: 'ordinal' });
assert.deepEqual(
  [0, 1, 2, 3, 4, 11, 12, 13, 21, 22, 23, 24].map((n) => enOrd.select(n)),
  ['other', 'one', 'two', 'few', 'other', 'other', 'other', 'other', 'one', 'two', 'few', 'other'],
);

// Major CLDR cardinal families.
assert.deepEqual([0, 1, 1.5, 2, 1000000].map((n) => new Intl.PluralRules('fr').select(n)), ['one', 'one', 'one', 'other', 'many']);
assert.deepEqual([0, 1, 2, 1000000].map((n) => new Intl.PluralRules('es').select(n)), ['other', 'one', 'other', 'many']);
assert.deepEqual([0, 0.5, 1, 1.5, 2].map((n) => new Intl.PluralRules('da').select(n)), ['other', 'one', 'one', 'one', 'other']);
assert.deepEqual([0, 1, 2, 5, 11, 21, 22, 25, 1.5].map((n) => new Intl.PluralRules('ru').select(n)), ['many', 'one', 'few', 'many', 'many', 'one', 'few', 'many', 'other']);
assert.deepEqual([0, 1, 2, 5, 12, 22, 1.5].map((n) => new Intl.PluralRules('pl').select(n)), ['many', 'one', 'few', 'many', 'many', 'few', 'other']);
assert.deepEqual([0, 1, 2, 5, 1.5].map((n) => new Intl.PluralRules('cs').select(n)), ['other', 'one', 'few', 'other', 'many']);
assert.deepEqual([0, 1, 2, 3, 10, 11, 99, 100, 103, 111].map((n) => new Intl.PluralRules('ar').select(n)), ['zero', 'one', 'two', 'few', 'few', 'many', 'many', 'other', 'few', 'many']);
assert.deepEqual([0, 1, 2, 3, 0.5].map((n) => new Intl.PluralRules('he').select(n)), ['other', 'one', 'two', 'other', 'one']);
assert.deepEqual([0, 1, 1.5, 2].map((n) => new Intl.PluralRules('hi').select(n)), ['one', 'one', 'other', 'other']);
assert.deepEqual([0, 1, 2].map((n) => new Intl.PluralRules('tr').select(n)), ['other', 'one', 'other']);
for (const loc of ['ja', 'zh', 'ko', 'vi', 'th', 'id']) {
  const pr = new Intl.PluralRules(loc);
  assert.deepEqual(pr.resolvedOptions().pluralCategories, ['other'], loc);
  assert.equal(pr.select(1), 'other', loc);
}

// Non-English ordinals.
assert.deepEqual([1, 2, 3, 11, 12, 21, 22].map((n) => new Intl.PluralRules('sv', { type: 'ordinal' }).select(n)), ['one', 'one', 'other', 'other', 'other', 'one', 'one']);
assert.deepEqual([1, 8, 11, 12, 80, 100, 800].map((n) => new Intl.PluralRules('it', { type: 'ordinal' }).select(n)), ['other', 'many', 'many', 'other', 'many', 'other', 'many']);
assert.deepEqual([1, 2, 3, 4, 5, 6, 7].map((n) => new Intl.PluralRules('hi', { type: 'ordinal' }).select(n)), ['one', 'two', 'two', 'few', 'other', 'many', 'other']);
assert.deepEqual([1, 3, 13, 23].map((n) => new Intl.PluralRules('uk', { type: 'ordinal' }).select(n)), ['other', 'few', 'other', 'few']);

// selectRange() and resolvedOptions().
assert.equal(enCard.selectRange(0, 1), 'other');
assert.equal(enCard.selectRange(1, 1), 'other');
assert.equal(new Intl.PluralRules('fr').selectRange(0, 1), 'one');
assert.equal(new Intl.PluralRules('ru').selectRange(1, 2), 'few');
assert.equal(new Intl.PluralRules('ru').selectRange(1, 5), 'many');
assert.equal(new Intl.PluralRules('ru').selectRange(5, 1), 'one');
assert.equal(new Intl.PluralRules('pl').selectRange(1, 2), 'few');
assert.equal(new Intl.PluralRules('ar').selectRange(0, 1), 'zero');
assert.equal(new Intl.PluralRules('ar').selectRange(1, 3), 'few');
assert.equal(new Intl.PluralRules('ar').selectRange(1, 11), 'many');
assert.equal(new Intl.PluralRules('ar').selectRange(1, 100), 'other');

assert.deepEqual(new Intl.PluralRules('en').resolvedOptions(), {
  locale: 'en',
  type: 'cardinal',
  notation: 'standard',
  minimumIntegerDigits: 1,
  minimumFractionDigits: 0,
  maximumFractionDigits: 3,
  pluralCategories: ['one', 'other'],
  roundingIncrement: 1,
  roundingMode: 'halfExpand',
  roundingPriority: 'auto',
  trailingZeroDisplay: 'auto',
});

assert.throws(() => enCard.selectRange(NaN, 1), RangeError);
assert.throws(() => enCard.selectRange(undefined, 1), TypeError);
assert.throws(() => enCard.select(1n), TypeError);
assert.throws(() => new Intl.PluralRules('en', { type: 'bogus' }), RangeError);
assert.throws(() => new Intl.PluralRules('en-US', { compactDisplay: 'bogus' }), RangeError);
assert.equal(new Intl.PluralRules('fr', { notation: 'compact' }).select(1000000), 'many');
assert.equal(new Intl.PluralRules('en', { notation: 'compact' }).select(1000), 'other');
";

const RELATIVE_TIME_SCRIPT: &str = r"
'use strict';
const assert = require('node:assert/strict');

// Core #709 regressions: numeric: 'auto' phrasing & singular/plural forms.
const enAuto = new Intl.RelativeTimeFormat('en-US', { numeric: 'auto' });
assert.equal(enAuto.format(-1, 'day'), 'yesterday');
assert.equal(enAuto.format(0, 'day'), 'today');
assert.equal(enAuto.format(-0, 'day'), 'today');
assert.equal(enAuto.format(1, 'day'), 'tomorrow');
assert.equal(enAuto.format(-2, 'day'), '2 days ago');
assert.equal(enAuto.format(2, 'days'), 'in 2 days');
assert.equal(enAuto.format(0, 'second'), 'now');
assert.equal(enAuto.format(-1, 'year'), 'last year');
assert.equal(enAuto.format(1, 'month'), 'next month');

const enAlways = new Intl.RelativeTimeFormat('en-US', { numeric: 'always' });
assert.equal(enAlways.format(-1, 'day'), '1 day ago');
assert.equal(enAlways.format(-0, 'day'), '0 days ago');
assert.equal(enAlways.format(0, 'day'), 'in 0 days');
assert.equal(enAlways.format(1, 'day'), 'in 1 day');
assert.equal(new Intl.RelativeTimeFormat('en-US', { style: 'short' }).format(-2, 'quarter'), '2 qtrs. ago');
assert.equal(new Intl.RelativeTimeFormat('en-US', { style: 'narrow' }).format(5, 'minute'), 'in 5m');

// Multi-locale coverage: zh, ja, de, fr, es, ko.
assert.equal(new Intl.RelativeTimeFormat('zh-CN', { numeric: 'auto' }).format(-2, 'day'), '前天');
assert.equal(new Intl.RelativeTimeFormat('zh-CN', { numeric: 'auto' }).format(-1, 'day'), '昨天');
assert.equal(new Intl.RelativeTimeFormat('zh-CN', { numeric: 'auto' }).format(0, 'day'), '今天');
assert.equal(new Intl.RelativeTimeFormat('zh-CN', { numeric: 'auto' }).format(1, 'day'), '明天');
assert.equal(new Intl.RelativeTimeFormat('zh-CN', { numeric: 'auto' }).format(2, 'day'), '后天');
assert.equal(new Intl.RelativeTimeFormat('zh-CN').format(3, 'day'), '3天后');
assert.equal(new Intl.RelativeTimeFormat('zh-CN').format(-3, 'day'), '3天前');

assert.equal(new Intl.RelativeTimeFormat('ja-JP', { numeric: 'auto' }).format(-1, 'day'), '昨日');
assert.equal(new Intl.RelativeTimeFormat('ja-JP', { numeric: 'auto' }).format(0, 'day'), '今日');
assert.equal(new Intl.RelativeTimeFormat('ja-JP', { numeric: 'auto' }).format(1, 'day'), '明日');
assert.equal(new Intl.RelativeTimeFormat('ja-JP').format(-2, 'day'), '2 日前');
assert.equal(new Intl.RelativeTimeFormat('ja-JP', { style: 'narrow' }).format(-2, 'day'), '2日前');

assert.equal(new Intl.RelativeTimeFormat('de-DE', { numeric: 'auto' }).format(-1, 'day'), 'gestern');
assert.equal(new Intl.RelativeTimeFormat('de-DE', { numeric: 'auto' }).format(-2, 'day'), 'vorgestern');
assert.equal(new Intl.RelativeTimeFormat('de-DE').format(-1, 'day'), 'vor 1 Tag');
assert.equal(new Intl.RelativeTimeFormat('de-DE').format(-2, 'day'), 'vor 2 Tagen');

assert.equal(new Intl.RelativeTimeFormat('fr-FR', { numeric: 'auto' }).format(0, 'day'), 'aujourd’hui');
assert.equal(new Intl.RelativeTimeFormat('fr-FR', { numeric: 'auto' }).format(-1, 'day'), 'hier');
assert.equal(new Intl.RelativeTimeFormat('fr-FR').format(2, 'day'), 'dans 2 jours');
assert.equal(new Intl.RelativeTimeFormat('fr-FR', { style: 'narrow' }).format(-2, 'hour'), '-2 h');

assert.equal(new Intl.RelativeTimeFormat('es-ES', { numeric: 'auto' }).format(-1, 'day'), 'ayer');
assert.equal(new Intl.RelativeTimeFormat('es-ES', { numeric: 'auto' }).format(1, 'day'), 'mañana');
assert.equal(new Intl.RelativeTimeFormat('es-ES').format(2, 'day'), 'dentro de 2 días');

assert.equal(new Intl.RelativeTimeFormat('ko-KR', { numeric: 'auto' }).format(-1, 'day'), '어제');
assert.equal(new Intl.RelativeTimeFormat('ko-KR', { numeric: 'auto' }).format(0, 'day'), '오늘');
assert.equal(new Intl.RelativeTimeFormat('ko-KR').format(2, 'day'), '2일 후');

// formatToParts(), resolvedOptions(), and error validation.
assert.deepEqual(enAlways.formatToParts(1000, 'days'), [
  { type: 'literal', value: 'in ' },
  { type: 'integer', value: '1', unit: 'day' },
  { type: 'group', value: ',', unit: 'day' },
  { type: 'integer', value: '000', unit: 'day' },
  { type: 'literal', value: ' days' },
]);
assert.deepEqual(enAuto.formatToParts(-1, 'day'), [{ type: 'literal', value: 'yesterday' }]);
assert.deepEqual(enAlways.resolvedOptions(), {
  locale: 'en-US',
  style: 'long',
  numeric: 'always',
  numberingSystem: 'latn',
});
assert.throws(() => enAlways.format(1, 'decade'), RangeError);
assert.throws(() => enAlways.format(NaN, 'day'), RangeError);
assert.throws(() => enAlways.format(Infinity, 'day'), RangeError);
assert.throws(() => enAlways.format(1n, 'day'), TypeError);
";

const SEGMENTER_SCRIPT: &str = r#"
'use strict';
const assert = require('node:assert/strict');

// Core #709 regressions: Regional Indicator flag pairing, ZWJ, skin tones, keycaps, Hangul, CRLF.
const segG = new Intl.Segmenter('en-US', { granularity: 'grapheme' });
assert.deepEqual(segG.resolvedOptions(), { locale: 'en-US', granularity: 'grapheme' });

const graphemeCases = [
  ['🇺🇸', ['🇺🇸']],
  ['🇺🇸🇯🇵', ['🇺🇸', '🇯🇵']],
  ['🇺🇸🇯', ['🇺🇸', '🇯']],
  ['a🇺🇸b', ['a', '🇺🇸', 'b']],
  ['👨‍👩‍👧‍👦', ['👨‍👩‍👧‍👦']],
  ['👩‍💻', ['👩‍💻']],
  ['👩🏽‍💻', ['👩🏽‍💻']],
  ['🏳️‍🌈', ['🏳️‍🌈']],
  ['🏴󠁧󠁢󠁥󠁮󠁧󠁿', ['🏴󠁧󠁢󠁥󠁮󠁧󠁿']],
  ['👍🏽', ['👍🏽']],
  ['1️⃣#️⃣*️⃣', ['1️⃣', '#️⃣', '*️⃣']],
  ['1\u20e3', ['1\u20e3']],
  ['e\u0301', ['e\u0301']],
  ['a\r\nb\nc', ['a', '\r\n', 'b', '\n', 'c']],
  ['\u1100\u1161\u11a8', ['\u1100\u1161\u11a8']],
  ['\uac00\u11a8', ['\uac00\u11a8']],
  ['\u0915\u094d\u0937', ['\u0915\u094d\u0937']],
];
for (const [input, expected] of graphemeCases) {
  const segs = [...segG.segment(input)];
  assert.deepEqual(segs.map((s) => s.segment), expected, `grapheme: ${JSON.stringify(input)}`);
  for (const entry of segs) {
    assert.equal('isWordLike' in entry, false, 'grapheme entries must not have isWordLike');
  }
}

// Segments.prototype.containing(codeUnitIndex) per ECMA-402.
const segs = segG.segment('a🇺🇸b');
assert.equal(segs.containing(-1), undefined);
assert.deepEqual(segs.containing(0), { segment: 'a', index: 0, input: 'a🇺🇸b' });
for (const idx of [1, 2, 3, 4, 1.9]) {
  assert.deepEqual(segs.containing(idx), { segment: '🇺🇸', index: 1, input: 'a🇺🇸b' }, `idx=${idx}`);
}
assert.deepEqual(segs.containing(5), { segment: 'b', index: 5, input: 'a🇺🇸b' });
assert.equal(segs.containing(6), undefined);
assert.equal(segs.containing(Infinity), undefined);
assert.equal(segs.containing(-Infinity), undefined);
assert.deepEqual(segs.containing(NaN), { segment: 'a', index: 0, input: 'a🇺🇸b' });
assert.deepEqual(segs.containing(undefined), { segment: 'a', index: 0, input: 'a🇺🇸b' });
assert.equal(segG.segment('').containing(0), undefined);
assert.throws(() => segs.containing(1n), TypeError);
const segProto = Object.getPrototypeOf(segs);
assert.throws(() => segProto.containing.call({}, Infinity), TypeError);
assert.throws(() => segProto[Symbol.iterator].call({}), TypeError);
// Re-iterating the same Segments object works cleanly.
assert.equal([...segs].length, 3);
assert.equal([...segs].length, 3);

// Word granularity.
const segW = new Intl.Segmenter('en-US', { granularity: 'word' });
assert.deepEqual(segW.resolvedOptions(), { locale: 'en-US', granularity: 'word' });
assert.deepEqual(
  [...segW.segment("Hello, world! It's 42.5.")].map((s) => [s.segment, s.isWordLike]),
  [
    ['Hello', true], [',', false], [' ', false], ['world', true], ['!', false],
    [' ', false], ["It's", true], [' ', false], ['42.5', true], ['.', false],
  ],
);
assert.deepEqual(
  [...segW.segment('こんにちは世界')].map((s) => [s.segment, s.isWordLike]),
  [['こんにちは', true], ['世', true], ['界', true]],
);
assert.deepEqual(
  [...segW.segment('我喜欢编程语言')].map((s) => [s.segment, s.isWordLike]),
  [['我', true], ['喜', true], ['欢', true], ['编', true], ['程', true], ['语', true], ['言', true]],
);
assert.deepEqual(
  [...segW.segment('hi 🇺🇸🇯🇵 there 👨‍💻!')].map((s) => [s.segment, s.isWordLike]),
  [['hi', true], [' ', false], ['🇺🇸', false], ['🇯🇵', false], [' ', false], ['there', true], [' ', false], ['👨‍💻', false], ['!', false]],
);

// Sentence granularity (Latin punctuation, quotes/parens, abbreviations, decimals, CJK).
const segS = new Intl.Segmenter('en-US', { granularity: 'sentence' });
assert.deepEqual(segS.resolvedOptions(), { locale: 'en-US', granularity: 'sentence' });
assert.deepEqual(
  [...segS.segment('Hello world. How are you? Great!')].map((s) => s.segment),
  ['Hello world. ', 'How are you? ', 'Great!'],
);
assert.deepEqual(
  [...segS.segment('He said "Hello!" Then he left.')].map((s) => s.segment),
  ['He said "Hello!" ', 'Then he left.'],
);
assert.deepEqual(
  [...segS.segment('First sentence.\nSecond sentence.')].map((s) => s.segment),
  ['First sentence.\n', 'Second sentence.'],
);
assert.deepEqual(
  [...segS.segment('你好世界。你好吗？太棒了！')].map((s) => s.segment),
  ['你好世界。', '你好吗？', '太棒了！'],
);
assert.deepEqual(
  [...segS.segment('Wait... Really?! Yes.')].map((s) => s.segment),
  ['Wait... ', 'Really?! ', 'Yes.'],
);
assert.deepEqual(
  [...segS.segment('Use e.g. apples or oranges.')].map((s) => s.segment),
  ['Use e.g. apples or oranges.'],
);
assert.deepEqual(
  [...segS.segment('Price is $3.50 today. Next item.')].map((s) => s.segment),
  ['Price is $3.50 today. ', 'Next item.'],
);
assert.deepEqual(
  [...segS.segment('(Hello.) Next.')].map((s) => s.segment),
  ['(Hello.) ', 'Next.'],
);

assert.throws(() => new Intl.Segmenter('en-US', { granularity: 'bogus' }), RangeError);
assert.throws(() => new Intl.Segmenter('en-US', 42), TypeError);
"#;

const LIST_FORMAT_SCRIPT: &str = r"
'use strict';
const assert = require('node:assert/strict');

// Core #709 regression: zh-CN must NEVER mix English 'and'/'or'.
assert.equal(new Intl.ListFormat('zh-CN').format(['苹果', '香蕉', '橘子']), '苹果、香蕉和橘子');
assert.equal(new Intl.ListFormat('zh-CN', { type: 'disjunction' }).format(['苹果', '香蕉', '橘子']), '苹果、香蕉或橘子');
assert.equal(new Intl.ListFormat('zh-CN', { style: 'narrow' }).format(['苹果', '香蕉', '橘子']), '苹果、香蕉、橘子');
assert.equal(new Intl.ListFormat('zh-CN', { type: 'unit' }).format(['A', 'B', 'C']), 'ABC');
assert.deepEqual(
  new Intl.ListFormat('zh-CN', { type: 'unit' }).formatToParts(['A', 'B', 'C']),
  [
    { type: 'element', value: 'A' },
    { type: 'element', value: 'B' },
    { type: 'element', value: 'C' },
  ],
);
assert.deepEqual(
  new Intl.ListFormat('zh-CN').formatToParts(['苹果', '香蕉', '橘子']),
  [
    { type: 'element', value: '苹果' },
    { type: 'literal', value: '、' },
    { type: 'element', value: '香蕉' },
    { type: 'literal', value: '和' },
    { type: 'element', value: '橘子' },
  ],
);

// Multi-locale conjunction, disjunction, and unit formatting.
const cases = [
  ['en-US', 'A and B', 'A, B, and C', 'A or B', 'A, B, or C', 'A, B, C'],
  ['en-GB', 'A and B', 'A, B and C', 'A or B', 'A, B or C', 'A, B, C'],
  ['ja-JP', 'A、B', 'A、B、C', 'AまたはB', 'A、B、またはC', 'A B C'],
  ['de-DE', 'A und B', 'A, B und C', 'A oder B', 'A, B oder C', 'A, B und C'],
  ['fr-FR', 'A et B', 'A, B et C', 'A ou B', 'A, B ou C', 'A, B et C'],
  ['es-ES', 'A y B', 'A, B y C', 'A o B', 'A, B o C', 'A, B y C'],
  ['ko-KR', 'A 및 B', 'A, B 및 C', 'A 또는 B', 'A, B 또는 C', 'A B C'],
  ['pt-BR', 'A e B', 'A, B e C', 'A ou B', 'A, B ou C', 'A, B e C'],
  ['it-IT', 'A e B', 'A, B e C', 'A o B', 'A, B o C', 'A, B e C'],
  ['ru-RU', 'A и B', 'A, B и C', 'A или B', 'A, B или C', 'A B C'],
];
for (const [loc, c2, c3, d2, d3, u3] of cases) {
  assert.equal(new Intl.ListFormat(loc, { type: 'conjunction' }).format(['A', 'B']), c2, `${loc} c2`);
  assert.equal(new Intl.ListFormat(loc, { type: 'conjunction' }).format(['A', 'B', 'C']), c3, `${loc} c3`);
  assert.equal(new Intl.ListFormat(loc, { type: 'disjunction' }).format(['A', 'B']), d2, `${loc} d2`);
  assert.equal(new Intl.ListFormat(loc, { type: 'disjunction' }).format(['A', 'B', 'C']), d3, `${loc} d3`);
  assert.equal(new Intl.ListFormat(loc, { type: 'unit' }).format(['A', 'B', 'C']), u3, `${loc} u3`);
}

// Edge cases, iterables, resolvedOptions(), and validation.
const enList = new Intl.ListFormat('en-US', { style: 'short', type: 'conjunction' });
assert.equal(enList.format(undefined), '');
assert.equal(enList.format([]), '');
assert.equal(enList.format(['solo']), 'solo');
assert.equal(enList.format(new Set(['a', 'b', 'c'])), 'a, b, & c');
assert.deepEqual(enList.resolvedOptions(), { locale: 'en-US', type: 'conjunction', style: 'short' });
assert.throws(() => enList.format([1, 2]), TypeError);
assert.throws(() => enList.format(null), TypeError);
assert.throws(() => new Intl.ListFormat('en-US', { type: 'bogus' }), RangeError);
assert.throws(() => new Intl.ListFormat('en-US', { style: 'bogus' }), RangeError);
assert.throws(() => new Intl.ListFormat('en-US', 42), TypeError);
";

#[test]
fn number_format_decimal_percent_currency_and_units() {
    run_js(NUMBER_FORMAT_CORE_SCRIPT);
}

#[test]
fn number_format_notation_rounding_sign_range_and_validation() {
    run_js(NUMBER_FORMAT_ADVANCED_SCRIPT);
}

#[test]
fn plural_rules_cldr_families_and_select_range() {
    run_js(PLURAL_RULES_SCRIPT);
}

#[test]
fn relative_time_format_locales_styles_and_parts() {
    run_js(RELATIVE_TIME_SCRIPT);
}

#[test]
fn segmenter_grapheme_word_sentence_and_containing() {
    run_js(SEGMENTER_SCRIPT);
}

const HONEST_LOCALE_RESOLUTION_SCRIPT: &str = r"
'use strict';
const assert = require('node:assert/strict');

// English-only constructors must filter supportedLocalesOf honestly and report
// 'en-US' (not the unsupported requested tag) when falling back to English data.
for (const [name, make] of [
  ['DisplayNames', (loc) => new Intl.DisplayNames(loc, { type: 'language' })],
  ['DurationFormat', (loc) => new Intl.DurationFormat(loc)],
  ['Collator', (loc) => new Intl.Collator(loc)],
  ['Segmenter', (loc) => new Intl.Segmenter(loc)],
]) {
  const Ctor = Intl[name];
  assert.deepEqual(
    Ctor.supportedLocalesOf(['en', 'en-US', 'en-GB', 'zh-CN', 'de-DE', 'fr-FR', 'xx']),
    ['en', 'en-US', 'en-GB'],
    `${name}.supportedLocalesOf mixed`,
  );
  assert.deepEqual(Ctor.supportedLocalesOf(['zh-CN', 'ja-JP', 'de-DE']), [], `${name} unsupported`);
  assert.deepEqual(Ctor.supportedLocalesOf(['en-US', 'en-us']), ['en-US'], `${name} dedup`);
  assert.equal(make('zh-CN').resolvedOptions().locale, 'en-US', `${name} fallback locale`);
  assert.equal(make(['zh-CN', 'en-GB']).resolvedOptions().locale, 'en-GB', `${name} second match`);
  assert.equal(make('en').resolvedOptions().locale, 'en', `${name} en`);
  assert.equal(make(undefined).resolvedOptions().locale, 'en-US', `${name} default`);
}

// Multi-locale constructors must report their actual CLDR-supported sets and
// fall back cleanly across preference lists.
assert.deepEqual(
  Intl.DateTimeFormat.supportedLocalesOf(['en-US', 'zh-CN', 'de-DE', 'ja-JP', 'fr-FR', 'ko-KR', 'nl-NL', 'xx']),
  ['en-US', 'zh-CN', 'de-DE', 'ja-JP', 'fr-FR', 'ko-KR'],
);
assert.equal(new Intl.DateTimeFormat('nl-NL', { timeZone: 'UTC' }).resolvedOptions().locale, 'en-US');
{
  const instant = new Date('2026-12-27T12:34:56Z');
  const morning = new Date('2026-01-05T09:05:09Z');
  const dtf = new Intl.DateTimeFormat(['nl-NL', 'de-DE'], { dateStyle: 'long', timeZone: 'UTC' });
  assert.equal(dtf.resolvedOptions().locale, 'de-DE');
  assert.equal(dtf.format(instant), '27. Dezember 2026');

  assert.equal(new Intl.DateTimeFormat('zh-CN', { dateStyle: 'full', timeZone: 'UTC' }).format(instant), '2026年12月27日星期日');
  assert.equal(new Intl.DateTimeFormat('zh-CN', { dateStyle: 'long', timeZone: 'UTC' }).format(instant), '2026年12月27日');
  assert.equal(new Intl.DateTimeFormat('zh-CN', { timeZone: 'UTC' }).format(instant), '2026/12/27');
  assert.equal(new Intl.DateTimeFormat('zh-TW', { dateStyle: 'full', timeZone: 'UTC' }).format(instant), '2026年12月27日 星期日');
  assert.equal(new Intl.DateTimeFormat('ja-JP', { dateStyle: 'full', timeZone: 'UTC' }).format(instant), '2026年12月27日日曜日');
  assert.equal(new Intl.DateTimeFormat('ja-JP', { dateStyle: 'long', timeZone: 'UTC' }).format(instant), '2026年12月27日');
  assert.equal(new Intl.DateTimeFormat('ko-KR', { dateStyle: 'full', timeZone: 'UTC' }).format(instant), '2026년 12월 27일 일요일');
  assert.equal(new Intl.DateTimeFormat('ko-KR', { dateStyle: 'short', timeZone: 'UTC' }).format(instant), '26. 12. 27.');
  assert.equal(new Intl.DateTimeFormat('ko-KR', { timeStyle: 'short', timeZone: 'UTC' }).format(morning), '오전 9:05');
  assert.equal(new Intl.DateTimeFormat('fr-FR', { dateStyle: 'long', timeZone: 'UTC' }).format(instant), '27 décembre 2026');
  assert.equal(new Intl.DateTimeFormat('es-ES', { dateStyle: 'long', timeZone: 'UTC' }).format(instant), '27 de diciembre de 2026');
  assert.equal(new Intl.DateTimeFormat('pt-BR', { dateStyle: 'long', timeZone: 'UTC' }).format(instant), '27 de dezembro de 2026');
  assert.equal(new Intl.DateTimeFormat('it-IT', { dateStyle: 'long', timeZone: 'UTC' }).format(instant), '27 dicembre 2026');
  assert.equal(new Intl.DateTimeFormat('ru-RU', { dateStyle: 'long', timeZone: 'UTC' }).format(instant), '27 декабря 2026 г.');
  assert.equal(new Intl.DateTimeFormat('en-GB', { dateStyle: 'long', timeZone: 'UTC' }).format(instant), '27 December 2026');
  assert.equal(new Intl.DateTimeFormat('en-GB', { timeZone: 'UTC' }).format(instant), '27/12/2026');
}

assert.deepEqual(
  Intl.NumberFormat.supportedLocalesOf(['en-US', 'de-DE', 'zh-CN', 'ja-JP', 'fi-FI', 'xx']),
  ['en-US', 'de-DE', 'zh-CN', 'ja-JP'],
);
assert.equal(new Intl.NumberFormat('fi-FI').resolvedOptions().locale, 'en-US');
{
  const nf = new Intl.NumberFormat(['fi-FI', 'de-DE']);
  assert.equal(nf.resolvedOptions().locale, 'de-DE');
  assert.equal(nf.format(1234.5), '1.234,5');
}

assert.deepEqual(
  Intl.PluralRules.supportedLocalesOf(['en-US', 'ar-EG', 'pl-PL', 'cy-GB', 'xx']),
  ['en-US', 'ar-EG', 'pl-PL'],
);
assert.equal(new Intl.PluralRules('cy-GB').resolvedOptions().locale, 'en-US');
{
  const pr = new Intl.PluralRules(['cy-GB', 'ru-RU']);
  assert.equal(pr.resolvedOptions().locale, 'ru-RU');
  assert.equal(pr.select(2), 'few');
}

assert.deepEqual(
  Intl.RelativeTimeFormat.supportedLocalesOf(['en-US', 'zh-CN', 'ja-JP', 'ru-RU', 'fi-FI']),
  ['en-US', 'zh-CN', 'ja-JP'],
);
assert.equal(new Intl.RelativeTimeFormat('ru-RU').resolvedOptions().locale, 'en-US');
{
  const rtf = new Intl.RelativeTimeFormat(['ru-RU', 'de-DE'], { numeric: 'auto' });
  assert.equal(rtf.resolvedOptions().locale, 'de-DE');
  assert.equal(rtf.format(-1, 'day'), 'gestern');
}

assert.deepEqual(
  Intl.ListFormat.supportedLocalesOf(['en-US', 'zh-CN', 'ru-RU', 'nl-NL', 'ar-EG']),
  ['en-US', 'zh-CN', 'ru-RU'],
);
assert.equal(new Intl.ListFormat('nl-NL').resolvedOptions().locale, 'en-US');
{
  const lf = new Intl.ListFormat(['nl-NL', 'fr-FR']);
  assert.equal(lf.resolvedOptions().locale, 'fr-FR');
  assert.equal(lf.format(['A', 'B']), 'A et B');
}

// supportedLocalesOf option & tag validation + getCanonicalLocales.
assert.deepEqual(
  Intl.DateTimeFormat.supportedLocalesOf(['en-US'], { localeMatcher: 'lookup' }),
  ['en-US'],
);
assert.equal(Intl.DateTimeFormat.supportedLocalesOf.length, 1);
assert.throws(
  () => Intl.DateTimeFormat.supportedLocalesOf(['en-US'], { localeMatcher: 'bogus' }),
  RangeError,
);
assert.throws(() => Intl.DateTimeFormat.supportedLocalesOf(['en_US']), RangeError);
assert.throws(() => Intl.DateTimeFormat.supportedLocalesOf(null), TypeError);
assert.deepEqual(Intl.getCanonicalLocales(['en-us', 'DE-de', 'en-US']), ['en-US', 'de-DE']);
";

const PROTOTYPE_METHODS_SCRIPT: &str = r"
'use strict';
const assert = require('node:assert/strict');

// ECMA-402 prototype method descriptors, names, and lengths.
const TypedArrayProto = Object.getPrototypeOf(Int8Array.prototype);
for (const [proto, prop, len] of [
  [Number.prototype, 'toLocaleString', 0],
  [BigInt.prototype, 'toLocaleString', 0],
  [Date.prototype, 'toLocaleString', 0],
  [Date.prototype, 'toLocaleDateString', 0],
  [Date.prototype, 'toLocaleTimeString', 0],
  [String.prototype, 'localeCompare', 1],
  [Array.prototype, 'toLocaleString', 0],
  [TypedArrayProto, 'toLocaleString', 0],
]) {
  const desc = Object.getOwnPropertyDescriptor(proto, prop);
  assert.equal(desc.value.name, prop, `${prop} name`);
  assert.equal(desc.value.length, len, `${prop} length`);
  assert.equal(desc.writable, true, `${prop} writable`);
  assert.equal(desc.enumerable, false, `${prop} enumerable`);
  assert.equal(desc.configurable, true, `${prop} configurable`);
}

// Number.prototype.toLocaleString & BigInt.prototype.toLocaleString.
assert.equal((1234.5).toLocaleString('en-US', { style: 'currency', currency: 'USD' }), '$1,234.50');
assert.equal((1234567.89).toLocaleString('de-DE'), '1.234.567,89');
assert.equal(new Number(1234.5).toLocaleString('de-DE'), '1.234,5');
assert.equal(1234567n.toLocaleString('de-DE'), '1.234.567');
assert.equal(12345678901234567890n.toLocaleString('de-DE'), '12.345.678.901.234.567.890');
assert.equal((-1234n).toLocaleString('en-US', { style: 'currency', currency: 'USD' }), '-$1,234.00');
assert.equal(Object(1234n).toLocaleString('de-DE'), '1.234');
assert.throws(() => Number.prototype.toLocaleString.call('123'), TypeError);
assert.throws(() => Number.prototype.toLocaleString.call(123n), TypeError);
assert.throws(() => BigInt.prototype.toLocaleString.call(123), TypeError);

// Date.prototype.toLocaleString / toLocaleDateString / toLocaleTimeString.
const instant = new Date('2026-12-27T12:34:56Z');
const opts = Object.freeze({ timeZone: 'UTC' });
assert.equal(instant.toLocaleString('en-US', opts), '12/27/2026, 12:34:56 PM');
assert.equal(instant.toLocaleDateString('en-US', { weekday: 'long', timeZone: 'UTC' }), 'Sunday');
assert.equal(instant.toLocaleDateString('zh-CN', { weekday: 'long', timeZone: 'UTC' }), '星期日');
assert.equal(instant.toLocaleDateString('zh-CN', { dateStyle: 'long', timeZone: 'UTC' }), '2026年12月27日');
assert.equal(instant.toLocaleDateString('de-DE', { dateStyle: 'long', timeZone: 'UTC' }), '27. Dezember 2026');
assert.equal(instant.toLocaleTimeString('en-US', { timeZone: 'UTC' }), '12:34:56 PM');
assert.equal(instant.toLocaleTimeString('de-DE', { timeZone: 'UTC' }), '12:34:56');
assert.equal(instant.toLocaleString('zh-CN', { timeZone: 'UTC' }), '2026/12/27 12:34:56');
assert.equal(new Date(NaN).toLocaleString('en_US', { timeStyle: 'short' }), 'Invalid Date');
assert.equal(new Date(NaN).toLocaleDateString('en_US', { timeStyle: 'short' }), 'Invalid Date');
assert.equal(new Date(NaN).toLocaleTimeString('en_US', { dateStyle: 'short' }), 'Invalid Date');
assert.throws(() => Date.prototype.toLocaleString.call({}), TypeError);
assert.throws(() => instant.toLocaleDateString('en-US', { timeStyle: 'short' }), TypeError);
assert.throws(() => instant.toLocaleTimeString('en-US', { dateStyle: 'short' }), TypeError);
assert.throws(() => instant.toLocaleDateString('en-US', null), TypeError);

// String.prototype.localeCompare.
assert.equal(Math.sign('file2'.localeCompare('file10', 'en', { numeric: true })), -1);
assert.equal('a'.localeCompare('A', 'en', { sensitivity: 'base' }), 0);
assert.equal('undefined'.localeCompare(), 0);
assert.throws(() => String.prototype.localeCompare.call(null, 'a'), TypeError);
assert.throws(() => String.prototype.localeCompare.call(undefined, 'a'), TypeError);

// Array.prototype.toLocaleString & %TypedArray%.prototype.toLocaleString.
assert.equal([1234.5].toLocaleString('de-DE'), '1.234,5');
assert.equal([1234.5, null, undefined, 6789].toLocaleString('de-DE'), '1.234,5,,,6.789');
const circular = [1234.5];
circular.push(circular);
assert.equal(circular.toLocaleString('de-DE'), '1.234,5,');
assert.equal(new Float64Array([1234.5, 6789.1]).toLocaleString('de-DE'), '1.234,5,6.789,1');
assert.equal(new BigInt64Array([1234567n, -8901234n]).toLocaleString('de-DE'), '1.234.567,-8.901.234');
assert.throws(() => TypedArrayProto.toLocaleString.call([1, 2]), TypeError);
";

#[test]
fn list_format_locales_types_styles_and_parts() {
    run_js(LIST_FORMAT_SCRIPT);
}

#[test]
fn honest_supported_locales_and_resolved_options() {
    run_js(HONEST_LOCALE_RESOLUTION_SCRIPT);
}

#[test]
fn ecma402_prototype_methods() {
    run_js(PROTOTYPE_METHODS_SCRIPT);
}
