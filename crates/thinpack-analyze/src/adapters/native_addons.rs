//! Tier-A native addon loader adapters (`node-gyp-build`, `node-pre-gyp`,
//! `bindings`, and `require-addon`).
//!
//! Each adapter requires a proven import/require of the standard loader
//! package before selecting the single target-compatible `.node` binary.

use std::path::{Path, PathBuf};

use oxc_ast::ast::{CallExpression, Expression};
use thinpack_resolve::{FileSystem, Resolver};

use super::prebuild;
use crate::cache::ModuleCache;
use crate::eval::value::{ModuleIdentity, Value};
use crate::eval::{Evaluator, ParamMode};
use crate::{TargetPlatform, Warning, WarningHint, ast_util, pkg_util};

/// Context shared by native addon adapters when analyzing a single call site.
pub(crate) struct AddonContext<'a, 's, 'e> {
    pub(crate) path: &'s Path,
    pub(crate) fs: &'s dyn FileSystem,
    pub(crate) is_host_fs: bool,
    pub(crate) resolver: &'s Resolver<'s>,
    pub(crate) modules: &'s ModuleCache,
    pub(crate) target: TargetPlatform,
    pub(crate) require_addon_assigned: bool,
    pub(crate) try_depth: usize,
    pub(crate) conditional_depth: usize,
    pub(crate) eval: &'e mut Evaluator<'a, 's>,
    pub(crate) warnings: &'e mut Vec<Warning>,
}

/// Outcome of recognizing a Tier-A native addon loader call.
pub(crate) struct NativeAddonHit {
    pub(crate) path: PathBuf,
    pub(crate) loader: &'static str,
    pub(crate) optional: bool,
}

/// Whether `specifier` targets a dynamic Node-API native addon loader package.
pub(crate) fn is_native_addon_loader_package(specifier: &str) -> bool {
    matches!(
        thinpack_resolve::package_name(specifier),
        "node-gyp-build"
            | "@aminya/node-gyp-build"
            | "node-pre-gyp"
            | "@mapbox/node-pre-gyp"
            | "bindings"
            | "require-addon"
            | "prebuild-install"
    )
}

/// Inspect `call` against all Tier-A native addon loaders and return the
/// selected target binary, if any.
pub(crate) fn check_addon_call<'a>(
    call: &CallExpression<'a>,
    ctx: &mut AddonContext<'a, '_, '_>,
) -> Option<NativeAddonHit> {
    if let Some(hit) = check_node_gyp_build(call, ctx) {
        return Some(hit);
    }
    if let Some(hit) = check_node_pre_gyp(call, ctx) {
        return Some(hit);
    }
    if let Some(hit) = check_bindings(call, ctx) {
        return Some(hit);
    }
    check_require_addon(call, ctx)
}

fn is_node_gyp_build_pkg(name: &str) -> bool {
    matches!(name, "node-gyp-build" | "@aminya/node-gyp-build")
}

fn is_node_pre_gyp_pkg(name: &str) -> bool {
    matches!(name, "node-pre-gyp" | "@mapbox/node-pre-gyp")
}

fn is_node_gyp_build_callee<'a>(callee: &Expression<'a>, eval: &mut Evaluator<'a, '_>) -> bool {
    let callee = match callee.without_parentheses() {
        Expression::SequenceExpression(seq) => match seq.expressions.last() {
            Some(last) => last.without_parentheses(),
            None => return false,
        },
        other => other,
    };
    let Some(identity) = eval.eval_module_ref(callee) else {
        return false;
    };
    match identity {
        ModuleIdentity::Package(pkg) => is_node_gyp_build_pkg(&pkg),
        ModuleIdentity::Member(inner) => match (&inner.0, inner.1.as_str()) {
            (ModuleIdentity::Package(pkg), "path" | "resolve") => is_node_gyp_build_pkg(pkg),
            _ => false,
        },
        _ => false,
    }
}

fn is_node_pre_gyp_find_callee<'a>(callee: &Expression<'a>, eval: &mut Evaluator<'a, '_>) -> bool {
    let callee = ast_util::call_callee(callee);
    let Some(identity) = eval.eval_module_ref(callee) else {
        return false;
    };
    matches!(
        identity.as_member(),
        Some((ModuleIdentity::Package(pkg), "find")) if is_node_pre_gyp_pkg(pkg)
    )
}

