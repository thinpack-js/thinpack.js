use std::borrow::Cow;
use std::path::{Path, PathBuf};
use std::ptr::NonNull;

use rquickjs::{Coerced, Ctx, Function, Value, qjs};
use url::Url;

use super::{JsModuleHost, RegisteredModules, throw_module_error};
use crate::{file_url_from_path, path_from_file_url as file_url_path};

pub(super) fn populate_import_meta<'js>(
    ctx: &Ctx<'js>,
    name: &str,
    ptr: NonNull<qjs::JSModuleDef>,
    registered: &RegisteredModules,
) -> rquickjs::Result<()> {
    // SAFETY: `ctx` and `ptr` are live in the same context; `JS_GetImportMeta`
    // returns the module's lazily-created import.meta object as an owned value.
    let value = unsafe { qjs::JS_GetImportMeta(ctx.as_raw().as_ptr(), ptr.as_ptr()) };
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
    if let Ok(url) = Url::parse(name)
        && url.scheme() == "file"
        && let Some(path) = file_url_path(&url)
    {
        if let Some(text) = path.to_str() {
            meta.set("filename", text)?;
        }
        if let Some(parent) = path.parent().and_then(std::path::Path::to_str) {
            meta.set("dirname", parent)?;
        }
    }
    let base = name.to_owned();
    let resolver = registered.clone();
    let resolve = Function::new(
        ctx.clone(),
        move |ctx: Ctx<'js>, specifier: Coerced<String>| -> rquickjs::Result<String> {
            resolve_import_meta_specifier(&ctx, &resolver, &base, &specifier)
        },
    )?;
    meta.set("resolve", resolve)?;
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
