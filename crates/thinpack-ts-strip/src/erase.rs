//! AST-driven TypeScript type erasure with explicit edit plans and item contexts.

use std::borrow::Cow;

use oxc_ast::ast::{
    AccessorProperty, AccessorPropertyType, ArrowFunctionExpression, BinaryExpression, Class,
    ClassBody, ClassElement, Declaration, Directive, DoWhileStatement, ExportAllDeclaration,
    ExportDeclaration, ExportDefaultDeclaration, ExportDefaultDeclarationKind,
    ExportFromDeclaration, ExportNamedDeclaration, Expression, ForInStatement, ForOfStatement,
    ForStatement, FormalParameter, FunctionBody, IfStatement, ImportDeclaration,
    ImportDeclarationSpecifier, LabeledStatement, MethodDefinition, MethodDefinitionKind,
    MethodDefinitionType, Program, PropertyDefinition, PropertyDefinitionType, PropertyKey,
    Statement, TSAccessibility, TSAsExpression, TSEnumDeclaration, TSExportAssignment,
    TSExternalModuleDeclaration, TSGlobalDeclaration, TSImportEqualsDeclaration, TSIndexSignature,
    TSInstantiationExpression, TSInterfaceDeclaration, TSModuleBlock, TSNamespaceDeclaration,
    TSNamespaceDeclarationBody, TSNamespaceExportDeclaration, TSNonNullExpression,
    TSSatisfiesExpression, TSThisParameter, TSTypeAliasDeclaration, TSTypeAnnotation,
    TSTypeAssertion, TSTypeParameterDeclaration, TSTypeParameterInstantiation, VariableDeclarator,
    WhileStatement, WithStatement,
};
use oxc_ast_visit::{
    Visit,
    walk::{
        walk_accessor_property, walk_arrow_function_expression, walk_binary_expression, walk_class,
        walk_declaration, walk_export_default_declaration, walk_formal_parameter,
        walk_method_definition, walk_property_definition, walk_variable_declarator,
    },
};
use oxc_parser::{Kind, Token};
use oxc_span::{GetSpan, Span};
use oxc_syntax::operator::BinaryOperator;

use crate::{
    StripOptions,
    edit::{EditPlan, FixedSubstitution},
    token_cursor::TokenCursor,
};

#[derive(Clone, Copy, Debug)]
pub(crate) struct StripDiagnostic {
    pub(crate) span: Span,
    pub(crate) kind: UnsupportedSyntax,
}

#[derive(Clone, Copy, Debug)]
pub(crate) enum UnsupportedSyntax {
    Enum,
    Namespace,
    ImportEquals,
    ExportAssignment,
    ParameterProperty,
    TypeAssertion,
    UnaryExponentiation,
}

impl UnsupportedSyntax {
    pub(crate) const fn message(self) -> &'static str {
        match self {
            Self::Enum => "TypeScript enum is not supported in strip-only mode",
            Self::Namespace => {
                "TypeScript namespace declaration is not supported in strip-only mode"
            }
            Self::ImportEquals => {
                "TypeScript import equals declaration is not supported in strip-only mode"
            }
            Self::ExportAssignment => {
                "TypeScript export assignment is not supported in strip-only mode"
            }
            Self::ParameterProperty => {
                "TypeScript parameter property is not supported in strip-only mode"
            }
            Self::TypeAssertion => {
                "The angle-bracket syntax for type assertions, `<T>expr`, is not supported in type \
                 strip mode. Instead, use the 'as' syntax: `expr as T`."
            }
            Self::UnaryExponentiation => {
                "A unary or await expression on the left-hand side of `**` must be parenthesized \
                 in strip-only mode"
            }
        }
    }
}

pub(crate) fn erase<'a>(
    program: &Program<'_>,
    source: &'a str,
    tokens: &'a [Token],
    options: &StripOptions<'_>,
) -> Result<Cow<'a, str>, Vec<StripDiagnostic>> {
    let mut eraser = TypeEraser {
        tokens: TokenCursor::new(source, tokens),
        edits: EditPlan::default(),
        diagnostics: Vec::new(),
        item_context: ItemContext::default(),
        erase_type_only_imports_from: options.erase_type_only_imports_from,
    };
    eraser.visit_program(program);
    if eraser.diagnostics.is_empty() {
        Ok(eraser.edits.render(source))
    } else {
        Err(eraser.diagnostics)
    }
}

