use std::borrow::Cow;
use std::cell::RefCell;
use std::ffi::c_char;

use rquickjs::qjs;

struct RawContext {
    rt: *mut qjs::JSRuntime,
    ctx: *mut qjs::JSContext,
}

impl RawContext {
    fn new_ctx(rt: *mut qjs::JSRuntime) -> *mut qjs::JSContext {
        // SAFETY: `rt` is a live isolated `JSRuntime`; configure minimal compile-only intrinsics.
        unsafe {
            let ctx = qjs::JS_NewContextRaw(rt);
            if ctx.is_null() {
                return std::ptr::null_mut();
            }
            if qjs::JS_AddIntrinsicEval(ctx) < 0 {
                qjs::JS_FreeContext(ctx);
                return std::ptr::null_mut();
            }
            qjs::JS_AddIntrinsicRegExpCompiler(ctx);
            ctx
        }
    }

    fn new() -> Option<Self> {
        // SAFETY: isolated compile-only QuickJS runtime/context; freed on thread exit.
        unsafe {
            let rt = qjs::JS_NewRuntime();
            if rt.is_null() {
                return None;
            }
            let ctx = Self::new_ctx(rt);
            let guard = Self { rt, ctx };
            if guard.ctx.is_null() {
                return None;
            }
            Some(guard)
        }
    }

    /// Replaces the `JSContext` on the same `JSRuntime` so any `JSModuleDef`
    /// appended to `ctx->loaded_modules` during a `JS_EVAL_TYPE_MODULE` probe
    /// is immediately unlinked and freed rather than accumulating across calls.
    fn reset_context(&mut self) -> bool {
        // SAFETY: `self.rt` is live and uniquely owned here.
        unsafe {
            if !self.ctx.is_null() {
                qjs::JS_FreeContext(self.ctx);
                self.ctx = std::ptr::null_mut();
            }
            self.ctx = Self::new_ctx(self.rt);
            !self.ctx.is_null()
        }
    }
}

impl Drop for RawContext {
    fn drop(&mut self) {
        // SAFETY: `ctx` belongs to `rt` and both are uniquely owned here.
        unsafe {
            if !self.ctx.is_null() {
                qjs::JS_FreeContext(self.ctx);
            }
            if !self.rt.is_null() {
                qjs::JS_FreeRuntime(self.rt);
            }
        }
    }
}

thread_local! {
    /// Cached compile-only `QuickJS` parser context reused across `is_esm_syntax` calls
    /// on the same thread, avoiding `JS_NewRuntime`/`JS_FreeRuntime` per probe.
    static PARSE_CONTEXT: RefCell<Option<RawContext>> = const { RefCell::new(None) };
}

fn contains_keyword(source: &str, keyword: &str) -> bool {
    let bytes = source.as_bytes();
    let is_ident = |b: u8| b.is_ascii_alphanumeric() || b == b'_' || b == b'$';
    let mut start = 0;
    while let Some(offset) = source[start..].find(keyword) {
        let pos = start + offset;
        let end = pos + keyword.len();
        let before_ok = pos == 0 || !is_ident(bytes[pos - 1]);
        let after_ok = end == bytes.len() || !is_ident(bytes[end]);
        if before_ok && after_ok {
            return true;
        }
        start = pos + 1;
    }
    false
}

