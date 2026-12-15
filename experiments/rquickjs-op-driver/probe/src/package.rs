use std::{path::Path, sync::Arc};

use rquickjs::{
    Array, Ctx, Error, Exception, Module, Object, Result, Value,
    context::EvalOptions,
    function::Func,
    loader::{ImportAttributes, Loader, Resolver},
    module::Declared,
};
use thinpack_resolve::{FileSystem, Format, format_of, resolve, resolve_import};
use thinpack_vfs::{ROOT, Vfs};
use url::Url;

#[derive(Clone)]
pub(crate) struct PackageModules(pub Arc<Vfs>);

use crate::builtin_sources;

fn builtin(name: &str) -> Option<String> {
    let specifier = if name.starts_with("node:") {
        name.to_owned()
    } else {
        format!("node:{name}")
    };
    builtin_sources::find(&specifier)
        .is_some()
        .then_some(specifier)
}

impl Resolver for PackageModules {
    fn resolve<'js>(
        &mut self,
        _ctx: &Ctx<'js>,
        base: &str,
        name: &str,
        _attributes: Option<ImportAttributes<'js>>,
    ) -> Result<String> {
        if let Some(name) = builtin(name) {
            return Ok(name);
        }
        if Path::new(name).starts_with(ROOT)
            && FileSystem::is_file(self.0.as_ref(), Path::new(name))
        {
            return Ok(name.to_owned());
        }
        let file = Url::parse(base)
            .ok()
            .and_then(|url| url.to_file_path().ok());
        let parent = file.as_deref().unwrap_or_else(|| Path::new(base));
        let resolved = resolve_import(name, parent, self.0.as_ref())
            .map_err(|err| Error::new_resolving_message(base, name, err.to_string()))?;
        Ok(resolved.path.to_string_lossy().into_owned())
    }
}

impl Loader for PackageModules {
    fn load<'js>(
        &mut self,
        ctx: &Ctx<'js>,
        name: &str,
        _attributes: Option<ImportAttributes<'js>>,
    ) -> Result<Module<'js, Declared>> {
        if builtin_sources::find(name).is_some() {
            let exports: rquickjs::Function = ctx.globals().get("__thinpack_builtin_exports__")?;
            let names: String = exports.call((name,))?;
            let names = names.split('\0').map(str::to_owned).collect();
            let id = crate::js_literal::js_string_literal(name);
            let mut facade =
                format!("const __exports__ = globalThis.__thinpack_require__({id});\n");
            crate::named_exports::append_named_exports(&mut facade, &names);
            return Module::declare(ctx.clone(), name, facade);
        }
        let source = FileSystem::read(self.0.as_ref(), Path::new(name))
            .map_err(|err| Error::new_loading_message(name, err.to_string()))?;
        let url = Url::from_file_path(name).map_err(|()| Error::new_loading(name))?;
        let format = format_of(Path::new(name), self.0.as_ref())
            .map_err(|err| Error::new_loading_message(name, err.to_string()))?;
        let source = match format {
            Format::Esm => source,
            Format::CommonJs => {
                let source = String::from_utf8(source)
                    .map_err(|err| Error::new_loading_message(name, err.to_string()))?;
                let names = thinpack_cjs_lexer::analyze(&source).exports;
                let id = crate::js_literal::js_string_literal(name);
                let specifier = crate::js_literal::js_string_literal(url.as_str());
                let mut facade = format!(
                    "const __exports__ = globalThis.__thinpack_require_resolved__({id}, {specifier});\n"
                );
                crate::named_exports::append_named_exports(&mut facade, &names);
                facade.into_bytes()
            }
            Format::Json => {
                return Err(Error::new_loading_message(
                    name,
                    "JSON import is outside this probe",
                ));
            }
        };
        let module = Module::declare(ctx.clone(), name, source)?;
        module.meta()?.set("url", url.as_str())?;
        Ok(module)
    }
}