#[derive(Clone, Copy, Default)]
struct ItemContext {
    previous_retained: Option<Span>,
    terminates_directive_prologue: bool,
    required_statement: bool,
    erased: bool,
}

#[derive(Clone, Copy, Default)]
struct Modifiers {
    readonly: bool,
    is_override: bool,
    accessibility: Option<TSAccessibility>,
}

#[derive(Clone, Copy)]
struct FieldSuffix<'a> {
    key_span: Span,
    key_is_static_keyword: bool,
    end: u32,
    marker: Option<Kind>,
    annotation: Option<&'a TSTypeAnnotation<'a>>,
    value: Option<&'a Expression<'a>>,
}

struct TypeEraser<'a, 'o> {
    tokens: TokenCursor<'a>,
    edits: EditPlan,
    diagnostics: Vec<StripDiagnostic>,
    item_context: ItemContext,
    erase_type_only_imports_from: Option<&'o dyn Fn(&str) -> bool>,
}

impl TypeEraser<'_, '_> {
    fn should_erase_type_only_import(&self, specifier: Option<&str>) -> bool {
        specifier
            .zip(self.erase_type_only_imports_from)
            .is_some_and(|(specifier, predicate)| predicate(specifier))
    }

    fn report_unsupported(&mut self, span: Span, kind: UnsupportedSyntax) {
        self.diagnostics.push(StripDiagnostic { span, kind });
    }

    fn erase_token(&mut self, start: u32, end: u32, kind: Kind) -> Option<u32> {
        let token = self.tokens.find_forward(start, end, kind)?;
        self.edits.blank(token.span());
        Some(token.start())
    }

    fn substitute_character(&mut self, start: u32, replacement: FixedSubstitution) {
        if let Some(span) = self.tokens.leading_character_span(start) {
            self.edits.substitute(span, replacement);
        }
    }

    fn erase_statement(&mut self, span: Span) {
        self.edits.blank(span);
        self.item_context.erased = true;
        if !self.item_context.terminates_directive_prologue
            && !self.needs_semicolon_before_erasure()
        {
            return;
        }
        if let Some(first) = self.tokens.first_in_range(span.start, span.end) {
            self.substitute_character(first.start(), FixedSubstitution::Semicolon);
        }
    }

    fn needs_semicolon_before_erasure(&self) -> bool {
        if self.item_context.required_statement {
            return true;
        }
        let Some(previous) = self.item_context.previous_retained else {
            return false;
        };
        !self
            .tokens
            .last_in_range(previous.start, previous.end)
            .is_some_and(|token| token.kind() == Kind::Semicolon)
    }

