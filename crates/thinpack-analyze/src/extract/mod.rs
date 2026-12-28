//! Per-module AST and semantic extraction of module edges, capabilities,
//! static assets, worker entries, native addons, and diagnostics.

mod assets;
mod capabilities;
mod intl;
mod module_edges;
pub(crate) mod wrappers;

use std::cell::OnceCell;
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use oxc_ast::ast::{
    ArrowFunctionExpression, AssignmentExpression, AssignmentOperator, AssignmentTarget,
    AssignmentTargetProperty, BindingPattern, CallExpression, ChainElement,
    ComputedMemberExpression, ConditionalExpression, ExportAllDeclaration, ExportFromDeclaration,
    Expression, IdentifierReference, IfStatement, ImportDeclaration, ImportExpression,
    LogicalExpression, LogicalOperator, NewExpression, ObjectProperty, Program,
    StaticMemberExpression, TryStatement, UnaryExpression, UnaryOperator, VariableDeclarator,
    WhileStatement,
};
use oxc_ast_visit::{VisitJs, walk_js};
use oxc_semantic::{SemanticBuilder, SymbolId};
use rustc_hash::{FxHashMap, FxHashSet};
use thinpack_resolve::{FileSystem, Resolver};

use crate::adapters::native_addons::{self, AddonContext};
use crate::cache::{ModuleCache, ModuleSyntax, ScratchAllocator};
use crate::eval::{Evaluator, ParamMode, semantic};
use crate::{
    CapabilityReason, CapabilityReasons, EdgeOrigin, ParsedModule, SpecifierEntry, Specifiers,
    StaticDir, StaticDirOrigin, TargetPlatform, Usage, WalkOutput, Warning, ast_util, js_string,
    pkg_util,
};

/// Shared per-pass lookup resources passed into single-module extraction.
#[derive(Clone, Copy)]
pub(crate) struct ExtractContext<'a> {
    pub(crate) fs: &'a dyn FileSystem,
    pub(crate) is_host_fs: bool,
    pub(crate) resolver: &'a Resolver<'a>,
    pub(crate) custom_conditions: &'a [String],
    pub(crate) modules: &'a ModuleCache,
    pub(crate) target: TargetPlatform,
}

/// Analyze one parsed module in a single semantic pass and return its extracted
/// edges, assets, static directories, capabilities, warnings, and any exported
/// require-wrapper names.
pub(crate) fn extract_module(
    (program, detected): ModuleSyntax<'_>,
    path: &Path,
    context: ExtractContext<'_>,
    scratch: &ScratchAllocator,
    output: &mut WalkOutput,
) -> (ParsedModule, FxHashSet<String>) {
    let semantic = SemanticBuilder::new()
        .with_build_nodes(true)
        .build(&program)
        .semantic;
    let require_exports = wrappers::exported_require_wrappers(&program, &semantic);
    let wrapper_info = wrappers::analyze_wrappers(&semantic);
    let importer_url_stable = semantic::importer_url_is_stable(&semantic);
    let base = path.parent().unwrap_or_else(|| Path::new("/"));
    let eval = Evaluator::new(
        &semantic,
        path,
        base,
        context.target,
        Some(context.resolver),
        context.custom_conditions,
        importer_url_stable,
        &wrapper_info.require_bindings,
    );

    let mut extractor = ModuleExtractor {
        path,
        base,
        program: &program,
        eval,
        wrappers: &wrapper_info,
        named_imports: None,
        package_fallback_root: OnceCell::new(),
        try_depth: 0,
        conditional_depth: 0,
        function_depth: 0,
        catch_depth: 0,
        specifiers: BTreeMap::new(),
        static_dirs: BTreeMap::new(),
        guarded_dirs: BTreeMap::new(),
        dir_origins: BTreeMap::new(),
        mutated_paths: FxHashSet::default(),
        mutated_symbols: FxHashSet::default(),
        pending_missing_assets: Vec::new(),
        pending_unrooted_assets: Vec::new(),
        modules: context.modules,
        scratch,
        fs: context.fs,
        is_host_fs: context.is_host_fs,
        resolver: context.resolver,
        target: context.target,
        warnings: &mut output.warnings,
        missing_assets: &mut output.missing_assets,
        data_assets: &mut output.data_assets,
        global_modules: &mut output.global_modules,
        capability_reasons: &mut output.capability_reasons,
    };
    extractor.visit_program(&program);
    extractor.finalize_asset_warnings();

    (
        ParsedModule {
            specifiers: extractor.specifiers,
            detected,
            static_dirs: extractor.static_dirs,
            guarded_dirs: extractor.guarded_dirs,
            dir_origins: extractor.dir_origins,
        },
        require_exports,
    )
}