/// Returns `true` when `source` contains ECMAScript module syntax.
///
/// Probes `QuickJS`'s compile-only parser for `import`/`export` declarations,
/// `import.meta`, or top-level `await`: valid `CommonJS` wrapper syntax returns
/// `false`, and syntax that only parses as a module returns `true`.
#[must_use]
pub fn is_esm_syntax(source: &str) -> bool {
    if !contains_keyword(source, "import")
        && !contains_keyword(source, "export")
        && !contains_keyword(source, "await")
    {
        return false;
    }
    if memchr::memchr(0, source.as_bytes()).is_some() {
        return false;
    }
    let stripped = source
        .strip_prefix("#!")
        .map_or(Cow::Borrowed(source), |rest| {
            Cow::Owned(format!("//{rest}"))
        });
    let mut cjs = String::with_capacity(stripped.len() + 68);
    cjs.push_str("(function (exports, require, module, __filename, __dirname) {");
    cjs.push_str(&stripped);
    cjs.push_str("\n})\0");
    let mut esm = String::with_capacity(stripped.len() + 1);
    esm.push_str(&stripped);
    esm.push('\0');
    let (Ok(cjs_len), Ok(esm_len)) = (
        qjs::size_t::try_from(cjs.len() - 1),
        qjs::size_t::try_from(esm.len() - 1),
    ) else {
        return false;
    };

    PARSE_CONTEXT.with(|cell| {
        let Ok(mut slot) = cell.try_borrow_mut() else {
            return false;
        };
        if slot.is_none() {
            *slot = RawContext::new();
        }
        let Some(guard) = slot.as_mut() else {
            return false;
        };

        // SAFETY: mirrors QuickJS-NG's `JS_DetectModule` with a cached isolated
        // compile-only context; every allocated JSValue/exception is freed and
        // the context is recycled after module compilation so no `JSModuleDef`
        // leaks in `ctx->loaded_modules`.
        let (is_esm, touched_module) = unsafe {
            let filename = c"[esm detect]";
            let cjs_flags =
                (qjs::JS_EVAL_TYPE_GLOBAL | qjs::JS_EVAL_FLAG_COMPILE_ONLY).cast_signed();
            let cjs_val = qjs::JS_Eval(
                guard.ctx,
                cjs.as_ptr().cast::<c_char>(),
                cjs_len,
                filename.as_ptr(),
                cjs_flags,
            );
            let cjs_failed = qjs::JS_IsException(cjs_val);
            qjs::JS_FreeValue(guard.ctx, cjs_val);
            if !cjs_failed {
                return false;
            }
            qjs::JS_FreeValue(guard.ctx, qjs::JS_GetException(guard.ctx));

            let esm_flags =
                (qjs::JS_EVAL_TYPE_MODULE | qjs::JS_EVAL_FLAG_COMPILE_ONLY).cast_signed();
            let esm_val = qjs::JS_Eval(
                guard.ctx,
                esm.as_ptr().cast::<c_char>(),
                esm_len,
                filename.as_ptr(),
                esm_flags,
            );
            let esm_failed = qjs::JS_IsException(esm_val);
            qjs::JS_FreeValue(guard.ctx, esm_val);
            if esm_failed {
                let exc = qjs::JS_GetException(guard.ctx);
                let mut len: qjs::size_t = 0;
                let msg_ptr = qjs::JS_ToCStringLen2(guard.ctx, &raw mut len, exc, false);
                let detected = if msg_ptr.is_null() {
                    if qjs::JS_HasException(guard.ctx) {
                        qjs::JS_FreeValue(guard.ctx, qjs::JS_GetException(guard.ctx));
                    }
                    false
                } else {
                    let matched = usize::try_from(len).is_ok_and(|byte_len| {
                        let bytes = std::slice::from_raw_parts(msg_ptr.cast::<u8>(), byte_len);
                        std::str::from_utf8(bytes)
                            .is_ok_and(|msg| msg.contains("ReferenceError: could not load module"))
                    });
                    qjs::JS_FreeCString(guard.ctx, msg_ptr);
                    matched
                };
                qjs::JS_FreeValue(guard.ctx, exc);
                (detected, true)
            } else {
                (true, true)
            }
        };
        if touched_module && !guard.reset_context() {
            *slot = None;
        }
        is_esm
    })
}

#[cfg(test)]
mod tests {
    use super::is_esm_syntax;

    #[test]
    fn detects_esm_syntax_in_eval_sources() {
        assert!(!is_esm_syntax("const x = require('node:path');"));
        assert!(!is_esm_syntax("import('node:path').then(console.log);"));
        assert!(!is_esm_syntax(
            "(async () => { await Promise.resolve(1); })();"
        ));
        assert!(!is_esm_syntax("const s = \"import x from 'y'\";"));
        assert!(!is_esm_syntax(
            "/* import 'node:fs' */ const r = /export default/;"
        ));
        assert!(!is_esm_syntax("const await = 7; const o = { import: 1 };"));
        assert!(!is_esm_syntax("const x = 1; // trailing comment"));
        assert!(!is_esm_syntax("import {;"));

        assert!(is_esm_syntax(
            "import { parentPort } from 'node:worker_threads';"
        ));
        assert!(is_esm_syntax("export const answer = 42;"));
        assert!(is_esm_syntax("console.log(import.meta.url);"));
        assert!(is_esm_syntax("function f() { return import.meta.url; }"));
        assert!(is_esm_syntax("const value = await Promise.resolve(42);"));
        assert!(is_esm_syntax("for await (const item of [1, 2]) {}"));
        assert!(is_esm_syntax("await import('node:path');"));
        assert!(is_esm_syntax("#!/usr/bin/env node\nimport 'node:fs';"));

        for index in 0..64 {
            assert!(is_esm_syntax(&format!(
                "export const value_{index} = {index};"
            )));
            assert!(!is_esm_syntax(&format!("const value_{index} = {index};")));
        }
    }
}
