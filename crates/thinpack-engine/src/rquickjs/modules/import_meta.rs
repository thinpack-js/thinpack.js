use std::borrow::Cow;
use std::ffi::c_int;
use std::path::{Path, PathBuf};
use std::ptr::NonNull;

use rquickjs::function::This;
use rquickjs::{Coerced, Ctx, Function, Object, Persistent, Value, qjs};
use url::Url;

use super::{JsModuleHost, RegisteredModules, throw_module_error};
use crate::{file_url_from_path, path_from_file_url as file_url_path};

fn get_or_init_resolve_accessors<'js>(
    ctx: &Ctx<'js>,
    registered: &RegisteredModules,
) -> rquickjs::Result<(Function<'js>, Function<'js>)> {
    if let Some((getter, setter)) = registered
        .modules
        .borrow()
        .import_meta_resolve_accessors
        .clone()
    {
        return Ok((getter.restore(ctx)?, setter.restore(ctx)?));
    }
    let resolver = registered.clone();
    let getter = Function::new(
        ctx.clone(),
        move |call_ctx: Ctx<'js>,
              This(meta): This<Object<'js>>|
              -> rquickjs::Result<Function<'js>> {
            let base: String = meta.get("url")?;
            let resolver = resolver.clone();
            let resolve = Function::new(
                call_ctx.clone(),
                move |ctx: Ctx<'js>, specifier: Coerced<String>| -> rquickjs::Result<String> {
                    resolve_import_meta_specifier(&ctx, &resolver, &base, &specifier)
                },
            )?;
            let ctx_ptr = call_ctx.as_raw().as_ptr();
            // Cache the bound resolve function as a regular own data property so
            // subsequent reads and destructured `const { resolve } = import.meta`
            // pay zero getter overhead.
            // SAFETY: `ctx_ptr`, `meta`, and `resolve` are live in `call_ctx`;
            // `JS_DefinePropertyValueStr` consumes the duplicated value.
            unsafe {
                let dup = qjs::JS_DupValue(ctx_ptr, resolve.as_value().as_raw());
                let flags = c_int::try_from(qjs::JS_PROP_C_W_E).unwrap_or(0);
                if qjs::JS_DefinePropertyValueStr(
                    ctx_ptr,
                    meta.as_raw(),
                    c"resolve".as_ptr(),
                    dup,
                    flags,
                ) < 0
                {
                    return Err(rquickjs::Error::Exception);
                }
            }
            Ok(resolve)
        },
    )?;
    let setter = Function::new(
        ctx.clone(),
        move |call_ctx: Ctx<'js>,
              This(meta): This<Object<'js>>,
              value: Value<'js>|
              -> rquickjs::Result<()> {
            let ctx_ptr = call_ctx.as_raw().as_ptr();
            // SAFETY: `ctx_ptr`, `meta`, and `value` are live in `call_ctx`;
            // `JS_DefinePropertyValueStr` consumes the duplicated value.
            // Pass `JS_PROP_THROW` so assigning `import.meta.resolve` on a
            // frozen/non-configurable `import.meta` throws `TypeError` in strict mode.
            unsafe {
                let dup = qjs::JS_DupValue(ctx_ptr, value.as_raw());
                let flags = c_int::try_from(qjs::JS_PROP_C_W_E | qjs::JS_PROP_THROW).unwrap_or(0);
                if qjs::JS_DefinePropertyValueStr(
                    ctx_ptr,
                    meta.as_raw(),
                    c"resolve".as_ptr(),
                    dup,
                    flags,
                ) < 0
                {
                    return Err(rquickjs::Error::Exception);
                }
            }
            Ok(())
        },
    )?;
    registered
        .modules
        .borrow_mut()
        .import_meta_resolve_accessors = Some((
        Persistent::save(ctx, getter.clone()),
        Persistent::save(ctx, setter.clone()),
    ));
    Ok((getter, setter))
}