impl PackageModules {
    pub(crate) fn install(&self, ctx: &Ctx<'_>) -> Result<()> {
        let core: Object = ctx.eval("__thinpack")?;
        let ops: Object = core.get("ops")?;
        ops.set("op_builtin_modules", Func::from(builtin_sources::names))?;
        ops.set(
            "op_module_global_paths",
            Func::from(|| module_global_paths().join("\0")),
        )?;
        ops.set("op_loader_is_packed", Func::from(|| true))?;
        let files = self.0.clone();
        ops.set(
            "op_require_target",
            Func::from(move |name: String, parent: String| {
                if let Some(name) = builtin(&name) {
                    return format!("b\0{name}\0{name}\0");
                }
                match resolve(&name, Path::new(&parent), files.as_ref()) {
                    Ok(target) => {
                        let kind = match target.format {
                            Format::CommonJs => 'f',
                            Format::Json => 'j',
                            Format::Esm => 'm',
                        };
                        let url =
                            Url::from_file_path(&target.path).expect("absolute resolved path");
                        format!("{kind}\0{}\0{url}\0", target.path.display())
                    }
                    Err(thinpack_resolve::Error::NotFound) => "e\0MODULE_NOT_FOUND\0\0".to_owned(),
                    Err(err) => format!("e\0ERR_INTERNAL_LOADER\0{err}\0"),
                }
            }),
        )?;
        let files = self.0.clone();
        ops.set(
            "op_require_source",
            Func::from(move |ctx: Ctx<'_>, url: String, json: bool| {
                if let Some(compressed) = builtin_sources::find(&url) {
                    return builtin_sources::decode(compressed)
                        .map_err(|err| Exception::throw_message(&ctx, &err.to_string()));
                }
                let path = Url::parse(&url)
                    .ok()
                    .and_then(|url| url.to_file_path().ok())
                    .ok_or_else(|| Exception::throw_type(&ctx, "expected packed file URL"))?;
                let bytes = FileSystem::read(files.as_ref(), &path)
                    .map_err(|err| Exception::throw_message(&ctx, &err.to_string()))?;
                let source = String::from_utf8(bytes)
                    .map_err(|err| Exception::throw_message(&ctx, &err.to_string()))?;
                Ok::<_, Error>(match source.strip_prefix("#!") {
                    Some(rest) if !json => format!("//{rest}"),
                    _ => source,
                })
            }),
        )?;
        ops.set("op_require_esm", Func::from(require_esm))?;
        let files = self.0.clone();
        ops.set(
            "op_require_resolve",
            Func::from(move |ctx: Ctx<'_>, name: String, parent: String| {
                if builtin(&name).is_some() {
                    return Ok(name);
                }
                resolve(&name, Path::new(&parent), files.as_ref())
                    .map(|target| target.path.to_string_lossy().into_owned())
                    .map_err(|err| match err {
                        thinpack_resolve::Error::NotFound => require_error(
                            &ctx,
                            "MODULE_NOT_FOUND",
                            &format!("Cannot find module '{name}'"),
                        ),
                        other => require_error(&ctx, "ERR_INTERNAL_LOADER", &other.to_string()),
                    })
            }),
        )?;
        ops.set("op_module_file_url", Func::from(module_file_url))?;
        core.set("evalContext", Func::from(eval_context))?;
        ctx.eval::<(), _>(include_str!("commonjs.js"))
    }
}

fn require_error(ctx: &Ctx<'_>, code: &str, message: &str) -> Error {
    let Ok(error) = Exception::from_message(ctx.clone(), message) else {
        return Error::Exception;
    };
    if let Err(error) = error.as_object().set("code", code) {
        return error;
    }
    ctx.throw(error.into_value())
}

fn require_esm<'js>(ctx: Ctx<'js>, url: String) -> Result<Value<'js>> {
    let path = Url::parse(&url)
        .ok()
        .and_then(|url| url.to_file_path().ok())
        .map_or(url, |path| path.to_string_lossy().into_owned());
    let promise = Module::import(&ctx, path)?;
    match promise.finish::<Value<'js>>() {
        Ok(value) => Ok(value),
        Err(Error::WouldBlock) => Err(Exception::throw_message(
            &ctx,
            "ERR_REQUIRE_ASYNC_MODULE\0top-level await",
        )),
        Err(err) => Err(err),
    }
}

fn module_file_url(id: String) -> String {
    if builtin_sources::find(&id).is_some() {
        return id;
    }
    Url::from_file_path(Path::new(&id)).map_or(id, |url| url.to_string())
}

fn eval_context<'js>(ctx: Ctx<'js>, code: String, url: String) -> Result<Array<'js>> {
    let mut options = EvalOptions::default();
    options.strict = false;
    options.filename = Some(url);
    let reply = Array::new(ctx.clone())?;
    match ctx.eval_with_options::<Value<'js>, _>(code, options) {
        Ok(value) => {
            reply.set(0, value)?;
            reply.set(1, Value::new_null(ctx))?;
        }
        Err(Error::Exception) => {
            let thrown = ctx.catch();
            let detail = Object::new(ctx.clone())?;
            detail.set("isCompileError", true)?;
            detail.set("thrown", thrown)?;
            reply.set(0, Value::new_undefined(ctx))?;
            reply.set(1, detail)?;
        }
        Err(err) => return Err(err),
    }
    Ok(reply)
}

fn module_global_paths() -> Vec<String> {
    let mut paths = Vec::new();
    if let Some(value) = std::env::var_os("NODE_PATH") {
        let delimiter = if cfg!(windows) { ';' } else { ':' };
        paths.extend(
            value
                .to_string_lossy()
                .split(delimiter)
                .filter(|entry| !entry.is_empty())
                .map(str::to_owned),
        );
    }
    let home_name = if cfg!(windows) { "USERPROFILE" } else { "HOME" };
    if let Some(home) = std::env::var_os(home_name).filter(|value| !value.is_empty()) {
        let home = std::path::absolute(Path::new(&home)).unwrap_or_else(|_| home.into());
        paths.push(home.join(".node_modules").to_string_lossy().into_owned());
        paths.push(home.join(".node_libraries").to_string_lossy().into_owned());
    }
    if let Ok(executable) = std::env::current_exe() {
        // `$PREFIX/bin/node` on Unix and `$PREFIX\node.exe` on Windows.
        let prefix = if cfg!(windows) {
            executable.parent()
        } else {
            executable.parent().and_then(Path::parent)
        };
        if let Some(prefix) = prefix {
            paths.push(
                prefix
                    .join("lib")
                    .join("node")
                    .to_string_lossy()
                    .into_owned(),
            );
        }
    }
    paths
}
