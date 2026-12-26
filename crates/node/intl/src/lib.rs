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
}