    fn visit_statement_list_with_directives(
        &mut self,
        directives: &[Directive<'_>],
        statements: &[Statement<'_>],
    ) {
        let saved_context = self.item_context;
        let mut previous_retained = directives.last().map(|directive| directive.span);
        for (index, statement) in statements.iter().enumerate() {
            self.item_context = ItemContext {
                previous_retained,
                terminates_directive_prologue: index == 0,
                ..ItemContext::default()
            };
            self.visit_statement(statement);
            if !self.item_context.erased {
                previous_retained = Some(statement.span());
            }
        }
        self.item_context = saved_context;
    }

    fn visit_statement_list(&mut self, statements: &[Statement<'_>]) {
        let saved_context = self.item_context;
        let mut previous_retained = None;
        for statement in statements {
            self.item_context = ItemContext {
                previous_retained,
                ..ItemContext::default()
            };
            self.visit_statement(statement);
            if !self.item_context.erased {
                previous_retained = Some(statement.span());
            }
        }
        self.item_context = saved_context;
    }

    fn visit_class_element_list(&mut self, elements: &[ClassElement<'_>]) {
        let saved_context = self.item_context;
        let mut previous_retained = None;
        for element in elements {
            self.item_context = ItemContext {
                previous_retained,
                ..ItemContext::default()
            };
            self.visit_class_element(element);
            if !self.item_context.erased {
                previous_retained = Some(element.span());
            }
        }
        self.item_context = saved_context;
    }

    fn visit_required_statement(&mut self, statement: &Statement<'_>) {
        let saved_context = self.item_context;
        self.item_context = ItemContext {
            required_statement: true,
            ..ItemContext::default()
        };
        self.visit_statement(statement);
        self.item_context = saved_context;
    }

    fn erase_list_item(&mut self, item: Span, next: Option<Span>, container: Span) {
        let gap_end = next.map_or_else(
            || {
                self.tokens
                    .find_forward(item.end, container.end, Kind::RCurly)
                    .map_or(container.end, |token| token.start())
            },
            |next| next.start,
        );
        let end = self
            .tokens
            .find_forward(item.end, gap_end, Kind::Comma)
            .map_or(item.end, |token| token.end());
        self.edits.blank(Span::new(item.start, end));
    }

    fn property_key_span(&self, key: &PropertyKey<'_>, start: u32, member_end: u32) -> Span {
        let inner = key.span();
        if !key.is_computed() {
            return inner;
        }
        let open = self
            .tokens
            .find_backward(start, inner.start, Kind::LBrack)
            .map_or(inner.start, |token| token.start());
        let close = self
            .tokens
            .find_forward(inner.end, member_end, Kind::RBrack)
            .map_or(inner.end, |token| token.end());
        Span::new(open, close)
    }

    fn erase_modifiers(&mut self, start: u32, end: u32, modifiers: Modifiers) -> Option<u32> {
        let accessibility = modifiers
            .accessibility
            .map(|accessibility| match accessibility {
                TSAccessibility::Public => Kind::Public,
                TSAccessibility::Protected => Kind::Protected,
                TSAccessibility::Private => Kind::Private,
            });
        let mut first = None;
        for kind in [
            modifiers.readonly.then_some(Kind::Readonly),
            modifiers.is_override.then_some(Kind::Override),
            accessibility,
        ]
        .into_iter()
        .flatten()
        {
            if let Some(position) = self.erase_token(start, end, kind) {
                first = Some(first.map_or(position, |previous: u32| previous.min(position)));
            }
        }
        first
    }

    fn separate_hazardous_class_element(
        &mut self,
        member: Span,
        first_modifier: Option<u32>,
        hazardous: bool,
        protected: bool,
    ) {
        if hazardous
            && !protected
            && first_modifier == Some(member.start)
            && self.needs_semicolon_before_erasure()
        {
            self.substitute_character(member.start, FixedSubstitution::Semicolon);
        }
    }

    fn erase_field_suffix(&mut self, field: FieldSuffix<'_>) {
        let marker_end = field
            .annotation
            .map_or(field.end, |annotation| annotation.span.start)
            .min(field.value.map_or(field.end, |value| value.span().start));
        let marker_start = field
            .marker
            .and_then(|kind| self.erase_token(field.key_span.end, marker_end, kind));
        let separator = field
            .annotation
            .map(|annotation| annotation.span.start)
            .or(marker_start);
        if field.value.is_some() {
            return;
        }
        let Some(separator) = separator else {
            return;
        };
        if field.key_is_static_keyword {
            self.substitute_character(separator, FixedSubstitution::Semicolon);
        }
    }

    fn check_exponentiation_operand(&mut self, operand: &Expression<'_>) {
        // Only erased wrappers are transparent here. Parentheses make a unary
        // expression a valid exponentiation operand and must stop the search.
        let mut expression = operand;
        loop {
            expression = match expression {
                Expression::TSAsExpression(assertion) => &assertion.expression,
                Expression::TSSatisfiesExpression(assertion) => &assertion.expression,
                Expression::TSNonNullExpression(assertion) => &assertion.expression,
                Expression::TSInstantiationExpression(instantiation) => &instantiation.expression,
                _ => break,
            };
        }
        if matches!(
            expression,
            Expression::UnaryExpression(_) | Expression::AwaitExpression(_)
        ) {
            self.report_unsupported(operand.span(), UnsupportedSyntax::UnaryExponentiation);
        }
    }

    fn erase_suffix_expression(&mut self, expression: &Expression<'_>, wrapper: Span) {
        self.edits
            .blank(Span::new(expression.span().end, wrapper.end));
    }

    fn erase_postfix_type_assertion(&mut self, expression: &Expression<'_>, wrapper: Span) {
        self.erase_suffix_expression(expression, wrapper);
        let Some(next) = self.tokens.at_or_after(wrapper.end) else {
            return;
        };
        if next.is_on_new_line()
            && matches!(
                next.kind(),
                Kind::LParen | Kind::LBrack | Kind::NoSubstitutionTemplate | Kind::TemplateHead
            )
        {
            self.substitute_character(expression.span().end, FixedSubstitution::Semicolon);
        }
    }

    fn move_arrow_opening_parenthesis(&mut self, arrow: &ArrowFunctionExpression<'_>) {
        let Some(type_parameters) = &arrow.type_parameters else {
            return;
        };
        let span = type_parameters.span;
        let Some(first) = self.tokens.first_in_range(span.start, span.end) else {
            return;
        };
        let restricted_prefix = !first.is_on_new_line()
            && self
                .tokens
                .previous_before(first.start())
                .is_some_and(|token| {
                    matches!(token.kind(), Kind::Return | Kind::Throw | Kind::Yield)
                });
        if !arrow.r#async && !restricted_prefix {
            return;
        }
        let Some(opening) = self
            .tokens
            .find_forward(span.end, arrow.span.end, Kind::LParen)
        else {
            return;
        };
        if !self.tokens.has_line_terminator(span.start, opening.start()) {
            return;
        }
        self.substitute_character(span.start, FixedSubstitution::LeftParenthesis);
        self.edits.blank(opening.span());
    }

    fn move_arrow_closing_parenthesis(&mut self, arrow: &ArrowFunctionExpression<'_>) {
        let Some(return_type) = &arrow.return_type else {
            return;
        };
        let return_span = return_type.span;
        let Some(arrow_token) =
            self.tokens
                .find_forward(return_span.end, arrow.span.end, Kind::Arrow)
        else {
            return;
        };
        let Some(closing) =
            self.tokens
                .find_backward(arrow.span.start, return_span.start, Kind::RParen)
        else {
            return;
        };
        if !self
            .tokens
            .has_line_terminator(closing.end(), arrow_token.start())
        {
            return;
        }
        let Some(replacement) = self.tokens.trailing_character_span(return_span.end) else {
            return;
        };
        self.edits
            .blank(Span::new(closing.start(), return_span.end));
        self.edits
            .substitute(replacement, FixedSubstitution::RightParenthesis);
    }
}

impl<'a> Visit<'a> for TypeEraser<'_, '_> {
    fn visit_program(&mut self, program: &Program<'a>) {
        self.visit_statement_list_with_directives(&program.directives, &program.body);
    }

    fn visit_function_body(&mut self, body: &FunctionBody<'a>) {
        self.visit_statement_list_with_directives(&body.directives, &body.statements);
    }

    fn visit_ts_module_block(&mut self, block: &TSModuleBlock<'a>) {
        self.visit_statement_list_with_directives(&block.directives, &block.body);
    }

    fn visit_statements(&mut self, statements: &oxc_allocator::Vec<'a, Statement<'a>>) {
        self.visit_statement_list(statements);
    }

    fn visit_class_body(&mut self, body: &ClassBody<'a>) {
        self.visit_class_element_list(&body.body);
    }

    fn visit_if_statement(&mut self, statement: &IfStatement<'a>) {
        self.visit_expression(&statement.test);
        self.visit_required_statement(&statement.consequent);
        if let Some(alternate) = &statement.alternate {
            self.visit_required_statement(alternate);
        }
    }

    fn visit_labeled_statement(&mut self, statement: &LabeledStatement<'a>) {
        self.visit_required_statement(&statement.body);
    }

    fn visit_while_statement(&mut self, statement: &WhileStatement<'a>) {
        self.visit_expression(&statement.test);
        self.visit_required_statement(&statement.body);
    }

    fn visit_do_while_statement(&mut self, statement: &DoWhileStatement<'a>) {
        self.visit_required_statement(&statement.body);
        self.visit_expression(&statement.test);
    }

    fn visit_for_statement(&mut self, statement: &ForStatement<'a>) {
        if let Some(init) = &statement.init {
            self.visit_for_statement_init(init);
        }
        if let Some(test) = &statement.test {
            self.visit_expression(test);
        }
        if let Some(update) = &statement.update {
            self.visit_expression(update);
        }
        self.visit_required_statement(&statement.body);
    }

    fn visit_for_in_statement(&mut self, statement: &ForInStatement<'a>) {
        self.visit_for_statement_left(&statement.left);
        self.visit_expression(&statement.right);
        self.visit_required_statement(&statement.body);
    }

    fn visit_for_of_statement(&mut self, statement: &ForOfStatement<'a>) {
        self.visit_for_statement_left(&statement.left);
        self.visit_expression(&statement.right);
        self.visit_required_statement(&statement.body);
    }

    fn visit_with_statement(&mut self, statement: &WithStatement<'a>) {
        self.visit_expression(&statement.object);
        self.visit_required_statement(&statement.body);
    }

    fn visit_binary_expression(&mut self, expression: &BinaryExpression<'a>) {
        if expression.operator == BinaryOperator::Exponential {
            self.check_exponentiation_operand(&expression.left);
        }
        walk_binary_expression(self, expression);
    }

    fn visit_class(&mut self, class: &Class<'a>) {
        if class.r#abstract {
            let start = modifiers_start(class.span.start, &class.decorators);
            self.erase_token(start, class.span.end, Kind::Abstract);
        }
        if let (Some(first), Some(last)) = (class.implements.first(), class.implements.last())
            && let Some(keyword) =
                self.tokens
                    .find_backward(class.span.start, first.span.start, Kind::Implements)
        {
            self.edits.blank(Span::new(keyword.start(), last.span.end));
        }
        walk_class(self, class);
    }

    fn visit_property_definition(&mut self, field: &PropertyDefinition<'a>) {
        if field.declare || field.r#type == PropertyDefinitionType::TSAbstractPropertyDefinition {
            self.erase_statement(field.span);
            return;
        }
        let start = modifiers_start(field.span.start, &field.decorators);
        let key_span = self.property_key_span(&field.key, start, field.span.end);
        let first = self.erase_modifiers(
            start,
            key_span.start,
            Modifiers {
                readonly: field.readonly,
                is_override: field.r#override,
                accessibility: field.accessibility,
            },
        );
        self.separate_hazardous_class_element(
            field.span,
            first,
            hazardous_key(&field.key),
            field.r#static || !field.decorators.is_empty(),
        );
        self.erase_field_suffix(FieldSuffix {
            key_span,
            key_is_static_keyword: is_field_separator_keyword(&field.key),
            end: field.span.end,
            marker: if field.optional {
                Some(Kind::Question)
            } else {
                field.definite.then_some(Kind::Bang)
            },
            annotation: field.type_annotation.as_deref(),
            value: field.value.as_ref(),
        });
        walk_property_definition(self, field);
    }

    fn visit_method_definition(&mut self, method: &MethodDefinition<'a>) {
        if method.r#type == MethodDefinitionType::TSAbstractMethodDefinition
            || method.value.body.is_none()
        {
            self.erase_statement(method.span);
            return;
        }
        let start = modifiers_start(method.span.start, &method.decorators);
        let key_span = self.property_key_span(&method.key, start, method.span.end);
        if method.kind == MethodDefinitionKind::Constructor {
            self.erase_modifiers(
                start,
                key_span.start,
                Modifiers {
                    accessibility: method.accessibility,
                    ..Default::default()
                },
            );
        } else {
            let first = self.erase_modifiers(
                start,
                key_span.start,
                Modifiers {
                    is_override: method.r#override,
                    accessibility: method.accessibility,
                    ..Default::default()
                },
            );
            self.separate_hazardous_class_element(
                method.span,
                first,
                hazardous_key(&method.key) || method.value.generator,
                method.r#static || !method.decorators.is_empty(),
            );
            if method.optional {
                self.erase_token(key_span.end, method.span.end, Kind::Question);
            }
        }
        walk_method_definition(self, method);
    }

    fn visit_accessor_property(&mut self, field: &AccessorProperty<'a>) {
        if field.r#type == AccessorPropertyType::TSAbstractAccessorProperty {
            self.erase_statement(field.span);
            return;
        }
        let start = modifiers_start(field.span.start, &field.decorators);
        let key_span = self.property_key_span(&field.key, start, field.span.end);
        self.erase_modifiers(
            start,
            key_span.start,
            Modifiers {
                is_override: field.r#override,
                accessibility: field.accessibility,
                ..Default::default()
            },
        );
        self.erase_field_suffix(FieldSuffix {
            key_span,
            key_is_static_keyword: is_field_separator_keyword(&field.key),
            end: field.span.end,
            marker: field.definite.then_some(Kind::Bang),
            annotation: field.type_annotation.as_deref(),
            value: field.value.as_ref(),
        });
        walk_accessor_property(self, field);
    }