struct ModuleExtractor<'a, 's> {
    path: &'s Path,
    base: &'s Path,
    program: &'s Program<'a>,
    eval: Evaluator<'a, 's>,
    wrappers: &'s wrappers::WrapperInfo<'a>,
    named_imports: Option<FxHashMap<SymbolId, (&'a str, &'a str)>>,
    package_fallback_root: OnceCell<Option<PathBuf>>,
    try_depth: usize,
    conditional_depth: usize,
    function_depth: usize,
    catch_depth: usize,
    specifiers: Specifiers,
    static_dirs: BTreeMap<PathBuf, StaticDir>,
    guarded_dirs: BTreeMap<PathBuf, StaticDir>,
    dir_origins: BTreeMap<PathBuf, BTreeSet<StaticDirOrigin>>,
    mutated_paths: FxHashSet<assets::MutatedPath>,
    mutated_symbols: FxHashSet<SymbolId>,
    pending_missing_assets: Vec<assets::MissingAsset>,
    pending_unrooted_assets: Vec<assets::UnrootedAsset>,
    modules: &'s ModuleCache,
    scratch: &'s ScratchAllocator,
    fs: &'s dyn FileSystem,
    is_host_fs: bool,
    resolver: &'s Resolver<'s>,
    target: TargetPlatform,
    warnings: &'s mut Vec<Warning>,
    missing_assets: &'s mut Vec<(PathBuf, PathBuf)>,
    data_assets: &'s mut BTreeMap<PathBuf, BTreeSet<&'static str>>,
    global_modules: &'s mut BTreeSet<String>,
    capability_reasons: &'s mut CapabilityReasons,
}

impl ModuleExtractor<'_, '_> {
    pub(super) fn package_fallback_root(&self) -> Option<&Path> {
        self.package_fallback_root
            .get_or_init(|| pkg_util::package_fallback_root(self.path, self.resolver))
            .as_deref()
    }

    pub(super) fn package_or_base_root(&self) -> &Path {
        self.package_fallback_root().unwrap_or(self.base)
    }

    pub(super) fn record_data_asset(&mut self, path: PathBuf, api: &'static str) {
        self.data_assets.entry(path).or_default().insert(api);
    }

    pub(super) fn add_specifier(&mut self, specifier: String, is_import: bool) {
        let origin = if is_import {
            EdgeOrigin::StaticImport
        } else {
            EdgeOrigin::StaticRequire
        };
        self.add(specifier, is_import, self.try_depth > 0, false, origin);
    }

    pub(super) fn add(
        &mut self,
        specifier: String,
        is_import: bool,
        optional: bool,
        resolve_only: bool,
        origin: EdgeOrigin,
    ) {
        if native_addons::is_native_addon_loader_package(&specifier) {
            self.select_napi();
        }
        let conditional = self.conditional_depth > 0;
        let deferred = self.function_depth > 0 || self.catch_depth > 0;
        self.specifiers
            .entry((specifier, is_import))
            .and_modify(|existing| {
                existing.usage.optional &= optional;
                existing.usage.resolve_only &= resolve_only;
                existing.usage.conditional &= conditional;
                existing.usage.deferred &= deferred;
                existing.origins.insert(origin);
            })
            .or_insert_with(|| SpecifierEntry {
                usage: Usage {
                    optional,
                    resolve_only,
                    conditional,
                    deferred,
                },
                origins: BTreeSet::from([origin]),
            });
    }
}

