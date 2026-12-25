'use strict';

// Intl constructors have Node-compatible call/new requirements (fast-levenshtein in
// ESLint calls Intl.Collator(...) directly), and the fallback implementations expose
// the basic format/compare/segment APIs applications use.

const assert = require('node:assert/strict');

const collator = Intl.Collator('en', { sensitivity: 'base' });
assert.equal(typeof collator.compare, 'function');
assert.equal(typeof collator.compare('a', 'b'), 'number');
assert.equal(typeof collator.resolvedOptions, 'function');
assert.ok(Intl.Collator('en', { numeric: true }).compare('2', '10') < 0);
assert.ok(new Intl.Collator('en') instanceof Intl.Collator);

// #624: compare is an accessor returning a cached function bound to the collator.
assert.equal(collator.compare, collator.compare);
assert.equal(collator.compare.name, '');
assert.equal(collator.compare.length, 2);
const { compare } = new Intl.Collator(undefined, { numeric: true, sensitivity: 'base' });
assert.equal(compare('a2', 'a10'), -1);
assert.equal(compare('a', 'b'), -1);
assert.equal(Object.getOwnPropertyDescriptor(Intl.Collator.prototype, 'compare').get instanceof Function, true);
assert.throws(() => Intl.Collator.prototype.compare, TypeError);
assert.throws(() => Object.getOwnPropertyDescriptor(Intl.Collator.prototype, 'compare').get.call({}), TypeError);

const number = Intl.NumberFormat('en');
assert.equal(typeof number.format(42), 'string');
assert.equal(typeof number.formatToParts(42).length, 'number');
assert.ok(new Intl.NumberFormat('en') instanceof Intl.NumberFormat);
const { format: formatNumber } = number;
assert.equal(formatNumber(42), '42');
assert.equal(number.format, number.format);
assert.equal(formatNumber.name, '');
assert.equal(formatNumber.length, 1);

const list = new Intl.ListFormat('en', { style: 'long', type: 'conjunction' });
assert.equal(typeof list.format(['a', 'b', 'c']), 'string');
assert.ok(Array.isArray(list.formatToParts(['a', 'b'])));
assert.throws(() => Intl.ListFormat('en'), TypeError);

const plural = new Intl.PluralRules('en');
assert.equal(typeof plural.select(1), 'string');
assert.throws(() => Intl.PluralRules('en'), TypeError);

const relative = new Intl.RelativeTimeFormat('en');
assert.equal(typeof relative.format(1, 'day'), 'string');
assert.throws(() => Intl.RelativeTimeFormat('en'), TypeError);

const date = Intl.DateTimeFormat();
assert.equal(typeof date.format(new Date(0)), 'string');
assert.ok(Array.isArray(date.formatToParts(new Date(0))));
assert.equal(typeof date.resolvedOptions().locale, 'string');
assert.ok(new Intl.DateTimeFormat() instanceof Intl.DateTimeFormat);
const { format: formatDate } = date;
assert.equal(typeof formatDate(new Date(0)), 'string');
assert.equal(date.format, date.format);
assert.equal(formatDate.name, '');
assert.equal(formatDate.length, 1);

const segments = [...new Intl.Segmenter('en').segment('hi')];
assert.deepEqual(segments.map((entry) => entry.segment), ['h', 'i']);
assert.throws(() => Intl.Segmenter('en'), TypeError);

assert.equal(String(new Intl.Locale('en-US')), 'en-US');
assert.throws(() => Intl.Locale('en-US'), TypeError);