    fn visit_declaration(&mut self, declaration: &Declaration<'a>) {
        if is_whole_type_declaration(declaration) {
            self.erase_statement(declaration.span());
        } else {
            walk_declaration(self, declaration);
        }
    }

    fn visit_export_declaration(&mut self, export: &ExportDeclaration<'a>) {
        if is_whole_type_declaration(&export.declaration) {
            self.erase_statement(export.span);
        } else {
            self.visit_declaration(&export.declaration);
        }
    }

    fn visit_export_default_declaration(&mut self, export: &ExportDefaultDeclaration<'a>) {
        let erased = match &export.declaration {
            ExportDefaultDeclarationKind::TSInterfaceDeclaration(_) => true,
            ExportDefaultDeclarationKind::FunctionDeclaration(function) => {
                function.declare || function.body.is_none()
            }
            ExportDefaultDeclarationKind::ClassDeclaration(class) => class.declare,
            _ => false,
        };
        if erased {
            self.erase_statement(export.span);
        } else {
            walk_export_default_declaration(self, export);
        }
    }

    fn visit_import_declaration(&mut self, import: &ImportDeclaration<'a>) {
        if import.import_kind.is_type() {
            self.erase_statement(import.span);
            return;
        }
        let Some(specifiers) = &import.specifiers else {
            return;
        };
        if !specifiers.is_empty()
            && specifiers.iter().all(|specifier| {
                matches!(
                    specifier,
                    ImportDeclarationSpecifier::ImportSpecifier(named)
                        if named.import_kind.is_type()
                )
            })
            && self.should_erase_type_only_import(import.source.value.as_str())
        {
            self.erase_statement(import.span);
            return;
        }
        for (index, specifier) in specifiers.iter().enumerate() {
            if let ImportDeclarationSpecifier::ImportSpecifier(named) = specifier
                && named.import_kind.is_type()
            {
                self.erase_list_item(
                    named.span,
                    specifiers.get(index + 1).map(GetSpan::span),
                    import.span,
                );
            }
        }
    }