impl<'a> ModuleExtractor<'a, '_> {
    fn visit_conditional_branches<T: FnOnce(&mut Self), E: FnOnce(&mut Self)>(
        &mut self,
        test: &Expression<'a>,
        consequent: T,
        alternate: Option<E>,
    ) where
        Self: VisitJs<'a>,
    {
        self.visit_expression(test);
        match self.eval.eval_truthiness(test) {
            Some(true) => consequent(self),
            Some(false) => {
                if let Some(visit) = alternate {
                    visit(self);
                }
            }
            None => {
                self.conditional_depth += 1;
                consequent(self);
                if let Some(visit) = alternate {
                    visit(self);
                }
                self.conditional_depth -= 1;
            }
        }
    }
}

impl<'a> VisitJs<'a> for ModuleExtractor<'a, '_> {
    fn visit_import_declaration(&mut self, declaration: &ImportDeclaration<'a>) {
        self.add_specifier(js_string(declaration.source.value), true);
        let source = declaration.source.value.as_str();
        if let Some(specifiers) = &declaration.specifiers {
            for specifier in specifiers {
                let oxc_ast::ast::ImportDeclarationSpecifier::ImportSpecifier(spec) = specifier
                else {
                    continue;
                };
                let imported = spec.imported.name().as_str();
                if imported == "stripTypeScriptTypes" {
                    self.select_ts_strip();
                } else if imported == "dlopen" && matches!(source, Some("process" | "node:process"))
                {
                    self.select_napi();
                } else if matches!(source, Some("stream/web" | "node:stream/web"))
                    && let Some(name) = capabilities::stream_web_compression_name(imported)
                {
                    self.select_stream_web_compression(name);
                }
            }
        }
        walk_js::walk_import_declaration(self, declaration);
    }

    fn visit_export_from_declaration(&mut self, declaration: &ExportFromDeclaration<'a>) {
        self.add_specifier(js_string(declaration.source.value), true);
        walk_js::walk_export_from_declaration(self, declaration);
    }

    fn visit_export_all_declaration(&mut self, declaration: &ExportAllDeclaration<'a>) {
        self.add_specifier(js_string(declaration.source.value), true);
        walk_js::walk_export_all_declaration(self, declaration);
    }

    fn visit_import_expression(&mut self, expression: &ImportExpression<'a>) {
        self.handle_import_expression(expression);
        walk_js::walk_import_expression(self, expression);
    }

    fn visit_call_expression(&mut self, call: &CallExpression<'a>) {
        if let Some(method) = intl::locale_method_call(call, &mut self.eval) {
            self.select_capability("intl", CapabilityReason::LocaleMethod(method));
        }
        self.record_mutated_fs_path(call);
        self.static_asset(call);
        self.static_directory(call);
        self.static_file_url_asset(call);

        let addon_hit = {
            let mut ctx = AddonContext {
                path: self.path,
                fs: self.fs,
                is_host_fs: self.is_host_fs,
                resolver: self.resolver,
                modules: self.modules,
                target: self.target,
                require_addon_assigned: self.wrappers.require_addon_assigned,
                try_depth: self.try_depth,
                conditional_depth: self.conditional_depth,
                eval: &mut self.eval,
                warnings: self.warnings,
            };
            native_addons::check_addon_call(call, &mut ctx)
        };
        if let Some(hit) = addon_hit {
            self.select_napi();
            self.add(
                module_edges::path_specifier(&hit.path),
                false,
                hit.optional,
                false,
                EdgeOrigin::NativeAddon(hit.loader),
            );
        }

        self.handle_module_load_call(call);
        walk_js::walk_call_expression(self, call);
    }