// #623: Intl.DisplayNames supports English names for all required types.
const languageNames = new Intl.DisplayNames(['en'], { type: 'language', fallback: 'none' });
assert.equal(typeof Intl.DisplayNames, 'function');
assert.equal(languageNames.of('en'), 'English');
assert.equal(languageNames.of('fr'), 'French');
assert.equal(languageNames.of('fr-CA'), 'Canadian French');
assert.equal(languageNames.of('en-US'), 'American English');
assert.equal(languageNames.of('xx'), undefined);
assert.equal(languageNames.of('zh-Hans'), 'Simplified Chinese');
assert.throws(() => languageNames.of('en_US'), RangeError);
assert.throws(() => Intl.DisplayNames('en', { type: 'language' }), TypeError);
assert.deepEqual(languageNames.resolvedOptions(), {
  locale: 'en',
  style: 'long',
  type: 'language',
  fallback: 'none',
  languageDisplay: 'dialect',
});
assert.deepEqual(
  new Intl.DisplayNames(['en'], { type: 'language', languageDisplay: 'standard', style: 'short' })
    .resolvedOptions(),
  {
    locale: 'en',
    style: 'short',
    type: 'language',
    fallback: 'code',
    languageDisplay: 'standard',
  },
);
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
assert.equal(new Intl.DisplayNames(['en'], { type: 'currency', fallback: 'none' }).of('ZZZ'), undefined);
assert.equal(new Intl.DisplayNames(['en'], { type: 'calendar' }).of('gregory'), 'Gregorian Calendar');
assert.equal(
  new Intl.DisplayNames(['en'], { type: 'calendar' }).of('islamic-civil'),
  'Hijri Calendar (tabular, civil epoch)',
);
assert.equal(
  new Intl.DisplayNames(['en'], { type: 'dateTimeField' }).of('weekOfYear'),
  'week',
);
assert.equal(
  new Intl.DisplayNames(['en'], { type: 'dateTimeField', style: 'short' }).of('year'),
  'yr.',
);
assert.equal(
  new Intl.DisplayNames(['en'], { type: 'dateTimeField', style: 'narrow' }).of('year'),
  'yr',
);
assert.throws(() => new Intl.DisplayNames(['en'], {}), TypeError);
assert.throws(() => new Intl.DisplayNames(['en'], { type: 'bogus' }), RangeError);
assert.throws(() => new Intl.DisplayNames(['en'], { type: 'language', fallback: 'bogus' }), RangeError);
assert.throws(() => new Intl.DisplayNames(['en'], { type: 'language', style: 'bogus' }), RangeError);
assert.throws(() => new Intl.DisplayNames(['en'], { type: 'language', languageDisplay: 'bogus' }), RangeError);
assert.deepEqual(
  new Intl.DisplayNames(['en'], { type: 'region' }).resolvedOptions(),
  { locale: 'en', style: 'long', type: 'region', fallback: 'code' },
);
assert.deepEqual(Intl.DisplayNames.supportedLocalesOf(['en', 'en-US', 'fr', 'xx']), ['en', 'en-US']);
assert.equal(new Intl.DisplayNames(['fr'], { type: 'language' }).resolvedOptions().locale, 'en-US');