    fn visit_export_named_declaration(&mut self, export: &ExportNamedDeclaration<'a>) {
        if export.export_kind.is_type() {
            self.erase_statement(export.span);
            return;
        }
        for (index, specifier) in export.specifiers.iter().enumerate() {
            if specifier.export_kind.is_type() {
                self.erase_list_item(
                    specifier.span,
                    export.specifiers.get(index + 1).map(GetSpan::span),
                    export.span,
                );
            }
        }
    }

    fn visit_export_from_declaration(&mut self, export: &ExportFromDeclaration<'a>) {
        if export.export_kind.is_type() {
            self.erase_statement(export.span);
            return;
        }
        if !export.specifiers.is_empty()
            && export
                .specifiers
                .iter()
                .all(|specifier| specifier.export_kind.is_type())
            && self.should_erase_type_only_import(export.source.value.as_str())
        {
            self.erase_statement(export.span);
            return;
        }
        for (index, specifier) in export.specifiers.iter().enumerate() {
            if specifier.export_kind.is_type() {
                self.erase_list_item(
                    specifier.span,
                    export.specifiers.get(index + 1).map(GetSpan::span),
                    export.span,
                );
            }
        }
    }

    fn visit_export_all_declaration(&mut self, export: &ExportAllDeclaration<'a>) {
        if export.export_kind.is_type() {
            self.erase_statement(export.span);
        }
    }