    fn visit_new_expression(&mut self, expression: &NewExpression<'a>) {
        if let Some(name) = self.text_decoder_callee(&expression.callee) {
            self.add_global(name);
            if !self.is_builtin_text_decoder_call(expression) {
                self.select_encoding();
            }
            self.visit_arguments(&expression.arguments);
            return;
        }
        self.dynamic_function(expression.span, &expression.callee, &expression.arguments);
        self.handle_worker_new(expression);
        walk_js::walk_new_expression(self, expression);
    }

    fn visit_identifier_reference(&mut self, identifier: &IdentifierReference<'a>) {
        self.add_global_reference(identifier);
        walk_js::walk_identifier_reference(self, identifier);
    }

    fn visit_static_member_expression(&mut self, member: &StaticMemberExpression<'a>) {
        let property = member.property.name.as_str();
        if property == "stripTypeScriptTypes" {
            self.select_ts_strip();
        }
        self.record_member_capability(&member.object, property);
        if capabilities::is_tracked_global_property(property)
            && self.eval.is_global_object(&member.object)
        {
            self.record_global_property_access(property);
        }
        walk_js::walk_static_member_expression(self, member);
    }

    fn visit_computed_member_expression(&mut self, member: &ComputedMemberExpression<'a>) {
        if let Some(key) = self
            .eval
            .eval_with_mode(&member.expression, ParamMode::None)
            .exact_string()
            .map(str::to_owned)
        {
            self.record_member_capability(&member.object, &key);
        }
        if self.eval.is_global_object(&member.object) {
            self.record_global_computed_access(&member.object, &member.expression, Some(member));
        }
        walk_js::walk_computed_member_expression(self, member);
    }

    fn visit_binding_property(&mut self, property: &oxc_ast::ast::BindingProperty<'a>) {
        if ast_util::property_key(&property.key) == Some("stripTypeScriptTypes") {
            self.select_ts_strip();
        }
        walk_js::walk_binding_property(self, property);
    }

    fn visit_assignment_expression(&mut self, assignment: &AssignmentExpression<'a>) {
        if assignment.operator == AssignmentOperator::Assign {
            if self.eval.is_global_object(&assignment.right)
                && let AssignmentTarget::ObjectAssignmentTarget(pattern) = &assignment.left
            {
                for property in &pattern.properties {
                    match property {
                        AssignmentTargetProperty::AssignmentTargetPropertyIdentifier(ident) => {
                            self.record_global_property_access(ident.binding.name.as_str());
                        }
                        AssignmentTargetProperty::AssignmentTargetPropertyProperty(prop) => {
                            self.record_global_property_key(&assignment.right, &prop.name);
                        }
                    }
                }
            }
            if assignment.left.as_member_expression().is_some() {
                self.record_module_url_asset(&assignment.right);
            }
        }
        walk_js::walk_assignment_expression(self, assignment);
    }

    fn visit_variable_declarator(&mut self, declarator: &VariableDeclarator<'a>) {
        if let Some(init) = declarator.init.as_ref()
            && let BindingPattern::ObjectPattern(pattern) = &declarator.id
        {
            if self.eval.is_global_object(init) {
                for property in &pattern.properties {
                    self.record_global_property_key(init, &property.key);
                }
            } else {
                for property in &pattern.properties {
                    let key = ast_util::property_key(&property.key)
                        .map(str::to_owned)
                        .or_else(|| {
                            property.key.as_expression().and_then(|expr| {
                                self.eval
                                    .eval_with_mode(expr, ParamMode::None)
                                    .exact_string()
                                    .map(str::to_owned)
                            })
                        });
                    if let Some(key) = key {
                        self.record_member_capability(init, &key);
                    }
                }
            }
        }
        if let Some(init) = declarator.init.as_ref()
            && assets::may_be_module_url_asset(init)
            && let Some(symbol) = declarator
                .id
                .get_binding_identifier()
                .and_then(|identifier| identifier.symbol_id.get())
            && let Some(init) = semantic::initializer(symbol, self.eval.semantic())
        {
            self.record_module_url_asset(init);
        }
        walk_js::walk_variable_declarator(self, declarator);
    }