pub(super) fn populate_import_meta(
    ctx: &Ctx<'_>,
    name: &str,
    ptr: NonNull<qjs::JSModuleDef>,
    registered: &RegisteredModules,
) -> rquickjs::Result<()> {
    let ctx_ptr = ctx.as_raw().as_ptr();
    // SAFETY: `ctx` and `ptr` are live in the same context; `JS_GetImportMeta`
    // returns the module's lazily-created import.meta object as an owned value.
    let value = unsafe { qjs::JS_GetImportMeta(ctx_ptr, ptr.as_ptr()) };
    // SAFETY: `JS_VALUE_GET_NORM_TAG` only reads the tag of the returned value.
    if unsafe { qjs::JS_VALUE_GET_NORM_TAG(value) } == qjs::JS_TAG_EXCEPTION {
        return Err(rquickjs::Error::Exception);
    }
    // SAFETY: the returned value is owned and belongs to `ctx`.
    let value = unsafe { Value::from_raw(ctx.clone(), value) };
    let Some(meta) = value.into_object() else {
        return Ok(());
    };
    let is_main = registered.modules.borrow().main_module.as_deref() == Some(name);
    meta.set("main", is_main)?;
    meta.set("url", name)?;
    if name.starts_with("file://")
        && let Ok(url) = Url::parse(name)
        && let Some(path) = file_url_path(&url)
    {
        if let Some(text) = path.to_str() {
            meta.set("filename", text)?;
        }
        if let Some(parent) = path.parent().and_then(std::path::Path::to_str) {
            meta.set("dirname", parent)?;
        }
    }
    let (getter, setter) = get_or_init_resolve_accessors(ctx, registered)?;
    // SAFETY: `ctx_ptr`, `meta`, `getter`, and `setter` are live in `ctx`.
    // `JS_DefinePropertyGetSet` consumes the duplicated getter and setter references.
    unsafe {
        let atom = qjs::JS_NewAtom(ctx_ptr, c"resolve".as_ptr());
        if atom == qjs::JS_ATOM_NULL {
            return Err(rquickjs::Error::Exception);
        }
        let get_raw = qjs::JS_DupValue(ctx_ptr, getter.as_value().as_raw());
        let set_raw = qjs::JS_DupValue(ctx_ptr, setter.as_value().as_raw());
        let flags =
            c_int::try_from(qjs::JS_PROP_CONFIGURABLE | qjs::JS_PROP_ENUMERABLE).unwrap_or(0);
        let rc =
            qjs::JS_DefinePropertyGetSet(ctx_ptr, meta.as_raw(), atom, get_raw, set_raw, flags);
        qjs::JS_FreeAtom(ctx_ptr, atom);
        if rc < 0 {
            return Err(rquickjs::Error::Exception);
        }
    }
    Ok(())
}

fn resolve_import_meta_specifier(
    ctx: &Ctx<'_>,
    registered: &RegisteredModules,
    base: &str,
    specifier: &str,
) -> rquickjs::Result<String> {
    if let Ok(url) = Url::parse(specifier) {
        return Ok(url.to_string());
    }
    let is_path = matches!(specifier, "." | "..")
        || specifier.starts_with("./")
        || specifier.starts_with("../")
        || specifier.starts_with('/');
    if is_path {
        if let Ok(base) = Url::parse(base)
            && let Ok(url) = base.join(specifier)
        {
            return Ok(url.to_string());
        }
        return Ok(specifier.to_owned());
    }
    let Some(loader) = registered.host_loader() else {
        return Ok(specifier.to_owned());
    };
    let _guard = registered
        .host_guard()
        .map_err(|error| throw_module_error(ctx, &error))?;
    let host = JsModuleHost::new(ctx);
    let resolved = loader
        .resolve(specifier, base, &host)
        .map_err(|error| throw_module_error(ctx, &error))?;
    Ok(resolved.specifier)
}

/// Converts a `CommonJS` script filename into the file URL the ESM loader uses as
/// its referrer, matching Node's loader boundary. ES module names are already
/// URLs; eval scripts resolve relative to the cwd.
pub(super) fn script_referrer_url(referrer: &str) -> Cow<'_, str> {
    let path = if referrer == "[eval]" || referrer == "[worker eval]" {
        let Ok(cwd) = std::env::current_dir() else {
            return Cow::Borrowed(referrer);
        };
        cwd.join(referrer)
    } else if referrer.starts_with('/') || Path::new(referrer).is_absolute() {
        PathBuf::from(referrer)
    } else {
        return Cow::Borrowed(referrer);
    };
    file_url_from_path(&path).map_or_else(
        || Cow::Borrowed(referrer),
        |url| Cow::Owned(url.to_string()),
    )
}

fn is_relative_specifier(specifier: &str) -> bool {
    matches!(specifier, "." | "..") || specifier.starts_with("./") || specifier.starts_with("../")
}

pub(super) fn resolve_specifier(base: &str, name: &str) -> Option<String> {
    let joined = if is_relative_specifier(name) {
        match base.rsplit_once('/') {
            Some((directory, _)) if !directory.is_empty() => format!("{directory}/{name}"),
            _ => name.to_owned(),
        }
    } else {
        name.to_owned()
    };
    normalize_specifier(&joined)
}

fn normalize_specifier(path: &str) -> Option<String> {
    let (scheme, path) = match path.split_once("://") {
        Some((scheme, rest))
            if scheme
                .chars()
                .next()
                .is_some_and(|c| c.is_ascii_alphabetic())
                && scheme
                    .chars()
                    .all(|c| c.is_ascii_alphanumeric() || matches!(c, '+' | '-' | '.')) =>
        {
            (Some(scheme), rest)
        }
        _ => (None, path),
    };
    let absolute = path.starts_with('/');
    let mut segments = Vec::new();
    for segment in path.split('/') {
        match segment {
            "" | "." => {}
            ".." => {
                segments.pop()?;
            }
            segment => segments.push(segment),
        }
    }
    let joined = segments.join("/");
    if let Some(scheme) = scheme {
        let slash = if absolute { "/" } else { "" };
        return Some(format!("{scheme}://{slash}{joined}"));
    }
    if absolute {
        return Some(format!("/{joined}"));
    }
    Some(if joined.is_empty() {
        ".".to_owned()
    } else {
        joined
    })
}