    fn visit_ts_enum_declaration(&mut self, declaration: &TSEnumDeclaration<'a>) {
        if declaration.declare {
            self.erase_statement(declaration.span);
        } else {
            self.report_unsupported(declaration.span, UnsupportedSyntax::Enum);
        }
    }

    fn visit_ts_namespace_declaration(&mut self, declaration: &TSNamespaceDeclaration<'a>) {
        if is_type_only_namespace(declaration) {
            self.erase_statement(declaration.span);
        } else {
            self.report_unsupported(declaration.span, UnsupportedSyntax::Namespace);
        }
    }

    fn visit_ts_external_module_declaration(
        &mut self,
        declaration: &TSExternalModuleDeclaration<'a>,
    ) {
        self.erase_statement(declaration.span);
    }

    fn visit_ts_global_declaration(&mut self, declaration: &TSGlobalDeclaration<'a>) {
        self.erase_statement(declaration.span);
    }

    fn visit_ts_import_equals_declaration(&mut self, declaration: &TSImportEqualsDeclaration<'a>) {
        if declaration.import_kind.is_type() {
            self.erase_statement(declaration.span);
        } else {
            self.report_unsupported(declaration.span, UnsupportedSyntax::ImportEquals);
        }
    }

    fn visit_ts_export_assignment(&mut self, assignment: &TSExportAssignment<'a>) {
        self.report_unsupported(assignment.span, UnsupportedSyntax::ExportAssignment);
    }