    fn visit_object_property(&mut self, property: &ObjectProperty<'a>) {
        self.record_module_url_asset(&property.value);
        walk_js::walk_object_property(self, property);
    }

    fn visit_function_body(&mut self, body: &oxc_ast::ast::FunctionBody<'a>) {
        self.function_depth += 1;
        walk_js::walk_function_body(self, body);
        self.function_depth -= 1;
    }

    fn visit_arrow_function_expression(&mut self, function: &ArrowFunctionExpression<'a>) {
        self.function_depth += 1;
        walk_js::walk_arrow_function_expression(self, function);
        self.function_depth -= 1;
    }

    fn visit_catch_clause(&mut self, clause: &oxc_ast::ast::CatchClause<'a>) {
        self.catch_depth += 1;
        walk_js::walk_catch_clause(self, clause);
        self.catch_depth -= 1;
    }

    fn visit_try_statement(&mut self, statement: &TryStatement<'a>) {
        self.try_depth += 1;
        self.visit_block_statement(&statement.block);
        self.try_depth -= 1;
        if let Some(handler) = &statement.handler {
            self.visit_catch_clause(handler);
        }
        if let Some(finalizer) = &statement.finalizer {
            self.visit_block_statement(finalizer);
        }
    }

    fn visit_if_statement(&mut self, statement: &IfStatement<'a>) {
        self.visit_conditional_branches(
            &statement.test,
            |this| this.visit_statement(&statement.consequent),
            statement
                .alternate
                .as_ref()
                .map(|alt| move |this: &mut Self| this.visit_statement(alt)),
        );
    }

    fn visit_while_statement(&mut self, statement: &WhileStatement<'a>) {
        self.visit_expression(&statement.test);
        if self.eval.eval_truthiness(&statement.test) == Some(false) {
            return;
        }
        self.visit_statement(&statement.body);
    }

    fn visit_conditional_expression(&mut self, expression: &ConditionalExpression<'a>) {
        self.visit_conditional_branches(
            &expression.test,
            |this| this.visit_expression(&expression.consequent),
            Some(|this: &mut Self| this.visit_expression(&expression.alternate)),
        );
    }

    fn visit_logical_expression(&mut self, expression: &LogicalExpression<'a>) {
        self.visit_expression(&expression.left);
        let right_runs = match expression.operator {
            LogicalOperator::And => self.eval.eval_truthiness(&expression.left),
            LogicalOperator::Or => self.eval.eval_truthiness(&expression.left).map(|v| !v),
            LogicalOperator::Coalesce => self.eval.eval_nullish(&expression.left),
        };
        match right_runs {
            Some(false) => {}
            Some(true) => self.visit_expression(&expression.right),
            None => {
                self.conditional_depth += 1;
                self.visit_expression(&expression.right);
                self.conditional_depth -= 1;
            }
        }
    }

    fn visit_unary_expression(&mut self, expression: &UnaryExpression<'a>) {
        if expression.operator == UnaryOperator::Typeof {
            let member = match expression.argument.without_parentheses() {
                Expression::Identifier(_) => return,
                Expression::StaticMemberExpression(member) => Some((&member.object, None)),
                Expression::ComputedMemberExpression(member) => {
                    Some((&member.object, Some(&member.expression)))
                }
                Expression::ChainExpression(chain) => match &chain.expression {
                    ChainElement::StaticMemberExpression(member) => Some((&member.object, None)),
                    ChainElement::ComputedMemberExpression(member) => {
                        Some((&member.object, Some(&member.expression)))
                    }
                    _ => None,
                },
                _ => None,
            };
            if let Some((object, computed_key)) = member
                && self.eval.is_global_object(object)
            {
                self.visit_expression(object);
                if let Some(key) = computed_key
                    && self
                        .eval
                        .eval_with_mode(key, ParamMode::None)
                        .exact_string()
                        .is_none()
                {
                    self.visit_expression(key);
                }
                return;
            }
        }
        walk_js::walk_unary_expression(self, expression);
    }
}
