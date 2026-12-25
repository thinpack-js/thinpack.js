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
assert.deepEqual(Intl.DisplayNames.supportedLocalesOf(['en', 'fr', 'xx']), ['en', 'fr']);

// #698: Intl.supportedValuesOf(key) per ECMA-402.
{
  const descriptor = Object.getOwnPropertyDescriptor(Intl, 'supportedValuesOf');
  assert.equal(typeof Intl.supportedValuesOf, 'function');
  assert.equal(descriptor.writable, true);
  assert.equal(descriptor.enumerable, false);
  assert.equal(descriptor.configurable, true);
  assert.equal(Intl.supportedValuesOf.name, 'supportedValuesOf');
  assert.equal(Intl.supportedValuesOf.length, 1);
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

  const calendars = Intl.supportedValuesOf('calendar');
  assert.ok(calendars.includes('gregory'));

  const collations = Intl.supportedValuesOf('collation');
  assert.ok(!collations.includes('standard'));
  assert.ok(!collations.includes('search'));
  assert.ok(!collations.includes('default'));

  const currencies = Intl.supportedValuesOf('currency');
  assert.ok(currencies.length >= 160);
  for (const code of ['USD', 'EUR', 'GBP', 'JPY', 'CNY', 'INR']) {
    assert.ok(currencies.includes(code), `missing currency ${code}`);
  }
  assert.ok(!currencies.includes('XXX'));
  for (const code of currencies) {
    assert.match(code, /^[A-Z]{3}$/);
  }

  const numberingSystems = Intl.supportedValuesOf('numberingSystem');
  assert.ok(numberingSystems.includes('latn'));

  const timeZones = Intl.supportedValuesOf('timeZone');
  assert.equal(timeZones.length, 418);
  for (const zone of [
    'Africa/Abidjan',
    'America/New_York',
    'Asia/Calcutta',
    'Asia/Tokyo',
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

  const units = Intl.supportedValuesOf('unit');
  assert.equal(units.length, 45);
  for (const unit of ['acre', 'byte', 'celsius', 'kilometer', 'millisecond', 'percent', 'year']) {
    assert.ok(units.includes(unit), `missing unit ${unit}`);
  }

  // ToString coercion and invalid key handling.
  assert.deepEqual(
    Intl.supportedValuesOf({ toString() { return 'unit'; } }),
    units,
  );
  assert.throws(() => Intl.supportedValuesOf(Symbol('unit')), TypeError);
  for (const bad of [undefined, null, '', 'invalid', 'Calendar', 'timezones', 123]) {
    assert.throws(() => Intl.supportedValuesOf(bad), RangeError);
  }
}