    fn visit_ts_namespace_export_declaration(
        &mut self,
        declaration: &TSNamespaceExportDeclaration<'a>,
    ) {
        self.erase_statement(declaration.span);
    }

    fn visit_ts_index_signature(&mut self, signature: &TSIndexSignature<'a>) {
        self.erase_statement(signature.span);
    }

    fn visit_ts_interface_declaration(&mut self, declaration: &TSInterfaceDeclaration<'a>) {
        self.erase_statement(declaration.span);
    }

    fn visit_ts_type_alias_declaration(&mut self, declaration: &TSTypeAliasDeclaration<'a>) {
        self.erase_statement(declaration.span);
    }

    fn visit_ts_type_annotation(&mut self, annotation: &TSTypeAnnotation<'a>) {
        self.edits.blank(annotation.span);
    }

    fn visit_ts_type_parameter_declaration(&mut self, parameters: &TSTypeParameterDeclaration<'a>) {
        self.edits.blank(parameters.span);
    }

    fn visit_ts_type_parameter_instantiation(
        &mut self,
        arguments: &TSTypeParameterInstantiation<'a>,
    ) {
        self.edits.blank(arguments.span);
    }

    fn visit_arrow_function_expression(&mut self, arrow: &ArrowFunctionExpression<'a>) {
        self.move_arrow_opening_parenthesis(arrow);
        self.move_arrow_closing_parenthesis(arrow);
        walk_arrow_function_expression(self, arrow);
    }

    fn visit_ts_this_parameter(&mut self, parameter: &TSThisParameter<'a>) {
        let end = self
            .tokens
            .at_or_after(parameter.span.end)
            .filter(|token| token.kind() == Kind::Comma)
            .map_or(parameter.span.end, |token| token.end());
        self.edits.blank(Span::new(parameter.span.start, end));
    }

    fn visit_formal_parameter(&mut self, parameter: &FormalParameter<'a>) {
        if parameter.has_modifier() {
            for decorator in &parameter.decorators {
                self.visit_decorator(decorator);
            }
            self.report_unsupported(parameter.span, UnsupportedSyntax::ParameterProperty);
            return;
        }
        if parameter.optional {
            let pattern_end = parameter.pattern.span().end;
            let search_end = parameter
                .type_annotation
                .as_ref()
                .map(|annotation| annotation.span.start)
                .or_else(|| {
                    parameter
                        .initializer
                        .as_ref()
                        .map(|initializer| initializer.span().start)
                })
                .unwrap_or(parameter.span.end);
            if let Some(marker) = self
                .tokens
                .find_forward(pattern_end, search_end, Kind::Question)
                .or_else(|| {
                    self.tokens
                        .at_or_after(pattern_end)
                        .filter(|token| token.kind() == Kind::Question)
                })
            {
                self.edits.blank(marker.span());
            }
        }
        walk_formal_parameter(self, parameter);
    }

    fn visit_variable_declarator(&mut self, declarator: &VariableDeclarator<'a>) {
        if declarator.definite {
            let end = declarator
                .type_annotation
                .as_ref()
                .map_or(declarator.span.end, |annotation| annotation.span.start);
            self.erase_token(declarator.id.span().end, end, Kind::Bang);
        }
        walk_variable_declarator(self, declarator);
    }

    fn visit_ts_as_expression(&mut self, expression: &TSAsExpression<'a>) {
        self.visit_expression(&expression.expression);
        self.erase_postfix_type_assertion(&expression.expression, expression.span);
    }

    fn visit_ts_satisfies_expression(&mut self, expression: &TSSatisfiesExpression<'a>) {
        self.visit_expression(&expression.expression);
        self.erase_postfix_type_assertion(&expression.expression, expression.span);
    }

    fn visit_ts_non_null_expression(&mut self, expression: &TSNonNullExpression<'a>) {
        self.visit_expression(&expression.expression);
        self.erase_suffix_expression(&expression.expression, expression.span);
    }

