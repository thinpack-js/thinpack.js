//! ECMA-402 `Intl` capability for `QuickJS`-NG.
//!
//! Registers the lazy `globalThis.Intl` getter, embedded CLDR/display-name
//! tables, and Jiff-backed IANA time-zone ops only when the `intl` capability
//! is linked.

mod ops;

use std::borrow::Cow;

use thinpack_engine::{Extension, ExtensionFileSource};

#[must_use]
pub fn init() -> Extension {
    const STARTUP: &[ExtensionFileSource] = &[ExtensionFileSource::new_compressed(
        "thinpack:node/intl-globals",
        thinpack_js::js_script!("intl_globals.js"),
    )];
    const BUILTINS: &[ExtensionFileSource] = &[
        ExtensionFileSource::new_compressed(
            "node:thinpack/internal/intl_fallback",
            thinpack_js::js!("intl_fallback.js"),
        ),
        ExtensionFileSource::new_compressed(
            "node:thinpack/internal/intl_cldr",
            thinpack_js::js!("intl_cldr.js"),
        ),
        ExtensionFileSource::new_compressed(
            "node:thinpack/internal/intl_display_names",
            thinpack_js::js!("intl_display_names.js"),
        ),
    ];

    Extension {
        name: "thinpack_node_intl",
        deps: &["thinpack_node_internals"],
        ops: Cow::Borrowed(ops::OPS),
        js_files: Cow::Borrowed(STARTUP),
        lazy_loaded_js_files: Cow::Borrowed(BUILTINS),
        ..Default::default()
    }
}

#[cfg(test)]
mod tests {
    use thinpack_engine::rquickjs::{Context, Runtime};

    #[test]
    fn collator_english_uca_options_and_sorting() {
        let runtime = Runtime::new().expect("create QuickJS runtime");
        let context = Context::full(&runtime).expect("create QuickJS context");
        context.with(|ctx| {
            let source = include_str!("intl_fallback.js");
            let harness = format!(
                r"
                const module = {{ exports: {{}} }};
                {source}
                const assertEq = (a, b, msg) => {{
                  if (a !== b) throw new Error(`${{msg}}: expected ${{JSON.stringify(b)}}, got ${{JSON.stringify(a)}}`);
                }};
                const assertList = (a, b, msg) => assertEq(JSON.stringify(a), JSON.stringify(b), msg);

                const en = new Intl.Collator('en');
                assertEq(Math.sign(en.compare('a', 'B')), -1, 'a < B');
                assertEq(Math.sign(en.compare('A', 'b')), -1, 'A < b');
                assertEq(Math.sign(en.compare('a', 'A')), -1, 'a < A');
                assertEq(Math.sign(en.compare('ö', 'z')), -1, 'ö < z');
                assertEq(Math.sign(en.compare('o', 'ö')), -1, 'o < ö');
                assertEq(Math.sign(en.compare('ö', 'p')), -1, 'ö < p');
                assertEq(en.compare('e\u0301', '\u00e9'), 0, 'canonical NFD/NFC');
                assertEq(Math.sign(en.compare('Cafe', 'café')), -1, 'secondary beats tertiary');
                assertList(
                  ['CAFÉ', 'Café', 'café', 'CAFE', 'Cafe', 'cafe', 'caff'].sort(en.compare),
                  ['cafe', 'Cafe', 'CAFE', 'café', 'Café', 'CAFÉ', 'caff'],
                  'cafe sort',
                );
                assertList(
                  ['Æ', 'æ', 'AE', 'Ae', 'aE', 'ae', 'af'].sort(en.compare),
                  ['ae', 'aE', 'Ae', 'AE', 'æ', 'Æ', 'af'],
                  'ae/æ sort',
                );

                const base = new Intl.Collator('en', {{ sensitivity: 'base' }});
                assertEq(base.compare('a', 'A'), 0, 'base a == A');
                assertEq(base.compare('a', 'á'), 0, 'base a == á');
                assertEq(base.compare('a', 'Á'), 0, 'base a == Á');

                const accent = new Intl.Collator('en', {{ sensitivity: 'accent' }});
                assertEq(accent.compare('a', 'A'), 0, 'accent a == A');
                assertEq(Math.sign(accent.compare('a', 'á')), -1, 'accent a < á');
                assertEq(accent.compare('á', 'Á'), 0, 'accent á == Á');

                const kase = new Intl.Collator('en', {{ sensitivity: 'case' }});
                assertEq(Math.sign(kase.compare('a', 'A')), -1, 'case a < A');
                assertEq(kase.compare('a', 'á'), 0, 'case a == á');
                assertEq(Math.sign(kase.compare('á', 'Á')), -1, 'case á < Á');

                const upper = new Intl.Collator('en', {{ caseFirst: 'upper' }});
                assertEq(Math.sign(upper.compare('a', 'A')), 1, 'upper a > A');
                assertEq(Math.sign(upper.compare('A', 'b')), -1, 'upper A < b');

                const ign = new Intl.Collator('en', {{ ignorePunctuation: true }});
                assertEq(ign.compare('a-b', 'ab'), 0, 'ignorePunctuation hyphen');
                assertEq(ign.compare('hello, world!', 'hello world'), 0, 'ignorePunctuation punct/ws');
                assertEq(Math.sign(ign.compare('a$b', 'ab')), -1, 'ignorePunctuation keeps symbol');

                const num = new Intl.Collator('en', {{ numeric: true }});
                assertEq(Math.sign(num.compare('a2', 'a10')), -1, 'numeric a2 < a10');
                assertEq(num.compare('a02', 'a2'), 0, 'numeric a02 == a2');
                assertEq(Math.sign(num.compare('a02', 'A2')), -1, 'numeric a02 < A2');

                const uext = new Intl.Collator('en-u-kn-true-kf-upper');
                assertEq(uext.resolvedOptions().numeric, true, 'u-kn');
                assertEq(uext.resolvedOptions().caseFirst, 'upper', 'u-kf');
                assertEq(uext.resolvedOptions().locale, 'en-u-kf-upper-kn', 'u-locale');

                for (const bad of [{{ usage: 'bad' }}, {{ sensitivity: 'bad' }}, {{ caseFirst: 'bad' }}]) {{
                  let threw = false;
                  try {{ new Intl.Collator('en', bad); }} catch (e) {{ threw = e instanceof RangeError; }}
                  assertEq(threw, true, 'invalid option RangeError');
                }}
                true
                "
            );
            let ok: bool = ctx
                .eval(harness)
                .unwrap_or_else(|err| panic!("Collator JS test failed: {err:?}"));
            assert!(ok);
        });
    }

