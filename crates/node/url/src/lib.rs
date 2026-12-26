mod ops;

use std::borrow::Cow;

use thinpack_engine::{Extension, ExtensionFileSource};

use crate::ops::OPS;

#[must_use]
pub fn init() -> Extension {
    const STARTUP: &[ExtensionFileSource] = &[ExtensionFileSource::new_compressed(
        "thinpack:node/url-globals",
        thinpack_js::js_script!("url_globals.js"),
    )];
    const BUILTINS: &[ExtensionFileSource] = &[
        ExtensionFileSource::new_compressed(
            "node:thinpack/internal/url_impl",
            thinpack_js::js!("whatwg_url.js"),
        ),
        ExtensionFileSource::new_compressed("node:url", thinpack_js::js!("node-url.js")),
        ExtensionFileSource::new_compressed(
            "node:thinpack/internal/url_binding",
            thinpack_js::js!("url_binding.js"),
        ),
        ExtensionFileSource::new_compressed(
            "node:thinpack/internal/binding/url_pattern",
            thinpack_js::js!("url_pattern.js"),
        ),
        ExtensionFileSource::new_compressed(
            "node:thinpack/internal/binding/encoding_binding",
            thinpack_js::js!("encoding_binding.js"),
        ),
    ];

    Extension {
        name: "thinpack_node_url",
        deps: &["thinpack_node_internals"],
        ops: Cow::Borrowed(OPS),
        js_files: Cow::Borrowed(STARTUP),
        lazy_loaded_js_files: Cow::Borrowed(BUILTINS),
        ..Default::default()
    }
}

#[cfg(test)]
mod tests {
    use thinpack_engine::rquickjs::{Context, Runtime};

    #[test]
    fn url_pattern_matching_groups_and_global_exposure() {
        let runtime = Runtime::new().expect("create QuickJS runtime");
        let context = Context::full(&runtime).expect("create QuickJS context");
        context.with(|ctx| {
            let pattern_src = include_str!("url_pattern.js");
            let globals_src = include_str!("url_globals.js");
            let harness = format!(
                r"
                class MiniURL {{
                  constructor(input, base) {{
                    const raw = String(input);
                    let href = raw;
                    if (base !== undefined && !/^[a-zA-Z][a-zA-Z0-9+.-]*:/.test(raw)) {{
                      const b = new MiniURL(base);
                      if (raw.startsWith('/')) href = `${{b.protocol}}//${{b.host}}${{raw}}`;
                      else {{
                        const dir = b.pathname.replace(/[^/]*$/, '');
                        href = `${{b.protocol}}//${{b.host}}${{dir}}${{raw}}`;
                      }}
                    }}
                    const m = /^([a-zA-Z][a-zA-Z0-9+.-]*):(?:\/\/(?:([^:@/?#]*)(?::([^@/?#]*))?@)?(\[[^\]]+\]|[^:/?#]*)(?::(\d*))?)?([^?#]*)(?:\?([^#]*))?(?:#(.*))?$/.exec(href);
                    if (!m) throw new TypeError('Invalid URL: ' + raw);
                    this.protocol = m[1].toLowerCase() + ':';
                    this.username = m[2] ?? '';
                    this.password = m[3] ?? '';
                    this.hostname = (m[4] ?? '').toLowerCase();
                    const defPort = this.protocol === 'https:' ? '443' : this.protocol === 'http:' ? '80' : '';
                    this.port = m[5] && m[5] !== defPort ? m[5] : '';
                    this.host = this.port ? `${{this.hostname}}:${{this.port}}` : this.hostname;
                    this.pathname = m[6] || (this.hostname ? '/' : '');
                    this.search = m[7] ? '?' + m[7] : '';
                    this.hash = m[8] ? '#' + m[8] : '';
                    this.href = `${{this.protocol}}//${{this.host}}${{this.pathname}}${{this.search}}${{this.hash}}`;
                  }}
                }}
                const makeErr = (code, Base = TypeError) => class extends Base {{
                  constructor(...a) {{ super(a.join(' ')); this.code = code; }}
                }};
                const errorsMod = {{
                  codes: {{
                    ERR_CONSTRUCT_CALL_REQUIRED: makeErr('ERR_CONSTRUCT_CALL_REQUIRED'),
                    ERR_INVALID_ARG_TYPE: makeErr('ERR_INVALID_ARG_TYPE'),
                    ERR_INVALID_URL_PATTERN: makeErr('ERR_INVALID_URL_PATTERN'),
                    ERR_OPERATION_FAILED: makeErr('ERR_OPERATION_FAILED'),
                  }},
                }};
                globalThis.__thinpack_url = {{ URL: MiniURL, URLSearchParams: class {{}} }};
                let patternMod;
                globalThis.require = (id) => {{
                  if (id === 'node:thinpack/internal/errors') return errorsMod;
                  if (id === 'node:thinpack/internal/url_impl') {{
                    return {{
                      URL: MiniURL,
                      URLSearchParams: globalThis.__thinpack_url.URLSearchParams,
                      get URLPattern() {{ return patternMod.URLPattern; }},
                    }};
                  }}
                  if (id === 'node:thinpack/internal/binding/url_pattern') return patternMod;
                  throw new Error('unexpected require: ' + id);
                }};
                globalThis.__thinpack_require__ = globalThis.require;
                {{
                  const module = {{ exports: {{}} }};
                  {pattern_src}
                  patternMod = module.exports;
                }}
                {globals_src}

                const assertEq = (a, b, msg) => {{
                  if (a !== b) throw new Error(`${{msg}}: expected ${{JSON.stringify(b)}}, got ${{JSON.stringify(a)}}`);
                }};

                assertEq(typeof globalThis.URLPattern, 'function', 'globalThis.URLPattern defined');
                assertEq(globalThis.URLPattern, patternMod.URLPattern, 'global identity matches binding');

                const p = new URLPattern('/users/:id(\\d+)/posts/:slug?', 'https://example.com');
                assertEq(p.hasRegExpGroups, true, 'hasRegExpGroups');
                assertEq(p.protocol, 'https', 'protocol');
                assertEq(p.hostname, 'example.com', 'hostname');
                assertEq(p.test('https://example.com/users/42/posts/hi'), true, 'test match');
                assertEq(p.test('https://example.com/users/42/posts'), true, 'test optional');
                assertEq(p.test('https://example.com/users/abc/posts'), false, 'test regex mismatch');
                const m = p.exec('https://example.com/users/42/posts/hi');
                assertEq(m.pathname.groups.id, '42', 'group id');
                assertEq(m.pathname.groups.slug, 'hi', 'group slug');
                const m2 = p.exec('https://example.com/users/42/posts');
                assertEq(m2.pathname.groups.slug, undefined, 'optional group undefined');

                const wild = new URLPattern({{ pathname: '/assets/*.(png|jpg)' }}, {{ ignoreCase: true }});
                assertEq(wild.test({{ pathname: '/ASSETS/a/b.PNG' }}), true, 'ignoreCase wildcard');
                assertEq(wild.test({{ pathname: '/assets/a/b.gif' }}), false, 'wildcard reject');
                true
                "
            );
            let ok: bool = ctx
                .eval(harness)
                .unwrap_or_else(|err| panic!("URLPattern JS unit test failed: {err:?}"));
            assert!(ok);
        });
    }
}