    fn visit_ts_instantiation_expression(&mut self, expression: &TSInstantiationExpression<'a>) {
        self.visit_expression(&expression.expression);
        self.erase_suffix_expression(&expression.expression, expression.span);
    }

    fn visit_ts_type_assertion(&mut self, expression: &TSTypeAssertion<'a>) {
        self.report_unsupported(expression.span, UnsupportedSyntax::TypeAssertion);
        self.visit_expression(&expression.expression);
    }
}

fn is_whole_type_declaration(declaration: &Declaration<'_>) -> bool {
    match declaration {
        Declaration::TSInterfaceDeclaration(_)
        | Declaration::TSTypeAliasDeclaration(_)
        | Declaration::TSExternalModuleDeclaration(_)
        | Declaration::TSGlobalDeclaration(_) => true,
        Declaration::ClassDeclaration(class) => class.declare,
        Declaration::FunctionDeclaration(function) => function.declare || function.body.is_none(),
        Declaration::VariableDeclaration(variable) => variable.declare,
        Declaration::TSEnumDeclaration(enumeration) => enumeration.declare,
        Declaration::TSNamespaceDeclaration(namespace) => is_type_only_namespace(namespace),
        Declaration::TSImportEqualsDeclaration(import) => import.import_kind.is_type(),
    }
}

fn is_type_only_namespace(namespace: &TSNamespaceDeclaration<'_>) -> bool {
    namespace.declare || is_type_only_namespace_body(&namespace.body)
}

fn is_type_only_namespace_body(body: &TSNamespaceDeclarationBody<'_>) -> bool {
    match body {
        TSNamespaceDeclarationBody::TSNamespaceDeclaration(inner) => is_type_only_namespace(inner),
        TSNamespaceDeclarationBody::TSModuleBlock(block) => {
            block.directives.is_empty()
                && block
                    .body
                    .iter()
                    .all(|statement| !statement_has_runtime_effect(statement))
        }
    }
}

fn declaration_has_runtime_effect(declaration: &Declaration<'_>) -> bool {
    match declaration {
        Declaration::TSInterfaceDeclaration(_)
        | Declaration::TSTypeAliasDeclaration(_)
        | Declaration::TSExternalModuleDeclaration(_)
        | Declaration::TSGlobalDeclaration(_) => false,
        Declaration::TSNamespaceDeclaration(namespace) => !is_type_only_namespace(namespace),
        Declaration::TSImportEqualsDeclaration(import) => !import.import_kind.is_type(),
        Declaration::VariableDeclaration(_)
        | Declaration::FunctionDeclaration(_)
        | Declaration::ClassDeclaration(_)
        | Declaration::TSEnumDeclaration(_) => true,
    }
}

fn statement_has_runtime_effect(statement: &Statement<'_>) -> bool {
    match statement {
        Statement::TSInterfaceDeclaration(_)
        | Statement::TSTypeAliasDeclaration(_)
        | Statement::TSExternalModuleDeclaration(_)
        | Statement::TSGlobalDeclaration(_)
        | Statement::ImportDeclaration(_)
        | Statement::TSNamespaceExportDeclaration(_) => false,
        Statement::TSNamespaceDeclaration(namespace) => !is_type_only_namespace(namespace),
        Statement::TSImportEqualsDeclaration(import) => !import.import_kind.is_type(),
        Statement::ExportDeclaration(export) => declaration_has_runtime_effect(&export.declaration),
        Statement::ExportNamedDeclaration(export) => !export.export_kind.is_type(),
        Statement::ExportFromDeclaration(export) => !export.export_kind.is_type(),
        Statement::ExportAllDeclaration(export) => !export.export_kind.is_type(),
        _ => true,
    }
}

fn hazardous_key(key: &PropertyKey<'_>) -> bool {
    key.is_computed()
        || matches!(
            key,
            PropertyKey::StaticIdentifier(identifier)
                if matches!(identifier.name.as_str(), "in" | "instanceof")
        )
}

fn is_field_separator_keyword(key: &PropertyKey<'_>) -> bool {
    matches!(
        key,
        PropertyKey::StaticIdentifier(identifier)
            if matches!(identifier.name.as_str(), "get" | "set" | "static")
    )
}

fn modifiers_start(start: u32, decorators: &[oxc_ast::ast::Decorator<'_>]) -> u32 {
    decorators
        .last()
        .map_or(start, |decorator| decorator.span.end)
}
