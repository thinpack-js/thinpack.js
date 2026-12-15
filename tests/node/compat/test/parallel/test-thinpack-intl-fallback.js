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

const number = Intl.NumberFormat('en');
assert.equal(typeof number.format(42), 'string');
assert.equal(typeof number.formatToParts(42).length, 'number');
assert.ok(new Intl.NumberFormat('en') instanceof Intl.NumberFormat);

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

const segments = [...new Intl.Segmenter('en').segment('hi')];
assert.deepEqual(segments.map((entry) => entry.segment), ['h', 'i']);
assert.throws(() => Intl.Segmenter('en'), TypeError);

assert.equal(String(new Intl.Locale('en-US')), 'en-US');
assert.throws(() => Intl.Locale('en-US'), TypeError);