fn is_bindings_callee<'a>(callee: &Expression<'a>, eval: &mut Evaluator<'a, '_>) -> bool {
    let callee = ast_util::call_callee(callee);
    matches!(
        eval.eval_module_ref(callee),
        Some(ModuleIdentity::Package(pkg)) if pkg == "bindings"
    )
}

fn is_require_addon_callee<'a>(
    callee: &Expression<'a>,
    eval: &mut Evaluator<'a, '_>,
    require_addon_assigned: bool,
) -> bool {
    let callee = ast_util::call_callee(callee);
    if matches!(
        eval.eval_module_ref(callee),
        Some(ModuleIdentity::Package(pkg)) if pkg == "require-addon"
    ) {
        return true;
    }
    require_addon_assigned
        && matches!(
            eval.eval_module_ref(callee)
                .as_ref()
                .and_then(ModuleIdentity::as_member),
            Some((ModuleIdentity::RuntimeRequire, "addon"))
        )
}

fn check_node_gyp_build<'a>(
    call: &CallExpression<'a>,
    ctx: &mut AddonContext<'a, '_, '_>,
) -> Option<NativeAddonHit> {
    if !is_node_gyp_build_callee(&call.callee, ctx.eval) {
        return None;
    }
    let argument = call.arguments.first()?.as_expression()?;
    let root = eval_rooted_path(argument, ctx.eval)?;
    if !ctx.resolver.is_dir(&root) {
        if ctx.try_depth == 0 && ctx.conditional_depth == 0 {
            ctx.warnings.push(Warning::with_hint(
                format!(
                    "{}: node-gyp-build directory {} does not exist; the app must handle the error",
                    ctx.path.display(),
                    root.display()
                ),
                false,
                WarningHint::IncludePath,
            ));
        }
        return None;
    }
    let mut selected = None;
    for directory in [root.join("build/Release"), root.join("build/Debug")] {
        if let Ok(entries) = ctx.fs.read_dir(&directory)
            && let Some(path) =
                prebuild::select_build_addon(&entries, ctx.target, ctx.fs, ctx.is_host_fs)
        {
            selected = Some(path);
            break;
        }
    }
    let prebuilds = root.join("prebuilds");
    if selected.is_none()
        && let Ok(entries) = ctx.fs.read_dir(&prebuilds)
        && let Some(directory) = prebuild::select_prebuild_directory(&entries, ctx.target)
        && let Ok(files) = ctx.fs.read_dir(&directory)
    {
        selected = prebuild::select_prebuild_file(&files, ctx.target);
    }
    if let Some(path) = selected {
        return Some(NativeAddonHit {
            path,
            loader: "node-gyp-build",
            optional: ctx.try_depth > 0,
        });
    }
    if ctx.try_depth == 0 && ctx.conditional_depth == 0 {
        let (platform, arch) = (ctx.target.os, ctx.target.arch);
        let expected = prebuilds.join(format!("{platform}-{arch}"));
        ctx.warnings.push(Warning::with_hint(
            format!(
                "{}: node-gyp-build directory {} has no native addon for {platform}-{arch}",
                ctx.path.display(),
                root.display(),
            ),
            false,
            WarningHint::IncludeSpecificPath(expected),
        ));
    }
    None
}

fn check_node_pre_gyp<'a>(
    call: &CallExpression<'a>,
    ctx: &mut AddonContext<'a, '_, '_>,
) -> Option<NativeAddonHit> {
    if !is_node_pre_gyp_find_callee(&call.callee, ctx.eval) {
        return None;
    }
    let argument = call.arguments.first()?.as_expression()?;
    let target_path = eval_rooted_path(argument, ctx.eval)?;
    let (root, manifest_path) = if target_path
        .file_name()
        .is_some_and(|name| name == "package.json")
    {
        let root = target_path.parent()?.to_path_buf();
        (root, target_path)
    } else {
        let manifest_path = target_path.join("package.json");
        (target_path, manifest_path)
    };
    let parsed = ctx.modules.package_manifest(&manifest_path, ctx.resolver)?;
    if let Some(path) = prebuild::select_node_pre_gyp_addon(
        &root,
        parsed.binary.as_ref(),
        ctx.target,
        ctx.fs,
        ctx.is_host_fs,
    ) {
        return Some(NativeAddonHit {
            path,
            loader: "node-pre-gyp",
            optional: ctx.try_depth > 0,
        });
    }
    if ctx.try_depth == 0 && ctx.conditional_depth == 0 {
        let (platform, arch) = (ctx.target.os, ctx.target.arch);
        ctx.warnings.push(Warning::with_hint(
            format!(
                "{}: node-pre-gyp package {} has no native addon for {platform}-{arch}",
                ctx.path.display(),
                root.display(),
            ),
            false,
            WarningHint::IncludePath,
        ));
    }
    None
}