// #698: Intl.supportedValuesOf(key) matches Node.js v26.13.1 (ICU 78.3 / CLDR 48.0).
{
  const descriptor = Object.getOwnPropertyDescriptor(Intl, 'supportedValuesOf');
  assert.equal(typeof Intl.supportedValuesOf, 'function');
  assert.equal(descriptor.writable, true);
  assert.equal(descriptor.enumerable, false);
  assert.equal(descriptor.configurable, true);
  assert.equal(Intl.supportedValuesOf.name, 'supportedValuesOf');
  assert.equal(Intl.supportedValuesOf.length, 1);
  assert.equal(Object.prototype.hasOwnProperty.call(Intl.supportedValuesOf, 'prototype'), false);
  assert.throws(() => new Intl.supportedValuesOf('unit'), TypeError);

  const assertSortedUniqueStrings = (values, label) => {
    assert.ok(Array.isArray(values), `${label} should return an Array`);
    for (let index = 0; index < values.length; index += 1) {
      assert.equal(typeof values[index], 'string', `${label}[${index}] must be a string`);
      if (index > 0) {
        assert.ok(
          values[index - 1] < values[index],
          `${label} not strictly sorted/unique at ${index}: ${values[index - 1]} vs ${values[index]}`,
        );
      }
    }
  };

  for (const key of ['calendar', 'collation', 'currency', 'numberingSystem', 'timeZone', 'unit']) {
    const first = Intl.supportedValuesOf(key);
    assertSortedUniqueStrings(first, key);
    const snapshot = first.slice();
    first.push('__mutated__');
    const second = Intl.supportedValuesOf(key);
    assert.notEqual(first, second);
    assert.deepEqual(second, snapshot);
  }

  const expectedCalendars = [
    'buddhist', 'chinese', 'coptic', 'dangi', 'ethioaa', 'ethiopic',
    'gregory', 'hebrew', 'indian', 'islamic', 'islamic-civil',
    'islamic-rgsa', 'islamic-tbla', 'islamic-umalqura', 'iso8601',
    'japanese', 'persian', 'roc',
  ];
  const calendars = Intl.supportedValuesOf('calendar');
  assert.deepEqual(calendars, expectedCalendars);

  const expectedCollations = [
    'compat', 'dict', 'emoji', 'eor', 'phonebk', 'phonetic',
    'pinyin', 'searchjl', 'stroke', 'trad', 'unihan', 'zhuyin',
  ];
  const collations = Intl.supportedValuesOf('collation');
  assert.deepEqual(collations, expectedCollations);
  assert.ok(!collations.includes('standard'));
  assert.ok(!collations.includes('search'));
  assert.ok(!collations.includes('default'));

  const expectedCurrencies = [
    'AED', 'AFN', 'ALL', 'AMD', 'ANG', 'AOA', 'ARS', 'AUD', 'AWG', 'AZN',
    'BAM', 'BBD', 'BDT', 'BGN', 'BHD', 'BIF', 'BMD', 'BND', 'BOB', 'BRL',
    'BSD', 'BTN', 'BWP', 'BYN', 'BZD', 'CAD', 'CDF', 'CHF', 'CLP', 'CNY',
    'COP', 'CRC', 'CUC', 'CUP', 'CVE', 'CZK', 'DJF', 'DKK', 'DOP', 'DZD',
    'EGP', 'ERN', 'ETB', 'EUR', 'FJD', 'FKP', 'GBP', 'GEL', 'GHS', 'GIP',
    'GMD', 'GNF', 'GTQ', 'GYD', 'HKD', 'HNL', 'HRK', 'HTG', 'HUF', 'IDR',
    'ILS', 'INR', 'IQD', 'IRR', 'ISK', 'JMD', 'JOD', 'JPY', 'KES', 'KGS',
    'KHR', 'KMF', 'KPW', 'KRW', 'KWD', 'KYD', 'KZT', 'LAK', 'LBP', 'LKR',
    'LRD', 'LSL', 'LYD', 'MAD', 'MDL', 'MGA', 'MKD', 'MMK', 'MNT', 'MOP',
    'MRU', 'MUR', 'MVR', 'MWK', 'MXN', 'MYR', 'MZN', 'NAD', 'NGN', 'NIO',
    'NOK', 'NPR', 'NZD', 'OMR', 'PAB', 'PEN', 'PGK', 'PHP', 'PKR', 'PLN',
    'PYG', 'QAR', 'RON', 'RSD', 'RUB', 'RWF', 'SAR', 'SBD', 'SCR', 'SDG',
    'SEK', 'SGD', 'SHP', 'SLE', 'SLL', 'SOS', 'SRD', 'SSP', 'STN', 'SVC',
    'SYP', 'SZL', 'THB', 'TJS', 'TMT', 'TND', 'TOP', 'TRY', 'TTD', 'TWD',
    'TZS', 'UAH', 'UGX', 'USD', 'UYU', 'UZS', 'VES', 'VND', 'VUV', 'WST',
    'XAF', 'XCD', 'XCG', 'XDR', 'XOF', 'XPF', 'XSU', 'YER', 'ZAR', 'ZMW',
    'ZWG', 'ZWL',
  ];
  const currencies = Intl.supportedValuesOf('currency');
  assert.deepEqual(currencies, expectedCurrencies);
  assert.ok(!currencies.includes('XXX'));
  assert.ok(!currencies.includes('ADP'));
  assert.ok(!currencies.includes('DEM'));

  const expectedNumberingSystems = [
    'adlm', 'ahom', 'arab', 'arabext', 'bali', 'beng', 'bhks', 'brah',
    'cakm', 'cham', 'deva', 'diak', 'fullwide', 'gara', 'gong', 'gonm',
    'gujr', 'gukh', 'guru', 'hanidec', 'hmng', 'hmnp', 'java', 'kali',
    'kawi', 'khmr', 'knda', 'krai', 'lana', 'lanatham', 'laoo', 'latn',
    'lepc', 'limb', 'mathbold', 'mathdbl', 'mathmono', 'mathsanb',
    'mathsans', 'mlym', 'modi', 'mong', 'mroo', 'mtei', 'mymr',
    'mymrepka', 'mymrpao', 'mymrshan', 'mymrtlng', 'nagm', 'newa',
    'nkoo', 'olck', 'onao', 'orya', 'osma', 'outlined', 'rohg', 'saur',
    'segment', 'shrd', 'sind', 'sinh', 'sora', 'sund', 'sunu', 'takr',
    'talu', 'tamldec', 'telu', 'thai', 'tibt', 'tirh', 'tnsa', 'tols',
    'vaii', 'wara', 'wcho',
  ];
  const numberingSystems = Intl.supportedValuesOf('numberingSystem');
  assert.deepEqual(numberingSystems, expectedNumberingSystems);

  const timeZones = Intl.supportedValuesOf('timeZone');
  assert.equal(timeZones.length, 418);
  assert.equal(timeZones[0], 'Africa/Abidjan');
  assert.equal(timeZones[timeZones.length - 1], 'Pacific/Wallis');
  for (const zone of [
    'Africa/Abidjan',
    'America/New_York',
    'Asia/Calcutta',
    'Asia/Tokyo',
    'Europe/Dublin',
    'Europe/Kiev',
    'Europe/London',
    'Pacific/Auckland',
  ]) {
    assert.ok(timeZones.includes(zone), `missing timeZone ${zone}`);
    assert.equal(
      new Intl.DateTimeFormat('en-US', { timeZone: zone }).resolvedOptions().timeZone,
      zone,
    );
  }
  assert.ok(!timeZones.includes('UTC'));
  assert.ok(!timeZones.includes('EST5EDT'));
  assert.ok(!timeZones.some((zone) => zone.startsWith('Etc/')));

  const expectedUnits = [
    'acre', 'bit', 'byte', 'celsius', 'centimeter', 'day', 'degree',
    'fahrenheit', 'fluid-ounce', 'foot', 'gallon', 'gigabit', 'gigabyte',
    'gram', 'hectare', 'hour', 'inch', 'kilobit', 'kilobyte', 'kilogram',
    'kilometer', 'liter', 'megabit', 'megabyte', 'meter', 'microsecond',
    'mile', 'mile-scandinavian', 'milliliter', 'millimeter', 'millisecond',
    'minute', 'month', 'nanosecond', 'ounce', 'percent', 'petabyte', 'pound',
    'second', 'stone', 'terabit', 'terabyte', 'week', 'yard', 'year',
  ];
  const units = Intl.supportedValuesOf('unit');
  assert.deepEqual(units, expectedUnits);

  // Passing every supported value into its corresponding constructor succeeds
  // and resolves consistently with Node.js v26.13.1.
  for (const calendar of calendars) {
    assert.equal(
      new Intl.DateTimeFormat('en-US', { calendar, timeZone: 'UTC' }).resolvedOptions().calendar,
      calendar,
    );
  }
  assert.equal(
    new Intl.DateTimeFormat('en-US', { calendar: 'islamicc', timeZone: 'UTC' }).resolvedOptions().calendar,
    'islamic-civil',
  );
  assert.equal(
    new Intl.DateTimeFormat('en-US', { calendar: 'foobar', timeZone: 'UTC' }).resolvedOptions().calendar,
    'gregory',
  );
  assert.throws(
    () => new Intl.DateTimeFormat('en-US', { calendar: 'a' }),
    { name: 'RangeError', message: 'Invalid calendar : a' },
  );

  for (const numberingSystem of numberingSystems) {
    assert.equal(
      new Intl.DateTimeFormat('en-US', { numberingSystem, timeZone: 'UTC' })
        .resolvedOptions().numberingSystem,
      numberingSystem,
    );
    assert.equal(
      new Intl.NumberFormat('en-US', { numberingSystem }).resolvedOptions().numberingSystem,
      numberingSystem,
    );
  }
  assert.throws(
    () => new Intl.DateTimeFormat('en-US', { numberingSystem: 'a' }),
    { name: 'RangeError', message: 'Invalid numberingSystem : a' },
  );
  assert.throws(
    () => new Intl.NumberFormat('en-US', { numberingSystem: 'a' }),
    { name: 'RangeError', message: 'Invalid numberingSystem : a' },
  );

  for (const currency of currencies) {
    assert.equal(
      new Intl.NumberFormat('en-US', { style: 'currency', currency }).resolvedOptions().currency,
      currency,
    );
  }
  assert.equal(
    new Intl.NumberFormat('en-US', { style: 'currency', currency: 'usd' }).resolvedOptions().currency,
    'USD',
  );
  assert.throws(() => new Intl.NumberFormat('en-US', { style: 'currency' }), TypeError);
  assert.throws(() => new Intl.NumberFormat('en-US', { style: 'currency', currency: 'US' }), RangeError);

  for (const unit of units) {
    assert.equal(
      new Intl.NumberFormat('en-US', { style: 'unit', unit }).resolvedOptions().unit,
      unit,
    );
  }
  assert.equal(
    new Intl.NumberFormat('en-US', { style: 'unit', unit: 'kilometer-per-hour' }).resolvedOptions().unit,
    'kilometer-per-hour',
  );
  assert.throws(() => new Intl.NumberFormat('en-US', { style: 'unit' }), TypeError);
  assert.throws(() => new Intl.NumberFormat('en-US', { style: 'unit', unit: 'bogus' }), RangeError);

  for (const collation of collations) {
    const expected = collation === 'emoji' || collation === 'eor' ? collation : 'default';
    assert.equal(
      new Intl.Collator('en-US', { collation }).resolvedOptions().collation,
      expected,
    );
  }
  assert.throws(
    () => new Intl.Collator('en-US', { collation: 'a' }),
    { name: 'RangeError', message: 'Invalid collation : a' },
  );

  // ToString coercion and invalid key handling.
  assert.deepEqual(
    Intl.supportedValuesOf({ toString() { return 'unit'; } }),
    units,
  );
  assert.throws(() => Intl.supportedValuesOf(Symbol('unit')), TypeError);
  for (const bad of [undefined, null, '', 'invalid', 'Calendar', 'timezones', 123]) {
    assert.throws(
      () => Intl.supportedValuesOf(bad),
      { name: 'RangeError', message: `Invalid key : ${String(bad)}` },
    );
  }
}