    const PROTOTYPE_AND_LOCALE_SCRIPT: &str = r"
        // Zero startup cost: installing globals & checking method metadata must not load fallback.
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
          const d = Object.getOwnPropertyDescriptor(proto, prop);
          assertEq(d.value.name, prop, `${prop} name`);
          assertEq(d.value.length, len, `${prop} length`);
          assertEq(d.writable, true, `${prop} writable`);
          assertEq(d.enumerable, false, `${prop} enumerable`);
          assertEq(d.configurable, true, `${prop} configurable`);
        }
        assertEq(fallbackLoads, 0, 'lazy: intl_fallback not loaded before first call');

        // Number & BigInt prototype toLocaleString + receiver validation.
        assertEq((1234.5).toLocaleString('en-US', { style: 'currency', currency: 'USD' }), '$1,234.50', 'Number USD');
        assertEq(fallbackLoads, 1, 'lazy: intl_fallback loaded on first prototype call');
        assertEq((1234567.89).toLocaleString('de-DE'), '1.234.567,89', 'Number de-DE');
        assertEq(new Number(1234.5).toLocaleString('de-DE'), '1.234,5', 'boxed Number');
        assertEq(12345678901234567890n.toLocaleString('de-DE'), '12.345.678.901.234.567.890', 'BigInt de-DE');
        assertEq((-1234n).toLocaleString('en-US', { style: 'currency', currency: 'USD' }), '-$1,234.00', 'BigInt -USD');
        assertEq(Object(1234n).toLocaleString('de-DE'), '1.234', 'boxed BigInt');
        assertThrows(() => Number.prototype.toLocaleString.call('123'), TypeError, 'Number receiver');
        assertThrows(() => Number.prototype.toLocaleString.call(123n), TypeError, 'Number BigInt receiver');
        assertThrows(() => BigInt.prototype.toLocaleString.call(123), TypeError, 'BigInt receiver');

        // Date prototype toLocale*String + Invalid Date + option conflicts + immutability.
        const d = new Date('2026-12-27T12:34:56Z');
        const frozenOpts = Object.freeze({ timeZone: 'UTC', year: undefined });
        assertEq(d.toLocaleString('en-US', frozenOpts), '12/27/2026, 12:34:56 PM', 'Date toLocaleString en-US');
        assertEq(d.toLocaleDateString('en-US', { timeZone: 'UTC' }), '12/27/2026', 'Date toLocaleDateString en-US');
        assertEq(d.toLocaleTimeString('en-US', { timeZone: 'UTC' }), '12:34:56 PM', 'Date toLocaleTimeString en-US');
        assertEq(d.toLocaleDateString('zh-CN', { weekday: 'long', timeZone: 'UTC' }), '星期日', 'Date zh-CN weekday');
        assertEq(d.toLocaleString('zh-CN', { timeZone: 'UTC' }), '2026/12/27 12:34:56', 'Date zh-CN toLocaleString');
        assertEq(d.toLocaleDateString('de-DE', { dateStyle: 'long', timeZone: 'UTC' }), '27. Dezember 2026', 'Date de-DE long');
        assertEq(d.toLocaleTimeString('de-DE', { timeZone: 'UTC' }), '12:34:56', 'Date de-DE time');
        assertEq(new Date(NaN).toLocaleString('en_US', { timeStyle: 'short' }), 'Invalid Date', 'Invalid Date toLocaleString');
        assertEq(new Date(NaN).toLocaleDateString('en_US', { timeStyle: 'short' }), 'Invalid Date', 'Invalid Date toLocaleDateString');
        assertEq(new Date(NaN).toLocaleTimeString('en_US', { dateStyle: 'short' }), 'Invalid Date', 'Invalid Date toLocaleTimeString');
        assertThrows(() => Date.prototype.toLocaleString.call({}), TypeError, 'Date receiver');
        assertThrows(() => d.toLocaleDateString('en-US', { timeStyle: 'short' }), TypeError, 'toLocaleDateString timeStyle');
        assertThrows(() => d.toLocaleTimeString('en-US', { dateStyle: 'short' }), TypeError, 'toLocaleTimeString dateStyle');
        assertThrows(() => d.toLocaleDateString('en-US', null), TypeError, 'Date null options');

        // String.prototype.localeCompare + receiver checks.
        assertEq(Math.sign('file2'.localeCompare('file10', 'en', { numeric: true })), -1, 'localeCompare numeric');
        assertEq('a'.localeCompare('A', 'en', { sensitivity: 'base' }), 0, 'localeCompare base');
        assertEq('undefined'.localeCompare(), 0, 'localeCompare undefined arg');
        assertThrows(() => String.prototype.localeCompare.call(null, 'a'), TypeError, 'localeCompare null this');
        assertThrows(() => String.prototype.localeCompare.call(undefined, 'a'), TypeError, 'localeCompare undef this');
        assertThrows(() => String.prototype.localeCompare.call(Symbol('a'), 'a'), TypeError, 'localeCompare symbol this');

        // Array & TypedArray toLocaleString (incl. circular array).
        assertEq([1234.5, null, undefined, 6789].toLocaleString('de-DE'), '1.234,5,,,6.789', 'Array de-DE');
        const cyc = [1234.5];
        cyc.push(cyc);
        assertEq(cyc.toLocaleString('de-DE'), '1.234,5,', 'Array circular');
        assertEq(new Float64Array([1234.5, 6789.1]).toLocaleString('de-DE'), '1.234,5,6.789,1', 'Float64Array de-DE');
        assertEq(new BigInt64Array([1234567n, -8901234n]).toLocaleString('de-DE'), '1.234.567,-8.901.234', 'BigInt64Array de-DE');
        assertThrows(() => TypedArrayProto.toLocaleString.call([1, 2]), TypeError, 'TypedArray receiver');

        // Multi-locale Intl.DateTimeFormat across all 13 locales + en-US preservation.
        const dAm = new Date('2026-01-05T09:05:09Z');
        assertJson(
          Intl.DateTimeFormat.supportedLocalesOf(['en-US', 'zh-CN', 'de-DE', 'ja-JP', 'ko-KR', 'nl-NL', 'xx']),
          ['en-US', 'zh-CN', 'de-DE', 'ja-JP', 'ko-KR'],
          'DTF supportedLocalesOf',
        );
        assertEq(new Intl.DateTimeFormat('zh-CN', { timeZone: 'UTC' }).resolvedOptions().locale, 'zh-CN', 'DTF zh-CN locale');
        assertEq(new Intl.DateTimeFormat('nl-NL', { timeZone: 'UTC' }).resolvedOptions().locale, 'en-US', 'DTF fallback locale');

        const dtfCases = [
          ['en-US', '12/27/26', 'December 27, 2026', 'Sunday, December 27, 2026', '12/27/2026', '9:05 AM'],
          ['en-GB', '27/12/2026', '27 December 2026', 'Sunday, 27 December 2026', '27/12/2026', '09:05'],
          ['zh-CN', '2026/12/27', '2026年12月27日', '2026年12月27日星期日', '2026/12/27', '09:05'],
          ['zh-TW', '2026/12/27', '2026年12月27日', '2026年12月27日 星期日', '2026/12/27', '上午9:05'],
          ['zh-HK', '2026/12/27', '2026年12月27日', '2026年12月27日 星期日', '2026/12/27', '上午9:05'],
          ['ja-JP', '2026/12/27', '2026年12月27日', '2026年12月27日日曜日', '2026/12/27', '9:05'],
          ['ko-KR', '26. 12. 27.', '2026년 12월 27일', '2026년 12월 27일 일요일', '2026. 12. 27.', '오전 9:05'],
          ['de-DE', '27.12.26', '27. Dezember 2026', 'Sonntag, 27. Dezember 2026', '27.12.2026', '09:05'],
          ['fr-FR', '27/12/2026', '27 décembre 2026', 'dimanche 27 décembre 2026', '27/12/2026', '09:05'],
          ['es-ES', '27/12/26', '27 de diciembre de 2026', 'domingo, 27 de diciembre de 2026', '27/12/2026', '9:05'],
          ['pt-BR', '27/12/2026', '27 de dezembro de 2026', 'domingo, 27 de dezembro de 2026', '27/12/2026', '09:05'],
          ['it-IT', '27/12/26', '27 dicembre 2026', 'domenica 27 dicembre 2026', '27/12/2026', '09:05'],
          ['ru-RU', '27.12.2026', '27 декабря 2026 г.', 'воскресенье, 27 декабря 2026 г.', '27.12.2026', '09:05'],
        ];
        for (const [loc, dsShort, dsLong, dsFull, defDate, tsShortAm] of dtfCases) {
          assertEq(new Intl.DateTimeFormat(loc, { dateStyle: 'short', timeZone: 'UTC' }).format(d), dsShort, `${loc} short`);
          assertEq(new Intl.DateTimeFormat(loc, { dateStyle: 'long', timeZone: 'UTC' }).format(d), dsLong, `${loc} long`);
          assertEq(new Intl.DateTimeFormat(loc, { dateStyle: 'full', timeZone: 'UTC' }).format(d), dsFull, `${loc} full`);
          assertEq(new Intl.DateTimeFormat(loc, { timeZone: 'UTC' }).format(d), defDate, `${loc} default`);
          assertEq(new Intl.DateTimeFormat(loc, { timeStyle: 'short', timeZone: 'UTC' }).format(dAm), tsShortAm, `${loc} timeStyle short`);
        }
        assertEq(new Intl.DateTimeFormat('zh-CN', { hour: 'numeric', minute: '2-digit', hour12: true, timeZone: 'UTC' }).format(dAm), '上午9:05', 'zh-CN h12');
        assertEq(new Intl.DateTimeFormat('ja-JP', { hour: 'numeric', minute: '2-digit', hour12: true, timeZone: 'UTC' }).format(dAm), '午前9:05', 'ja-JP h12');
        assertEq(new Intl.DateTimeFormat('ru-RU', { month: 'long', timeZone: 'UTC' }).format(d), 'декабрь', 'ru-RU standalone month');
        assertEq(new Intl.DateTimeFormat('zh-CN', { month: 'long', timeZone: 'UTC' }).format(d), '十二月', 'zh-CN standalone month');
        assertEq(new Intl.DateTimeFormat('en-US', { year: 'numeric', month: 'short', day: 'numeric', timeZone: 'UTC' }).formatRange(new Date('2026-01-15T00:00:00Z'), new Date('2026-01-20T00:00:00Z')), 'Jan 15\u2009\u2013\u200920, 2026', 'en-US formatRange');

        // Segmenter UAX #29 Han ideograph word breaks.
        const segW = new Intl.Segmenter('zh-CN', { granularity: 'word' });
        assertJson(
          [...segW.segment('我喜欢编程语言')].map((s) => [s.segment, s.isWordLike]),
          [['我', true], ['喜', true], ['欢', true], ['编', true], ['程', true], ['语', true], ['言', true]],
          'Han word segmentation',
        );
        assertJson(
          [...segW.segment('こんにちは世界')].map((s) => [s.segment, s.isWordLike]),
          [['こんにちは', true], ['世', true], ['界', true]],
          'Hiragana + Han word segmentation',
        );
        true
    ";

    #[test]
    fn ecma402_prototypes_multilocale_dtf_and_han_segmenter() {
        let runtime = Runtime::new().expect("create QuickJS runtime");
        let context = Context::full(&runtime).expect("create QuickJS context");
        context.with(|ctx| {
            let globals_src = include_str!("intl_globals.js");
            let fallback_src = include_str!("intl_fallback.js");
            let cldr_src = include_str!("intl_cldr.js");
            let dn_src = include_str!("intl_display_names.js");

            let harness = format!(
                r"
                'use strict';
                const assertEq = (a, b, msg) => {{
                  if (a !== b) throw new Error(`${{msg}}: expected ${{JSON.stringify(b)}}, got ${{JSON.stringify(a)}}`);
                }};
                const assertJson = (a, b, msg) => assertEq(JSON.stringify(a), JSON.stringify(b), msg);
                const assertThrows = (fn, Ctor, msg) => {{
                  let threw = false;
                  try {{ fn(); }} catch (e) {{
                    if (!(e instanceof Ctor)) throw new Error(`${{msg}}: expected ${{Ctor.name}}, got ${{e}}`);
                    threw = true;
                  }}
                  if (!threw) throw new Error(`${{msg}}: expected ${{Ctor.name}}`);
                }};

                globalThis.__thinpack = {{
                  core: {{
                    ops: {{
                      op_intl_default_time_zone() {{ return 'UTC'; }},
                      op_intl_time_zone_offset(zone) {{
                        if (zone === 'UTC' || zone === 'Etc/GMT' || zone === '+00:00') return 0;
                        if (zone === 'Asia/Tokyo') return (9 * 3600) * 2;
                        const m = /^([+-])(\d{{2}}):(\d{{2}})$/.exec(zone);
                        if (m) {{
                          const s = (m[1] === '-' ? -1 : 1) * (Number(m[2]) * 3600 + Number(m[3]) * 60);
                          return s * 2;
                        }}
                        throw new RangeError(`Invalid time zone specified: ${{zone}}`);
                      }},
                    }},
                  }},
                }};

                let fallbackLoads = 0;
                const modules = {{}};
                const load = (id, fn) => {{
                  if (modules[id] === undefined) {{
                    const mod = {{ exports: {{}} }};
                    fn(mod, globalThis.__thinpack_require__);
                    modules[id] = mod.exports;
                  }}
                  return modules[id];
                }};
                globalThis.require = globalThis.__thinpack_require__ = (id) => {{
                  if (id === 'node:thinpack/internal/intl_fallback') {{
                    fallbackLoads += 1;
                    return load(id, (module, require) => {{ {fallback_src} }});
                  }}
                  if (id === 'node:thinpack/internal/intl_cldr') {{
                    return load(id, (module) => {{ {cldr_src} }});
                  }}
                  if (id === 'node:thinpack/internal/intl_display_names') {{
                    return load(id, (module) => {{ {dn_src} }});
                  }}
                  throw new Error(`Unexpected require: ${{id}}`);
                }};

                {globals_src}
                {PROTOTYPE_AND_LOCALE_SCRIPT}
                "
            );
            let ok: bool = ctx
                .eval(harness)
                .unwrap_or_else(|err| panic!("Intl unit test failed: {err:?}"));
            assert!(ok);
        });
    }
}