fn check_bindings<'a>(
    call: &CallExpression<'a>,
    ctx: &mut AddonContext<'a, '_, '_>,
) -> Option<NativeAddonHit> {
    if !is_bindings_callee(&call.callee, ctx.eval) {
        return None;
    }
    let argument = call.arguments.first()?.as_expression()?;
    let binding = ctx
        .eval
        .eval_with_mode(argument, ParamMode::None)
        .exact_string()?
        .to_owned();
    let root = bindings_package_root(ctx.path, ctx.resolver)?;
    if let Some(path) =
        prebuild::select_bindings_addon(&root, &binding, ctx.target, ctx.fs, ctx.is_host_fs)
    {
        return Some(NativeAddonHit {
            path,
            loader: "bindings",
            optional: ctx.try_depth > 0,
        });
    }
    if ctx.try_depth == 0 && ctx.conditional_depth == 0 {
        let (platform, arch) = (ctx.target.os, ctx.target.arch);
        ctx.warnings.push(Warning::with_hint(
            format!(
                "{}: bindings package {} has no native addon `{binding}` for {platform}-{arch}",
                ctx.path.display(),
                root.display(),
            ),
            false,
            WarningHint::IncludePath,
        ));
    }
    None
}

fn check_require_addon<'a>(
    call: &CallExpression<'a>,
    ctx: &mut AddonContext<'a, '_, '_>,
) -> Option<NativeAddonHit> {
    if !is_require_addon_callee(&call.callee, ctx.eval, ctx.require_addon_assigned) {
        return None;
    }
    let specifier = ctx
        .eval
        .eval_with_mode(call.arguments.first()?.as_expression()?, ParamMode::None)
        .exact_string()?
        .to_owned();
    let parent_arg = call.arguments.get(1)?.as_expression()?;
    let parent = eval_rooted_path(parent_arg, ctx.eval)?;
    let root = require_addon_directory(&specifier, &parent)?;
    let manifest_path = root.join("package.json");
    if !ctx.resolver.is_file(&manifest_path) {
        return None;
    }
    let parsed = ctx.modules.package_manifest(&manifest_path, ctx.resolver)?;
    let (package, version) = parsed.identity()?;
    if let Some(path) =
        prebuild::select_require_addon_prebuild(&root, package, version, ctx.target, ctx.fs)
    {
        return Some(NativeAddonHit {
            path,
            loader: "require-addon",
            optional: ctx.try_depth > 0,
        });
    }
    if ctx.try_depth == 0 && ctx.conditional_depth == 0 {
        let (platform, arch) = (ctx.target.os, ctx.target.arch);
        let expected = root.join("prebuilds").join(format!("{platform}-{arch}"));
        ctx.warnings.push(Warning::with_hint(
            format!(
                "{}: require-addon package {} has no native addon for {platform}-{arch}",
                ctx.path.display(),
                root.display(),
            ),
            false,
            WarningHint::IncludeSpecificPath(expected),
        ));
    }
    None
}

fn eval_rooted_path<'a>(
    expression: &Expression<'a>,
    eval: &mut Evaluator<'a, '_>,
) -> Option<PathBuf> {
    eval.eval_with_mode(expression, ParamMode::None)
        .into_parts()
        .into_iter()
        .find_map(|part| match part {
            Value::Path(path) => path.normalized_rooted(),
            Value::String(text) => {
                let path = Path::new(&text);
                path.has_root().then(|| thinpack_resolve::normalize(path))
            }
            _ => None,
        })
}

fn bindings_package_root(file: &Path, resolver: &Resolver<'_>) -> Option<PathBuf> {
    pkg_util::find_ancestor_dir(
        file,
        |dir| {
            resolver.is_file(&dir.join("package.json"))
                || resolver.is_dir(&dir.join("node_modules"))
        },
        |_| false,
    )
}

fn require_addon_directory(specifier: &str, parent: &Path) -> Option<PathBuf> {
    let directory = parent.parent()?;
    let relative = specifier.trim_end_matches('/');
    if !thinpack_resolve::is_relative_specifier(relative)
        || relative.contains(['\\', '%', '?', '#'])
    {
        return None;
    }
    Some(thinpack_resolve::normalize(&directory.join(relative)))
}
