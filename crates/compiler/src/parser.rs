// src/parser.rs

use crate::flow::{arms_diverge, block_diverges, expr_diverges, stmt_diverges};
use crate::ast::*;
use crate::error::SimpleError;
use crate::lexer::{Token, TokenType};
use crate::span::Span;
use std::cell::Cell;

#[derive(Debug, Clone, PartialEq)]
pub struct Parser {
    tokens: Vec<Token>,
    pos: usize,
    next_id: Cell<u32>,
    self_type_stack: Vec<Type>,
}

/// Loosest first. As in Rust and Go, `a & 1 == 0` compares the result of `&`.
const BINARY_OPERATORS: &[&[(TokenType, Operator)]] = &[
    &[(TokenType::Pipe, Operator::Pipe)],
    &[(TokenType::LogicalOr, Operator::Or)],
    &[(TokenType::LogicalAnd, Operator::And)],
    &[(TokenType::Equal, Operator::Eq), (TokenType::NotEqual, Operator::Ne)],
    &[
        (TokenType::LessThan, Operator::Lt),
        (TokenType::LessThanOrEqual, Operator::Le),
        (TokenType::GreaterThan, Operator::Gt),
        (TokenType::GreaterThanOrEqual, Operator::Ge),
    ],
    &[(TokenType::BitwiseOr, Operator::BitOr)],
    &[(TokenType::BitwiseXor, Operator::BitXor)],
    &[(TokenType::BitwiseAnd, Operator::BitAnd)],
    &[(TokenType::ShiftLeft, Operator::Shl), (TokenType::ShiftRight, Operator::Shr)],
    &[(TokenType::Plus, Operator::Add), (TokenType::Minus, Operator::Sub)],
    &[
        (TokenType::Star, Operator::Mul),
        (TokenType::Slash, Operator::Div),
        (TokenType::Modulo, Operator::Mod),
    ],
];

/// Whether a block that ends in this expression has it as its value.
fn is_value(expr: &Expression) -> bool {
    !matches!(
        expr.node,
        ExpressionKind::IfLet { .. } | ExpressionKind::BinaryOp { op: Operator::Assign, .. }
    )
}

/// Whether an `if` with an `else` ends in a value on every way that gets to its end.
fn if_has_value(stmt: &Statement) -> bool {
    let has_value = |block: &Block| block.trailing_expression.is_some() || block_diverges(block);
    !stmt_diverges(stmt)
        && match &stmt.node {
            StatementKind::If { then_branch, else_branch: Some(other), .. } => {
                has_value(then_branch)
                    && match &other.node {
                        ElseBranchKind::Block(block) => has_value(block),
                        ElseBranchKind::If(stmt) => stmt_diverges(stmt) || if_has_value(stmt),
                    }
            }
            StatementKind::Expression(expr) => match &expr.node {
                ExpressionKind::IfLet { then, else_branch: Some(other), .. } => {
                    has_value(then)
                        && match &other.node {
                            ExpressionKind::Block(block) => has_value(block),
                            _ => expr_diverges(other),
                        }
                }
                _ => false,
            },
            _ => false,
        }
}

impl Parser {
    pub fn new(tokens: Vec<Token>) -> Self {
        Self::new_with_start_id(tokens, 1)
    }

    pub fn new_with_start_id(tokens: Vec<Token>, start_id: u32) -> Self {
        Parser {
            tokens,
            pos: 0,
            next_id: Cell::new(start_id),
            self_type_stack: Vec::new(),
        }
    }

    pub fn next_id_watermark(&self) -> u32 {
        self.next_id.get()
    }

    fn alloc_id(&self) -> NodeId {
        let id = NodeId(self.next_id.get());
        self.next_id.set(id.0 + 1);
        id
    }

    fn make_spanned<T>(&self, node: T) -> Spanned<T> {
        let token = self.peek_token();
        Spanned::new(node, token.span, self.alloc_id())
    }

    fn make_spanned_with_span<T>(&self, node: T, span: Span) -> Spanned<T> {
        Spanned::new(node, span, self.alloc_id())
    }

    /// An expression from `start` up to the last token read.
    fn make_expr(&self, start: Span, kind: ExpressionKind) -> Expression {
        Spanned::new(kind, start.join(self.last_token_span()), self.alloc_id())
    }

    fn make_stmt(&self, kind: StatementKind) -> Statement {
        let span = self.peek_token().span;
        Spanned::new(kind, span, self.alloc_id())
    }

    fn make_decl(&self, kind: DeclarationKind) -> Declaration {
        let span = self.peek_token().span;
        Spanned::new(kind, span, self.alloc_id())
    }

    fn make_type(&self, kind: TypeKind) -> Type {
        let span = self.peek_token().span;
        Spanned::new(kind, span, self.alloc_id())
    }

    fn make_pattern(&self, kind: PatternKind) -> Pattern {
        let span = self.peek_token().span;
        Spanned::new(kind, span, self.alloc_id())
    }

    pub fn parse_module(&mut self) -> Result<Module, SimpleError> {
        let start_span = self.peek_token().span;
        let mut declarations = Vec::new();
        let mut name = None;
        if self.match_token(TokenType::Namespace) {
            let ns = self.namespace_path()?;
            // if ns != "main" {
            //     return Err(format!("Only 'main' namespace is supported, got '{}'", ns));
            // }
            name = Some(ns);
        }
        while !self.is_at_end() && self.peek_token().token_type != TokenType::Eof {
            declarations.push(self.declaration()?);
        }
        Ok(Module {
            name,
            declarations,
            span: start_span.join(self.last_token_span()),
        })
    }

    pub fn parse_expression_only(&mut self) -> Result<Expression, SimpleError> {
        let expr = self.expression()?;
        if self.peek_token().token_type != TokenType::Eof {
            let token = self.peek_token();
            return Err(SimpleError {
                code: "E1000".to_string(),
                message: format!("Expected end of input, got {:?}", token.token_type),
                span: token.span,
            });
        }
        Ok(expr)
    }

    fn declaration(&mut self) -> Result<Declaration, SimpleError> {
        let token = self.peek_token();
        match token.token_type {
            TokenType::Fn => self.function_decl(),
            TokenType::Struct => self.struct_decl(),
            TokenType::Enum => self.enum_decl(),
            TokenType::Newtype => self.newtype_decl(),
            TokenType::Interface => self.interface_decl(),
            TokenType::Impl => self.impl_decl(),
            TokenType::Extend => self.extend_decl(),
            TokenType::Const => {
                self.advance_token();
                let name = self.identifier_with_span()?;
                let mut type_annotation = None;
                if self.match_token(TokenType::Colon) {
                    type_annotation = Some(self.parse_type()?);
                }
                self.consume(TokenType::Assign, "Expected '='")?;
                let initializer = self.expression()?;
                self.match_token(TokenType::Semicolon);
                Ok(self.make_decl(DeclarationKind::Const {
                    name,
                    type_annotation,
                    initializer,
                }))
            }
            TokenType::Use => {
                self.advance_token();
                let path = self.use_path()?;
                self.consume(TokenType::Semicolon, "Expected ';' after use")?;
                Ok(self.make_decl(DeclarationKind::Use(path)))
            }
            TokenType::Extern => {
                self.advance_token(); // consume `extern`
                                      // parse optional ABI string: extern "C" { ... }
                let abi = if let Token {
                    token_type: TokenType::StrLit,
                    lexeme,
                    ..
                } = self.peek_token()
                {
                    let s = lexeme.clone();
                    self.advance_token();
                    s
                } else {
                    "C".to_string() // default ABI
                };
                self.consume(TokenType::LBrace, "Expected '{' after 'extern'")?;
                let mut methods = Vec::new();
                while self.peek_token().token_type != TokenType::RBrace {
                    self.consume(TokenType::Fn, "Expected 'fn' in 'extern'")?;
                    let method_name = self.identifier_with_span()?;
                    let method_generics = self.parse_generics()?;
                    self.consume(TokenType::LParen, "Expected '('")?;
                    let mut params = Vec::new();
                    while self.peek_token().token_type != TokenType::RParen {
                        // Handle variadic spread token '...'
                        if self.peek_token().token_type == TokenType::Spread {
                            let tok = self.advance_token();
                            let span = tok.span;
                            let p_name = Identifier {
                                name: "...".to_string(),
                                span,
                            };
                            let p_type = Spanned::new(
                                TypeKind {
                                    name: "...".to_string(),
                                    generic_args: Vec::new(),
                                },
                                span,
                                self.alloc_id(),
                            );
                            params.push(Parameter {
                                name: p_name,
                                type_annotation: p_type,
                                span,
                            });
                            // accept optional trailing comma then break
                            if !self.match_token(TokenType::Comma) {
                                break;
                            }
                            continue;
                        }

                        let p_name = self.identifier_with_span()?;
                        self.consume(TokenType::Colon, "Expected ':'")?;
                        let p_type = self.parse_type()?;
                        params.push(Parameter {
                            name: p_name,
                            type_annotation: p_type,
                            span: self.last_token_span(),
                        });
                        if !self.match_token(TokenType::Comma) {
                            break;
                        }
                    }
                    self.consume(TokenType::RParen, "Expected ')'")?;
                    let mut return_type = None;
                    if self.match_token(TokenType::ReturnType) {
                        return_type = Some(self.parse_type()?);
                    }
                    let span = method_name.span.join(self.last_token_span());
                    methods.push(Spanned::new(
                        FunctionSignatureKind {
                            name: method_name,
                            generics: method_generics,
                            params,
                            return_type,
                            out_result: false,
                        },
                        span,
                        self.alloc_id(),
                    ));
                }
                let end = self
                    .consume(TokenType::RBrace, "Expected '}' after 'extern'")?
                    .span;
                Ok(self.make_decl(DeclarationKind::UnsafeOrExtern(Spanned::new(
                    UnsafeOrExternKind::Extern {
                        abi,
                        declarations: methods,
                    },
                    end,
                    self.alloc_id(),
                ))))
            }
            _ => Err(SimpleError {
                code: "E1000".to_string(),
                message: format!("Unexpected token in declaration: {:?}", token.token_type),
                span: token.span,
            }),
        }
    }

    fn parse_generics(&mut self) -> Result<Vec<GenericParam>, SimpleError> {
        if !self.match_token(TokenType::LessThan) {
            return Ok(Vec::new());
        }

        let mut generics = Vec::new();
        loop {
            let name = self.identifier_with_span()?;
            let span = name.span;
            generics.push(Spanned::new(
                GenericParamKind {
                    name,
                    bounds: Vec::new(),
                },
                span,
                self.alloc_id(),
            ));
            if !self.match_token(TokenType::Comma) {
                break;
            }
        }

        self.consume(
            TokenType::GreaterThan,
            "Expected '>' after generic parameters",
        )?;
        Ok(generics)
    }

    fn function_decl(&mut self) -> Result<Declaration, SimpleError> {
        self.advance_token();
        let name = self.identifier_with_span()?;
        let generics = self.parse_generics()?;
        self.consume(TokenType::LParen, "Expected '('")?;
        let mut params = Vec::new();
        while self.peek_token().token_type != TokenType::RParen {
            let p_name = self.identifier_with_span()?;
            let p_type = if p_name.name == "self"
                && self.peek_token().token_type != TokenType::Colon
                && !self.self_type_stack.is_empty()
            {
                self.self_type_stack.last().cloned().unwrap()
            } else {
                self.consume(TokenType::Colon, "Expected ':'")?;
                self.parse_type()?
            };
            params.push(Parameter {
                name: p_name,
                type_annotation: p_type,
                span: self.last_token_span(),
            });
            if !self.match_token(TokenType::Comma) {
                break;
            }
        }
        self.consume(TokenType::RParen, "Expected ')'")?;

        let mut return_type = None;
        if self.match_token(TokenType::ReturnType) {
            return_type = Some(self.parse_type()?);
        }

        let mut body = self.block()?;
        if return_type.as_ref().map_or(true, |ty| ty.node.name == "Unit") {
            body = self.discard_value(body);
        } else if let Some(value) = body.trailing_expression.take() {
            let span = value.span;
            let stmt = self.make_spanned_with_span(StatementKind::Return(Some(*value)), span);
            body.statements.push(stmt);
        }
        Ok(self.make_decl(DeclarationKind::Function {
            name,
            generics,
            params,
            return_type,
            body,
        }))
    }

    fn struct_decl(&mut self) -> Result<Declaration, SimpleError> {
        self.advance_token();
        let name = self.identifier_with_span()?;
        let generics = self.parse_generics()?;
        self.consume(TokenType::LBrace, "Expected '{'")?;
        let mut fields = Vec::new();
        while self.peek_token().token_type != TokenType::RBrace {
            let f_name = self.identifier_with_span()?;
            self.consume(TokenType::Colon, "Expected ':'")?;
            let f_type = self.parse_type()?;
            fields.push((f_name, f_type));
            if !self.match_token(TokenType::Comma) {
                break;
            }
        }
        self.consume(TokenType::RBrace, "Expected '}'")?;
        Ok(self.make_decl(DeclarationKind::Struct {
            name,
            generics,
            fields,
        }))
    }

    fn enum_decl(&mut self) -> Result<Declaration, SimpleError> {
        self.advance_token();
        let name = self.identifier_with_span()?;
        let generics = self.parse_generics()?;
        self.consume(TokenType::LBrace, "Expected '{'")?;
        let mut variants = Vec::new();
        while self.peek_token().token_type != TokenType::RBrace {
            let v_name = self.identifier_with_span()?;
            let payload = if self.match_token(TokenType::Colon) {
                // Bare single-type payload — works for primitives and structs.
                // e.g. `Code: Int32`, `Wrapped: IoError`
                let ty = self.parse_type()?;
                Some(self.make_spanned_with_span(
                    EnumVariantPayloadKind::Unit(ty),
                    self.last_token_span(),
                ))
            } else if self.match_token(TokenType::LParen) {
                let mut types = Vec::new();
                while self.peek_token().token_type != TokenType::RParen {
                    types.push(self.parse_type()?);
                    if !self.match_token(TokenType::Comma) {
                        break;
                    }
                }
                self.consume(TokenType::RParen, "Expected ')'")?;
                Some(self.make_spanned_with_span(
                    EnumVariantPayloadKind::Tuple(types),
                    self.last_token_span(),
                ))
            } else if self.match_token(TokenType::LBrace) {
                let mut fields = Vec::new();
                while self.peek_token().token_type != TokenType::RBrace {
                    let f_name = self.identifier_with_span()?;
                    self.consume(TokenType::Colon, "Expected ':'")?;
                    let f_type = self.parse_type()?;
                    fields.push((f_name, f_type));
                    if !self.match_token(TokenType::Comma) {
                        break;
                    }
                }
                self.consume(TokenType::RBrace, "Expected '}'")?;
                Some(self.make_spanned_with_span(
                    EnumVariantPayloadKind::Struct(fields),
                    self.last_token_span(),
                ))
            } else {
                None
            };
            let variant = EnumVariantKind {
                name: v_name,
                payload,
            };
            variants.push(self.make_spanned(variant));
            // Allow optional commas between variants (Rust-like style).
            self.match_token(TokenType::Comma);
        }
        self.consume(TokenType::RBrace, "Expected '}'")?;
        Ok(self.make_decl(DeclarationKind::Enum {
            name,
            generics,
            variants,
        }))
    }

    fn newtype_decl(&mut self) -> Result<Declaration, SimpleError> {
        self.advance_token();
        let name = self.identifier_with_span()?;
        self.consume(TokenType::Assign, "Expected '=' after newtype name")?;
        let type_alias = self.parse_type()?;
        self.match_token(TokenType::Semicolon);
        Ok(self.make_decl(DeclarationKind::Newtype { name, type_alias }))
    }

    fn use_path(&mut self) -> Result<UsePath, SimpleError> {
        let start_span = self.peek_token().span;
        let mut segments = Vec::new();
        let mut wildcard = false;
        loop {
            if self.match_token(TokenType::Star) {
                wildcard = true;
                break;
            }
            segments.push(self.identifier_with_span()?.name);
            if !self.match_token(TokenType::PathSep) {
                break;
            }
        }
        Ok(self.make_spanned_with_span(
            UsePathKind { segments, wildcard },
            start_span.join(self.last_token_span()),
        ))
    }

    fn namespace_path(&mut self) -> Result<String, SimpleError> {
        let mut segments = Vec::new();
        segments.push(self.identifier_with_span()?.name);
        while self.match_token(TokenType::PathSep) {
            segments.push(self.identifier_with_span()?.name);
        }
        Ok(segments.join("::"))
    }

    /// A block whose last expression, if no `;` follows it, is its value.
    fn block(&mut self) -> Result<Block, SimpleError> {
        let start_span = self.peek_token().span;
        self.consume(TokenType::LBrace, "Expected '{'")?;
        let mut statements = Vec::new();
        let mut trailing_expression = None;
        while self.peek_token().token_type != TokenType::RBrace {
            let stmt = self.statement()?;
            let is_last = self.peek_token().token_type == TokenType::RBrace
                && self.tokens[self.pos - 1].token_type != TokenType::Semicolon;
            if is_last && if_has_value(&stmt) {
                trailing_expression = Some(Box::new(self.if_as_match(stmt)?));
                continue;
            }
            match stmt.node {
                StatementKind::Expression(expr) if is_last && is_value(&expr) => {
                    trailing_expression = Some(Box::new(expr));
                }
                StatementKind::Match { expr, arms } if is_last && !arms_diverge(&arms) => {
                    trailing_expression = Some(Box::new(Spanned::new(
                        ExpressionKind::Match { expr: Box::new(expr), arms },
                        stmt.span,
                        stmt.id,
                    )));
                }
                _ => statements.push(self.without_value(stmt)),
            }
        }
        let end_span = self.consume(TokenType::RBrace, "Expected '}'")?.span;
        Ok(Block {
            statements,
            trailing_expression,
            span: start_span.join(end_span),
            block_id: self.alloc_id(),
        })
    }

    /// A block in a place that has no use for a value, such as a loop body.
    fn unit_block(&mut self) -> Result<Block, SimpleError> {
        let block = self.block()?;
        Ok(self.discard_value(block))
    }

    fn discard_value(&self, mut block: Block) -> Block {
        if let Some(value) = block.trailing_expression.take() {
            let (span, id) = (value.span, self.alloc_id());
            let kind = match value.node {
                ExpressionKind::Match { expr, arms } => StatementKind::Match { expr: *expr, arms },
                _ => StatementKind::Expression(*value),
            };
            block.statements.push(self.without_value(Spanned::new(kind, span, id)));
        }
        block
    }

    /// The arms of a match and the branches of an `if` that is a statement have
    /// no value either.
    fn without_value(&self, mut stmt: Statement) -> Statement {
        match &mut stmt.node {
            StatementKind::Match { arms, .. } => {
                for arm in arms {
                    self.discard_branch(&mut arm.node.body);
                }
            }
            StatementKind::If { then_branch, else_branch, .. } => {
                self.discard_in_place(then_branch);
                match else_branch.as_mut().map(|other| &mut other.node) {
                    Some(ElseBranchKind::Block(block)) => self.discard_in_place(block),
                    Some(ElseBranchKind::If(stmt)) => {
                        let nested = std::mem::replace(&mut stmt.node, StatementKind::Empty);
                        **stmt = self.without_value(Spanned::new(nested, stmt.span, stmt.id));
                    }
                    None => {}
                }
            }
            StatementKind::Expression(expr) => match &mut expr.node {
                ExpressionKind::Block(block) => self.discard_in_place(block),
                ExpressionKind::IfLet { then, else_branch, .. } => {
                    self.discard_in_place(then);
                    if let Some(other) = else_branch {
                        self.discard_branch(other);
                    }
                }
                _ => {}
            },
            _ => {}
        }
        stmt
    }

    fn discard_in_place(&self, block: &mut Block) {
        let empty = Block { statements: Vec::new(), trailing_expression: None, span: block.span, block_id: block.block_id };
        *block = self.discard_value(std::mem::replace(block, empty));
    }

    fn discard_branch(&self, body: &mut Expression) {
        let (span, id) = (body.span, body.id);
        let kind = std::mem::replace(&mut body.node, ExpressionKind::Placeholder(String::new()));
        let block = match kind {
            ExpressionKind::Block(block) => block,
            node @ ExpressionKind::Match { .. } => Block {
                statements: Vec::new(),
                trailing_expression: Some(Box::new(Spanned::new(node, span, id))),
                span,
                block_id: self.alloc_id(),
            },
            other => {
                body.node = other;
                return;
            }
        };
        body.id = self.alloc_id();
        body.node = ExpressionKind::Block(self.discard_value(block));
    }

    /// An `if` that is used as a value is a match: on true and false, or on the
    /// pattern of `if let` and the rest.
    fn if_as_match(&self, stmt: Statement) -> Result<Expression, SimpleError> {
        let span = stmt.span;
        let no_else = || SimpleError {
            code: "E1000".to_string(),
            message: "An `if` that is used as a value needs an `else`".to_string(),
            span,
        };
        let block = |block: Block| {
            let span = block.span;
            self.make_spanned_with_span(ExpressionKind::Block(block), span)
        };
        let (expr, pattern, then, rest, other) = match stmt.node {
            StatementKind::If { condition, then_branch, else_branch } => {
                let other = match else_branch.ok_or_else(no_else)?.node {
                    ElseBranchKind::Block(other) => block(other),
                    ElseBranchKind::If(stmt) => self.if_as_match(*stmt)?,
                };
                // The type checker reports a pattern that does not fit the value.
                let at = condition.span;
                let pattern = |value| {
                    let literal = Literal { kind: LiteralKind::Bool(value), span: at };
                    self.make_spanned_with_span(PatternKind::Literal(literal), at)
                };
                (condition, pattern(true), then_branch, pattern(false), other)
            }
            StatementKind::Expression(Spanned {
                node: ExpressionKind::IfLet { pattern, expr, then, else_branch }, ..
            }) => {
                let other = *else_branch.ok_or_else(no_else)?;
                let rest = self.make_spanned_with_span(PatternKind::Wildcard, other.span);
                (*expr, *pattern, then, rest, other)
            }
            _ => unreachable!("only called for an `if`"),
        };
        let arms = vec![(pattern, block(then)), (rest, other)]
            .into_iter()
            .map(|(pattern, body)| {
                let span = body.span;
                self.make_spanned_with_span(MatchArmKind { pattern, guard: None, body }, span)
            })
            .collect();
        Ok(self.make_spanned_with_span(ExpressionKind::Match { expr: Box::new(expr), arms }, span))
    }

    fn expression(&mut self) -> Result<Expression, SimpleError> {
        self.assignment()
    }

    fn assignment(&mut self) -> Result<Expression, SimpleError> {
        let expr = self.pipe()?;
        if self.match_token(TokenType::Assign) {
            let value = self.assignment()?;
            return Ok(self.make_expr(expr.span, ExpressionKind::BinaryOp {
                op: Operator::Assign,
                left: Box::new(expr),
                right: Box::new(value),
            }));
        }
        // `x += y` is only shorthand for `x = x + y`.
        for (token, op) in [
            (TokenType::PlusAssign, Operator::Add),
            (TokenType::MinusAssign, Operator::Sub),
            (TokenType::StarAssign, Operator::Mul),
            (TokenType::SlashAssign, Operator::Div),
        ] {
            if self.match_token(token) {
                let value = self.assignment()?;
                if let ExpressionKind::IndexAccess { base, index } = expr.node {
                    return Ok(self.change_element(*base, *index, op, value, expr.span));
                }
                let result = self.make_expr(expr.span, ExpressionKind::BinaryOp {
                    op,
                    left: Box::new(expr.clone()),
                    right: Box::new(value),
                });
                return Ok(self.make_expr(expr.span, ExpressionKind::BinaryOp {
                    op: Operator::Assign,
                    left: Box::new(expr),
                    right: Box::new(result),
                }));
            }
        }
        Ok(expr)
    }

    fn identifier_expr(&self, name: &str, span: Span) -> Expression {
        let id = Identifier { name: name.to_string(), span };
        self.make_spanned_with_span(ExpressionKind::Identifier(id), span)
    }

    /// `let name = value`, and an expression that reads `name`. A literal needs no
    /// name, and keeps taking its type from where it stands.
    fn evaluate_once(&self, name: &str, value: Expression, lets: &mut Vec<Statement>) -> Expression {
        if matches!(value.node, ExpressionKind::Literal(_)) {
            return value;
        }
        let name = format!("{name}{}", self.alloc_id().0);
        let read = self.identifier_expr(&name, value.span);
        lets.push(self.make_let(false, &name, value));
        read
    }

    fn make_let(&self, mutable: bool, name: &str, initializer: Expression) -> Statement {
        let span = initializer.span;
        let name = Identifier { name: name.to_string(), span };
        let pattern = self.make_spanned_with_span(PatternKind::Identifier(name), span);
        let kind = StatementKind::LetBinding { mutable, pattern, type_annotation: None, initializer, else_block: None };
        self.make_spanned_with_span(kind, span)
    }

    fn make_block(&self, statements: Vec<Statement>, span: Span) -> Expression {
        let block = Block { statements, trailing_expression: None, span, block_id: self.alloc_id() };
        self.make_spanned_with_span(ExpressionKind::Block(block), span)
    }

    fn make_binary(&self, op: Operator, left: Expression, right: Expression, span: Span) -> Expression {
        let (left, right) = (Box::new(left), Box::new(right));
        self.make_spanned_with_span(ExpressionKind::BinaryOp { op, left, right }, span)
    }

    /// `base[index] += value`. Reading `base[index]` gives an Option, so the old
    /// element comes from `__ty_element`, which ends the program as assigning
    /// outside the array does.
    fn change_element(&self, base: Expression, index: Expression, op: Operator, value: Expression, place: Span) -> Expression {
        let span = place.join(value.span);
        let mut statements = Vec::new();
        let index = self.evaluate_once("__ty_index", index, &mut statements);
        let func = Box::new(self.identifier_expr("__ty_element", place));
        let args = vec![base.clone(), index.clone()];
        let old = self.make_spanned_with_span(ExpressionKind::Call { func, args }, place);
        let new = self.make_binary(op, old, value, span);
        let (base, index) = (Box::new(base), Box::new(index));
        let target = self.make_spanned_with_span(ExpressionKind::IndexAccess { base, index }, place);
        let assign = self.make_binary(Operator::Assign, target, new, span);
        statements.push(self.make_spanned_with_span(StatementKind::Expression(assign), span));
        self.make_block(statements, span)
    }

    /// `for pattern in start..end { body }` as a `while` loop. It counts before the
    /// body, so that `continue` works, and never goes past `end`.
    fn range_loop(&self, pattern: Pattern, start: Expression, end: Expression, mut body: Block) -> StatementKind {
        let span = start.span.join(end.span);
        let mut statements = Vec::new();
        let start = self.evaluate_once("__ty_start", start, &mut statements);
        let end = self.evaluate_once("__ty_end", end, &mut statements);
        let number = |value| {
            let literal = Literal { kind: LiteralKind::Int(value, None), span };
            self.make_spanned_with_span(ExpressionKind::Literal(literal), span)
        };
        // `start | (end & 0)` is `start` in the wider type of the two, and refuses
        // what is not an integer.
        let zero = self.make_binary(Operator::BitAnd, end.clone(), number(0), end.span);
        let first = self.make_binary(Operator::BitOr, start, zero, span);
        let next = format!("__ty_next{}", self.alloc_id().0);
        let read = || self.identifier_expr(&next, span);
        statements.push(self.make_let(true, &next, first));

        let take = StatementKind::LetBinding {
            mutable: false,
            pattern,
            type_annotation: None,
            initializer: read(),
            else_block: None,
        };
        let step = self.make_binary(Operator::Add, read(), number(1), span);
        let count = StatementKind::Expression(self.make_binary(Operator::Assign, read(), step, span));
        // A scope of its own: the body may declare the name in the pattern again.
        let body_span = body.span;
        body.block_id = self.alloc_id();
        let body = self.make_spanned_with_span(ExpressionKind::Block(body), body_span);
        let round = vec![
            self.make_spanned_with_span(take, span),
            self.make_spanned_with_span(count, span),
            self.make_spanned_with_span(StatementKind::Expression(body), body_span),
        ];
        let condition = self.make_binary(Operator::Lt, read(), end, span);
        let kind = self.make_spanned_with_span(LoopKindKind::While { condition }, span);
        let body = Block { statements: round, trailing_expression: None, span: body_span, block_id: self.alloc_id() };
        statements.push(self.make_spanned_with_span(StatementKind::Loop { kind, body }, span.join(body_span)));
        StatementKind::Expression(self.make_block(statements, span.join(body_span)))
    }

    fn pipe(&mut self) -> Result<Expression, SimpleError> {
        self.binary(BINARY_OPERATORS)
    }

    fn binary(&mut self, levels: &[&[(TokenType, Operator)]]) -> Result<Expression, SimpleError> {
        let Some((level, tighter)) = levels.split_first() else {
            return self.unary();
        };
        let mut expr = self.binary(tighter)?;
        loop {
            let next = self.peek_token().token_type;
            let Some((_, op)) = level.iter().find(|(token, _)| *token == next) else {
                return Ok(expr);
            };
            self.advance_token();
            let right = self.binary(tighter)?;
            expr = self.make_expr(expr.span, ExpressionKind::BinaryOp {
                op: op.clone(),
                left: Box::new(expr),
                right: Box::new(right),
            });
        }
    }

    fn unary(&mut self) -> Result<Expression, SimpleError> {
        let start = self.peek_token().span;
        if self.match_token(TokenType::Minus) {
            // One literal, because -128 fits in an Int8 but 128 does not.
            if self.at_number() {
                let expr = self.number(true)?;
                return self.primary_postfix(expr);
            }
            let expr = self.unary()?;
            return Ok(self.make_expr(start, ExpressionKind::UnaryOp {
                op: Operator::Sub,
                expr: Box::new(expr),
            }));
        }
        if self.match_token(TokenType::LogicalNot) {
            let expr = self.unary()?;
            return Ok(self.make_expr(start, ExpressionKind::UnaryOp {
                op: Operator::Not,
                expr: Box::new(expr),
            }));
        }
        let mut expr = self.primary()?;
        while self.match_token(TokenType::Try) {
            expr = self.make_expr(start, ExpressionKind::TryOperator {
                expr: Box::new(expr),
            });
        }
        Ok(expr)
    }

    fn primary(&mut self) -> Result<Expression, SimpleError> {
        match self.peek_token().token_type {
            TokenType::IntLit | TokenType::FloatLit => {
                let expr = self.number(false)?;
                self.primary_postfix(expr)
            }
            TokenType::StrLit => {
                let token = self.advance_token();
                let expr = Spanned::new(
                    ExpressionKind::Literal(Literal {
                        kind: LiteralKind::Str(token.lexeme),
                        span: token.span,
                    }),
                    token.span,
                    self.alloc_id(),
                );
                self.primary_postfix(expr)
            }
            TokenType::True => {
                let token = self.advance_token();
                let expr = Spanned::new(
                    ExpressionKind::Literal(Literal {
                        kind: LiteralKind::Bool(true),
                        span: token.span,
                    }),
                    token.span,
                    self.alloc_id(),
                );
                self.primary_postfix(expr)
            }
            TokenType::False => {
                let token = self.advance_token();
                let expr = Spanned::new(
                    ExpressionKind::Literal(Literal {
                        kind: LiteralKind::Bool(false),
                        span: token.span,
                    }),
                    token.span,
                    self.alloc_id(),
                );
                self.primary_postfix(expr)
            }
            TokenType::Identifier => {
                let identifier = self.identifier_with_span()?;
                let ident_expr = Spanned::new(
                    ExpressionKind::Identifier(identifier.clone()),
                    identifier.span,
                    self.alloc_id(),
                );
                if self.peek_token().token_type == TokenType::LBrace
                    && identifier.name.starts_with(|c: char| c.is_ascii_uppercase())
                    // In `match None { None => ..` the brace opens the arms.
                    && (self.peek_ahead(1).token_type == TokenType::RBrace
                        || self.peek_ahead(2).token_type == TokenType::Colon)
                {
                    return self.struct_init(identifier);
                }
                // Handle chan<T>() construction
                if identifier.name == "chan" && self.peek_token().token_type == TokenType::LessThan
                {
                    self.advance_token(); // consume <
                    let elem_type = self.parse_type()?;
                    self.close_angle("Expected '>' after channel type")?;
                    if self.match_token(TokenType::LParen) {
                        self.consume(TokenType::RParen, "Expected ')' after chan<T>")?;
                        let span = identifier.span.join(self.last_token_span());
                        let expr = Spanned::new(
                            ExpressionKind::Call {
                                func: Box::new(ident_expr.clone()),
                                args: Vec::new(),
                            },
                            span,
                            self.alloc_id(),
                        );
                        let chan_type = self.make_type(TypeKind {
                            name: "Chan".to_string(),
                            generic_args: vec![elem_type],
                        });
                        let target_type = self.make_type(TypeKind {
                            name: "Ref".to_string(),
                            generic_args: vec![chan_type],
                        });
                        let expr = Spanned::new(
                            ExpressionKind::Cast { expr: Box::new(expr), target_type },
                            span,
                            self.alloc_id(),
                        );
                        self.primary_postfix(expr)
                    } else {
                        Err(SimpleError {
                            code: "E1000".to_string(),
                            message: "Expected '(' after chan<T>".to_string(),
                            span: self.peek_token().span,
                        })
                    }
                } else if self.peek_token().token_type == TokenType::LParen {
                    self.advance_token();
                    let mut args = Vec::new();
                    while self.peek_token().token_type != TokenType::RParen {
                        args.push(self.expression()?);
                        if !self.match_token(TokenType::Comma) {
                            break;
                        }
                    }
                    self.consume(TokenType::RParen, "Expected ')' after arguments")?;
                    let span = identifier.span.join(self.last_token_span());
                    let expr = Spanned::new(
                        ExpressionKind::Call {
                            func: Box::new(ident_expr.clone()),
                            args,
                        },
                        span,
                        self.alloc_id(),
                    );
                    self.primary_postfix(expr)
                } else {
                    self.primary_postfix(ident_expr)
                }
            }
            TokenType::Match => self.match_expression(),
            TokenType::If => {
                let stmt = self.statement()?;
                self.if_as_match(stmt)
            }
            TokenType::LParen => {
                self.advance_token();
                let expr = self.expression()?;
                self.consume(TokenType::RParen, "Expected ')'")?;
                self.primary_postfix(expr)
            }
            TokenType::LBracket => {
                let start_span = self.peek_token().span;
                self.advance_token();
                let mut elems = Vec::new();
                while self.peek_token().token_type != TokenType::RBracket {
                    elems.push(self.expression()?);
                    if !self.match_token(TokenType::Comma) {
                        break;
                    }
                }
                let end_span = self
                    .consume(TokenType::RBracket, "Expected ']' after array literal")?
                    .span;
                let span = start_span.join(end_span);
                let expr = Spanned::new(
                    ExpressionKind::Literal(Literal {
                        kind: LiteralKind::Array(elems),
                        span,
                    }),
                    span,
                    self.alloc_id(),
                );
                self.primary_postfix(expr)
            }
            TokenType::LBrace => {
                // Lookahead: if next token after { is ..., it's a merge expression
                // Otherwise it's a block
                if self.peek_ahead(1).token_type == TokenType::Spread {
                    self.merge_expression()
                } else {
                    let block = self.block()?;
                    let span = block.span;
                    let expr = Spanned::new(ExpressionKind::Block(block), span, self.alloc_id());
                    self.primary_postfix(expr)
                }
            }
            token => Err(SimpleError {
                code: "E1000".to_string(),
                message: format!("Expected expression, got {:?}", token),
                span: self.peek_token().span,
            }),
        }
    }

    fn at_number(&self) -> bool {
        matches!(self.peek_token().token_type, TokenType::IntLit | TokenType::FloatLit)
    }

    fn number(&mut self, negative: bool) -> Result<Expression, SimpleError> {
        let literal = self.number_literal(negative)?;
        let span = literal.span;
        Ok(self.make_spanned_with_span(ExpressionKind::Literal(literal), span))
    }

    /// The number at the current token, such as `1_000`, `5i64` or `0.5f64`.
    fn number_literal(&mut self, negative: bool) -> Result<Literal, SimpleError> {
        let token = self.advance_token();
        let split = token
            .lexeme
            .find(|c: char| c.is_ascii_alphabetic())
            .unwrap_or(token.lexeme.len());
        let (digits, suffix) = token.lexeme.split_at(split);
        let suffix = Some(suffix.to_string()).filter(|s| !s.is_empty());
        let digits = format!("{}{}", if negative { "-" } else { "" }, digits.replace('_', ""));
        let kind = if token.token_type == TokenType::IntLit {
            digits.parse().ok().map(|v| LiteralKind::Int(v, suffix))
        } else {
            digits.parse().ok().map(|v| LiteralKind::Float(v, suffix))
        };
        match kind {
            Some(kind) => Ok(Literal { kind, span: token.span }),
            None => Err(SimpleError {
                code: "E1000".to_string(),
                message: format!("`{digits}` is too large: the largest number type is Int64"),
                span: token.span,
            }),
        }
    }

    fn struct_init(&mut self, name: Identifier) -> Result<Expression, SimpleError> {
        let start = name.span;
        self.consume(TokenType::LBrace, "Expected '{' after struct name")?;
        let mut fields = Vec::new();
        while self.peek_token().token_type != TokenType::RBrace {
            let f = self.identifier_with_span()?;
            self.consume(TokenType::Colon, "Expected ':' in struct init field")?;
            let v = self.expression()?;
            fields.push((f, v));
            if !self.match_token(TokenType::Comma) {
                break;
            }
        }
        let end = self
            .consume(TokenType::RBrace, "Expected '}' after struct init")?
            .span;
        Ok(self
            .make_spanned_with_span(ExpressionKind::StructInit { name, fields }, start.join(end)))
    }

    fn match_expression(&mut self) -> Result<Expression, SimpleError> {
        let start_span = self.peek_token().span;
        self.consume(TokenType::Match, "Expected 'match'")?;
        let scrutinee = self.expression()?;
        self.consume(TokenType::LBrace, "Expected '{' after match scrutinee")?;
        let mut arms = Vec::new();
        while self.peek_token().token_type != TokenType::RBrace {
            let pattern = self.parse_pattern()?;
            let mut guard = None;
            if self.match_token(TokenType::If) {
                guard = Some(self.expression()?);
            }
            self.consume(TokenType::MatchArm, "Expected '=>' in match arm")?;
            let body = self.expression()?;
            let arm_span = pattern.span.join(body.span);
            arms.push(self.make_spanned_with_span(
                MatchArmKind {
                    pattern,
                    guard,
                    body,
                },
                arm_span,
            ));
            self.match_token(TokenType::Comma);
        }
        let end_span = self
            .consume(TokenType::RBrace, "Expected '}' after match")?
            .span;
        Ok(self.make_spanned_with_span(
            ExpressionKind::Match {
                expr: Box::new(scrutinee),
                arms,
            },
            start_span.join(end_span),
        ))
    }

    fn interface_decl(&mut self) -> Result<Declaration, SimpleError> {
        self.advance_token();
        let name = self.identifier_with_span()?;
        let generics = self.parse_generics()?;
        self.consume(TokenType::LBrace, "Expected '{' after interface name")?;
        let mut methods = Vec::new();
        while self.peek_token().token_type != TokenType::RBrace {
            self.consume(TokenType::Fn, "Expected 'fn' in interface")?;
            let method_name = self.identifier_with_span()?;
            let method_generics = self.parse_generics()?;
            self.consume(TokenType::LParen, "Expected '('")?;
            let mut params = Vec::new();
            while self.peek_token().token_type != TokenType::RParen {
                let p_name = self.identifier_with_span()?;
                self.consume(TokenType::Colon, "Expected ':'")?;
                let p_type = self.parse_type()?;
                params.push(Parameter {
                    name: p_name,
                    type_annotation: p_type,
                    span: self.last_token_span(),
                });
                if !self.match_token(TokenType::Comma) {
                    break;
                }
            }
            self.consume(TokenType::RParen, "Expected ')'")?;
            let mut return_type = None;
            if self.match_token(TokenType::ReturnType) {
                return_type = Some(self.parse_type()?);
            }
            let span = method_name.span.join(self.last_token_span());
            methods.push(Spanned::new(
                FunctionSignatureKind {
                    name: method_name,
                    generics: method_generics,
                    params,
                    return_type,
                    out_result: false,
                },
                span,
                self.alloc_id(),
            ));
        }
        let _end = self
            .consume(TokenType::RBrace, "Expected '}' after interface")?
            .span;
        Ok(self.make_decl(DeclarationKind::Interface {
            name,
            generics,
            methods,
        }))
    }

    fn impl_decl(&mut self) -> Result<Declaration, SimpleError> {
        self.advance_token();
        let first = self.parse_type()?;
        if self.match_token(TokenType::For) {
            let trait_name = first;
            let type_name = self.parse_type()?;
            let generics = self.parse_generics()?;
            self.consume(TokenType::LBrace, "Expected '{' after impl header")?;
            self.self_type_stack.push(type_name.clone());
            let mut methods = Vec::new();
            while self.peek_token().token_type != TokenType::RBrace {
                methods.push(self.function_decl()?);
            }
            self.self_type_stack.pop();
            self.consume(TokenType::RBrace, "Expected '}' after impl")?;
            Ok(self.make_decl(DeclarationKind::Impl {
                trait_name,
                type_name,
                generics,
                methods,
            }))
        } else {
            // Inherent impl: `impl Type { ... }` is parsed as an extension block.
            let type_constraint = first;
            let generics = Vec::new();
            self.consume(TokenType::LBrace, "Expected '{' after impl type")?;
            self.self_type_stack.push(type_constraint.clone());
            let mut methods = Vec::new();
            while self.peek_token().token_type != TokenType::RBrace {
                methods.push(self.function_decl()?);
            }
            self.self_type_stack.pop();
            self.consume(TokenType::RBrace, "Expected '}' after impl")?;
            Ok(self.make_decl(DeclarationKind::Extension {
                generics,
                type_constraint,
                methods,
            }))
        }
    }

    fn extend_decl(&mut self) -> Result<Declaration, SimpleError> {
        self.advance_token();
        let generics = self.parse_generics()?;
        let type_constraint = self.parse_type()?;
        self.consume(TokenType::LBrace, "Expected '{' after extend type")?;
        self.self_type_stack.push(type_constraint.clone());
        let mut methods = Vec::new();
        while self.peek_token().token_type != TokenType::RBrace {
            methods.push(self.function_decl()?);
        }
        self.self_type_stack.pop();
        self.consume(TokenType::RBrace, "Expected '}' after extend")?;
        Ok(self.make_decl(DeclarationKind::Extension {
            generics,
            type_constraint,
            methods,
        }))
    }

    fn primary_postfix(&mut self, mut expr: Expression) -> Result<Expression, SimpleError> {
        loop {
            if self.match_token(TokenType::Dot) {
                let field = match self.peek_token().token_type {
                    TokenType::Identifier => self.identifier_with_span()?,
                    TokenType::Recv => {
                        let token = self.advance_token();
                        Identifier {
                            name: token.lexeme,
                            span: token.span,
                        }
                    }
                    _ => {
                        return Err(SimpleError {
                            code: "E1000".to_string(),
                            message: format!(
                                "Expected identifier, got {:?}",
                                self.peek_token().token_type
                            ),
                            span: self.peek_token().span,
                        })
                    }
                };
                expr = self.make_expr(expr.span, ExpressionKind::FieldAccess {
                    base: Box::new(expr),
                    field,
                });
                continue;
            }
            if self.match_token(TokenType::LBracket) {
                let index = self.expression()?;
                self.consume(TokenType::RBracket, "Expected ']' after index access")?;
                expr = self.make_expr(expr.span, ExpressionKind::IndexAccess {
                    base: Box::new(expr),
                    index: Box::new(index),
                });
                continue;
            }
            if self.match_token(TokenType::LParen) {
                let mut args = Vec::new();
                while self.peek_token().token_type != TokenType::RParen {
                    args.push(self.expression()?);
                    if !self.match_token(TokenType::Comma) {
                        break;
                    }
                }
                let end_span = self
                    .consume(TokenType::RParen, "Expected ')' after arguments")?
                    .span;
                let span = expr.span.join(end_span);
                expr = Spanned::new(
                    ExpressionKind::Call {
                        func: Box::new(expr),
                        args,
                    },
                    span,
                    self.alloc_id(),
                );
                continue;
            }
            if self.match_token(TokenType::As) {
                let target_type = self.parse_type()?;
                let span = expr.span.join(self.last_token_span());
                expr = Spanned::new(
                    ExpressionKind::Cast {
                        expr: Box::new(expr),
                        target_type,
                    },
                    span,
                    self.alloc_id(),
                );
                continue;
            }
            break;
        }
        Ok(expr)
    }

    fn parse_type(&mut self) -> Result<Type, SimpleError> {
        // Handle `[T]`
        if self.peek_token().token_type == TokenType::LBracket {
            self.advance_token();
            let inner = self.parse_type()?;
            self.advance_token(); // ]
            return Ok(self.make_type(TypeKind {
                name: "Array".to_string(),
                generic_args: vec![inner],
            }));
        }

        // Handle `ref T` (ref is not a keyword token, it lexes as an identifier)
        if self.peek_token().token_type == TokenType::Identifier
            && self.peek_token().lexeme == "ref"
        {
            self.advance_token();
            let inner = self.parse_type()?;
            return Ok(self.make_type(TypeKind {
                name: "Ref".to_string(),
                generic_args: vec![inner],
            }));
        }

        // Handle `chan<T>` channel type syntax
        if self.peek_token().token_type == TokenType::Identifier
            && self.peek_token().lexeme == "chan"
        {
            self.advance_token();
            if self.match_token(TokenType::LessThan) {
                let inner = self.parse_type()?;
                self.close_angle("Expected '>' after channel type")?;
                return Ok(self.make_type(TypeKind {
                    name: "Chan".to_string(),
                    generic_args: vec![inner],
                }));
            } else {
                return Err(SimpleError {
                    code: "E1000".to_string(),
                    message: "Expected '<T>' after 'chan' keyword in type".to_string(),
                    span: self.peek_token().span,
                });
            }
        }

        // Handle `&T` reference syntax (BitwiseAnd token used as reference type prefix)
        if self.peek_token().token_type == TokenType::BitwiseAnd {
            self.advance_token();
            let inner = self.parse_type()?;
            return Ok(self.make_type(TypeKind {
                name: "Ref".to_string(),
                generic_args: vec![inner],
            }));
        }

        let name = self.identifier_with_span()?.name;
        let mut generic_args = Vec::new();
        if self.match_token(TokenType::LessThan) {
            loop {
                generic_args.push(self.parse_type()?);
                if !self.match_token(TokenType::Comma) {
                    break;
                }
            }
            self.close_angle("Expected '>' after type arguments")?;
        }

        // Handle function type `T -> U`
        if self.match_token(TokenType::ReturnType) {
            let ret = self.parse_type()?;
            return Ok(self.make_type(TypeKind {
                name: "Fn".to_string(),
                generic_args: vec![self.make_type(TypeKind { name, generic_args }), ret],
            }));
        }

        Ok(self.make_type(TypeKind { name, generic_args }))
    }

    fn merge_expression(&mut self) -> Result<Expression, SimpleError> {
        let start_span = self.peek_token().span;
        self.advance_token();
        let mut base = None;
        let mut fields = Vec::new();

        if self.match_token(TokenType::Spread) {
            let expr = self.expression()?;
            base = Some(Box::new(expr));
            self.match_token(TokenType::Comma);
        }

        while self.peek_token().token_type != TokenType::RBrace {
            let name = self.identifier_with_span()?;
            self.consume(TokenType::Colon, "Expected ':' in merge field")?;
            let value = self.expression()?;
            fields.push((name, value));
            if !self.match_token(TokenType::Comma) {
                break;
            }
        }

        let end_span = self
            .consume(TokenType::RBrace, "Expected '}' after merge expression")?
            .span;
        Ok(self.make_spanned_with_span(
            ExpressionKind::MergeExpression { base, fields },
            start_span.join(end_span),
        ))
    }

    fn statement(&mut self) -> Result<Statement, SimpleError> {
        let start = self.peek_token().span;
        let mut stmt = self.statement_kind()?;
        stmt.span = start.join(self.last_token_span());
        Ok(stmt)
    }

    fn statement_kind(&mut self) -> Result<Statement, SimpleError> {
        let token = self.peek_token();
        match token.token_type {
            TokenType::Let => {
                self.advance_token();
                let mutable = self.match_token(TokenType::Mut);
                let pattern = self.parse_pattern()?;
                let mut type_annotation = None;
                if self.match_token(TokenType::Colon) {
                    type_annotation = Some(self.parse_type()?);
                }
                self.consume(TokenType::Assign, "Expected '='")?;
                let initializer = self.expression()?;
                let type_annotation =
                    type_annotation.or_else(|| initializer.node.chan_constructor_type().cloned());
                if type_annotation.is_none() && initializer.node.is_chan_call() {
                    return Err(SimpleError {
                        code: "E1000".to_string(),
                        message: "A channel needs an element type: write `chan<T>()`".to_string(),
                        span: initializer.span,
                    });
                }
                let mut else_block = None;
                if self.match_token(TokenType::Else) {
                    else_block = Some(self.unit_block()?);
                }
                self.match_token(TokenType::Semicolon);
                Ok(self.make_stmt(StatementKind::LetBinding {
                    mutable,
                    pattern,
                    type_annotation,
                    initializer,
                    else_block,
                }))
            }
            TokenType::Const => {
                self.advance_token();
                let name = self.identifier_with_span()?;
                let mut type_annotation = None;
                if self.match_token(TokenType::Colon) {
                    type_annotation = Some(self.parse_type()?);
                }
                self.consume(TokenType::Assign, "Expected '='")?;
                let initializer = self.expression()?;
                self.match_token(TokenType::Semicolon);
                Ok(self.make_stmt(StatementKind::Const {
                    name,
                    type_annotation,
                    initializer,
                }))
            }
            TokenType::Return => {
                self.advance_token();
                let mut expr = None;
                if self.peek_token().token_type != TokenType::Semicolon
                    && self.peek_token().token_type != TokenType::RBrace
                {
                    expr = Some(self.expression()?);
                }
                self.match_token(TokenType::Semicolon);
                Ok(self.make_stmt(StatementKind::Return(expr)))
            }
            TokenType::Break => {
                self.advance_token();
                self.match_token(TokenType::Semicolon);
                Ok(self.make_stmt(StatementKind::Break))
            }
            TokenType::Continue => {
                self.advance_token();
                self.match_token(TokenType::Semicolon);
                Ok(self.make_stmt(StatementKind::Continue))
            }
            TokenType::Conc => {
                self.advance_token();
                let body = self.unit_block()?;
                Ok(self.make_stmt(StatementKind::Conc { body }))
            }
            TokenType::If => {
                self.advance_token();
                if self.match_token(TokenType::Let) {
                    let pattern = self.parse_pattern()?;
                    self.consume(TokenType::Assign, "Expected '=' after if let pattern")?;
                    let matched = self.expression()?;
                    let then_branch = self.block()?;
                    let mut else_branch = None;
                    if self.match_token(TokenType::Else) {
                        if self.peek_token().token_type == TokenType::If {
                            let else_if = self.statement()?;
                            let (span, block_id) = (else_if.span, self.alloc_id());
                            let (statements, trailing_expression) = if if_has_value(&else_if) {
                                (Vec::new(), Some(Box::new(self.if_as_match(else_if)?)))
                            } else {
                                (vec![else_if], None)
                            };
                            let block = Block { statements, trailing_expression, span, block_id };
                            else_branch =
                                Some(Box::new(self.make_spanned_with_span(ExpressionKind::Block(block), span)));
                        } else {
                            let block = self.block()?;
                            let span = block.span;
                            else_branch = Some(Box::new(
                                self.make_spanned_with_span(ExpressionKind::Block(block), span),
                            ));
                        }
                    }
                    let span = token.span.join(self.last_token_span());
                    let expr = self.make_spanned_with_span(
                        ExpressionKind::IfLet {
                            pattern: Box::new(pattern),
                            expr: Box::new(matched),
                            then: then_branch,
                            else_branch,
                        },
                        span,
                    );
                    return Ok(self.make_stmt(StatementKind::Expression(expr)));
                }
                let condition = self.expression()?;
                let then_branch = self.block()?;
                let mut else_branch = None;
                if self.match_token(TokenType::Else) {
                    if self.peek_token().token_type == TokenType::If {
                        let else_if_stmt = self.statement()?;
                        else_branch = Some(self.make_spanned_with_span(
                            ElseBranchKind::If(Box::new(else_if_stmt.clone())),
                            else_if_stmt.span,
                        ));
                    } else {
                        let block = self.block()?;
                        let span = block.span;
                        else_branch =
                            Some(self.make_spanned_with_span(ElseBranchKind::Block(block), span));
                    }
                }
                Ok(self.make_stmt(StatementKind::If {
                    condition,
                    then_branch,
                    else_branch,
                }))
            }
            TokenType::For => {
                let start_span = self.peek_token().span;
                self.advance_token();
                let pattern = self.parse_pattern()?;
                self.consume(TokenType::In, "Expected 'in' after for pattern")?;
                let iterator = self.expression()?;
                if self.match_token(TokenType::Range) {
                    let end = self.expression()?;
                    let body = self.unit_block()?;
                    return Ok(self.make_stmt(self.range_loop(pattern, iterator, end, body)));
                }
                let body = self.unit_block()?;
                Ok(self.make_stmt(StatementKind::Loop {
                    kind: self.make_spanned_with_span(
                        LoopKindKind::For {
                            pattern,
                            iterator,
                        },
                        start_span.join(self.last_token_span()),
                    ),
                    body,
                }))
            }
            TokenType::While => {
                let start_span = self.peek_token().span;
                self.advance_token();
                let condition = self.expression()?;
                let body = self.unit_block()?;
                Ok(self.make_stmt(StatementKind::Loop {
                    kind: self.make_spanned_with_span(
                        LoopKindKind::While {
                            condition,
                        },
                        start_span.join(self.last_token_span()),
                    ),
                    body,
                }))
            }
            TokenType::Match => {
                let expr = self.match_expression()?;
                self.match_token(TokenType::Semicolon);
                let (span, id) = (expr.span, expr.id);
                let kind = match expr.node {
                    ExpressionKind::Match { expr, arms } => {
                        StatementKind::Match { expr: *expr, arms }
                    }
                    _ => StatementKind::Expression(expr),
                };
                Ok(Spanned::new(kind, span, id))
            }
            _ => {
                let expr = self.expression()?;
                self.match_token(TokenType::Semicolon);
                Ok(self.make_stmt(StatementKind::Expression(expr)))
            }
        }
    }

    fn identifier_with_span(&mut self) -> Result<Identifier, SimpleError> {
        let token = self.advance_token();
        if token.token_type == TokenType::Identifier {
            Ok(Identifier {
                name: token.lexeme,
                span: token.span,
            })
        } else {
            Err(SimpleError {
                code: "E1000".to_string(),
                message: format!("Expected identifier, got {:?}", token.token_type),
                span: token.span,
            })
        }
    }

    fn parse_pattern(&mut self) -> Result<Pattern, SimpleError> {
        let mut pattern = self.parse_pattern_atom()?;
        while self.match_token(TokenType::BitwiseOr) {
            let right = self.parse_pattern_atom()?;
            let span = pattern.span.join(right.span);
            pattern = self
                .make_spanned_with_span(PatternKind::Or(Box::new(pattern), Box::new(right)), span);
        }
        Ok(pattern)
    }

    fn parse_pattern_atom(&mut self) -> Result<Pattern, SimpleError> {
        let token = self.peek_token();
        match token.token_type {
            TokenType::Identifier => {
                let id = self.identifier_with_span()?;
                if id.name == "_" {
                    return Ok(self.make_pattern(PatternKind::Wildcard));
                }
                // An uppercase-leading identifier followed by `(` or `{` is an
                // enum variant pattern (e.g. `Ok(x)`, `Some(v)`, `Red`).
                let is_variant = id
                    .name
                    .chars()
                    .next()
                    .map(|c| c.is_ascii_uppercase())
                    .unwrap_or(false);
                if is_variant && self.peek_token().token_type == TokenType::LParen {
                    let start = id.span;
                    self.advance_token(); // consume `(`
                    let payload = if self.peek_token().token_type == TokenType::RParen {
                        None
                    } else {
                        Some(Box::new(self.parse_pattern()?))
                    };
                    let end = self
                        .consume(TokenType::RParen, "Expected ')' after variant payload")?
                        .span;
                    return Ok(self.make_spanned_with_span(
                        PatternKind::EnumVariant {
                            enum_name: Identifier {
                                name: "".to_string(),
                                span: id.span,
                            },
                            variant_name: id,
                            payload,
                        },
                        start.join(end),
                    ));
                }
                if is_variant {
                    return Ok(self.make_spanned_with_span(
                        PatternKind::EnumVariant {
                            enum_name: Identifier {
                                name: "".to_string(),
                                span: id.span,
                            },
                            variant_name: id.clone(),
                            payload: None,
                        },
                        id.span,
                    ));
                }
                Ok(self.make_pattern(PatternKind::Identifier(id)))
            }
            TokenType::LParen => {
                let start = self.peek_token().span;
                self.advance_token();
                let first = self.parse_pattern()?;
                if self.match_token(TokenType::Comma) {
                    let mut parts = vec![first];
                    while self.peek_token().token_type != TokenType::RParen {
                        parts.push(self.parse_pattern()?);
                        if !self.match_token(TokenType::Comma) {
                            break;
                        }
                    }
                    let end = self
                        .consume(TokenType::RParen, "Expected ')' after tuple pattern")?
                        .span;
                    Ok(self.make_spanned_with_span(PatternKind::Tuple(parts), start.join(end)))
                } else {
                    self.consume(TokenType::RParen, "Expected ')'")?;
                    Ok(first)
                }
            }
            TokenType::LBracket => {
                let start = self.peek_token().span;
                self.advance_token();
                let mut parts = Vec::new();
                while self.peek_token().token_type != TokenType::RBracket {
                    parts.push(self.parse_pattern()?);
                    if !self.match_token(TokenType::Comma) {
                        break;
                    }
                }
                let end = self
                    .consume(TokenType::RBracket, "Expected ']' after array pattern")?
                    .span;
                Ok(self.make_spanned_with_span(PatternKind::Array(parts), start.join(end)))
            }
            TokenType::IntLit | TokenType::FloatLit | TokenType::Minus => {
                let negative = self.match_token(TokenType::Minus);
                if !self.at_number() {
                    return Err(SimpleError {
                        code: "E1000".to_string(),
                        message: "Expected a number after `-` in a pattern".to_string(),
                        span: self.peek_token().span,
                    });
                }
                let literal = self.number_literal(negative)?;
                let span = literal.span;
                Ok(self.make_spanned_with_span(PatternKind::Literal(literal), span))
            }
            TokenType::StrLit => {
                let token = self.advance_token();
                Ok(self.make_pattern(PatternKind::Literal(Literal {
                    kind: LiteralKind::Str(token.lexeme),
                    span: token.span,
                })))
            }
            TokenType::True => {
                let token = self.advance_token();
                Ok(self.make_pattern(PatternKind::Literal(Literal {
                    kind: LiteralKind::Bool(true),
                    span: token.span,
                })))
            }
            TokenType::False => {
                let token = self.advance_token();
                Ok(self.make_pattern(PatternKind::Literal(Literal {
                    kind: LiteralKind::Bool(false),
                    span: token.span,
                })))
            }
            _ => Err(SimpleError {
                code: "E1000".to_string(),
                message: format!("Unsupported pattern start: {:?}", token),
                span: token.span,
            }),
        }
    }

    fn advance_token(&mut self) -> Token {
        let token = self.peek_token();
        self.pos += 1;
        token
    }

    fn peek_token(&self) -> Token {
        self.tokens.get(self.pos).cloned().unwrap_or_else(|| {
            self.tokens.last().cloned().unwrap_or_else(|| Token {
                token_type: TokenType::Eof,
                lexeme: "".to_string(),
                span: Span::default(),
            })
        })
    }

    fn peek_ahead(&self, offset: usize) -> Token {
        self.tokens
            .get(self.pos + offset)
            .cloned()
            .unwrap_or_else(|| {
                self.tokens.last().cloned().unwrap_or_else(|| Token {
                    token_type: TokenType::Eof,
                    lexeme: "".to_string(),
                    span: Span::default(),
                })
            })
    }

    fn last_token_span(&self) -> Span {
        self.tokens
            .get(self.pos.saturating_sub(1))
            .map_or(Span::default(), |t| t.span)
    }

    fn is_at_end(&self) -> bool {
        self.peek_token().token_type == TokenType::Eof
    }

    fn match_token(&mut self, ty: TokenType) -> bool {
        if self.peek_token().token_type == ty {
            self.advance_token();
            true
        } else {
            false
        }
    }

    /// Reads one `>`, also the first half of the `>>` in `Option<Option<Int32>>`.
    fn close_angle(&mut self, msg: &str) -> Result<(), SimpleError> {
        if self.peek_token().token_type == TokenType::ShiftRight {
            let token = &mut self.tokens[self.pos];
            token.token_type = TokenType::GreaterThan;
            token.span.start += 1;
            token.span.col += 1;
            return Ok(());
        }
        self.consume(TokenType::GreaterThan, msg).map(|_| ())
    }

    fn consume(&mut self, ty: TokenType, msg: &str) -> Result<Token, SimpleError> {
        if self.peek_token().token_type == ty {
            Ok(self.advance_token())
        } else {
            let token = self.peek_token();
            Err(SimpleError {
                code: "E1000".to_string(),
                message: format!("{}: Expected {:?}, got {:?}", msg, ty, token.token_type),
                span: token.span,
            })
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::lexer::Lexer;

    fn parse_source(source: &str) -> Module {
        let tokens = Lexer::new(source.trim().to_string()).tokenize();
        Parser::new(tokens).parse_module().unwrap()
    }

    fn parse_expr(source: &str) -> Expression {
        let tokens = Lexer::new(source.to_string()).tokenize();
        Parser::new(tokens).parse_expression_only().unwrap()
    }

    #[test]
    fn test_parse_struct() {
        let module = parse_source("struct User { name: Str, age: Int32 }");
        assert_eq!(module.declarations.len(), 1);
        if let DeclarationKind::Struct { name, fields, .. } = &module.declarations[0].node {
            assert_eq!(name.name, "User");
            assert_eq!(fields.len(), 2);
            assert_eq!(fields[0].0.name, "name");
            assert_eq!(fields[1].0.name, "age");
        } else {
            panic!("Expected struct declaration");
        }
    }

    #[test]
    fn parses_method_call_postfix() {
        let expr = parse_expr("x.foo(1)");
        let ExpressionKind::Call { func, args } = &expr.node else {
            panic!("expected Call");
        };
        assert_eq!(args.len(), 1);
        let ExpressionKind::FieldAccess { base, field } = &func.node else {
            panic!("expected FieldAccess");
        };
        let ExpressionKind::Identifier(id) = &base.node else {
            panic!("expected base identifier");
        };
        assert_eq!(id.name, "x");
        assert_eq!(field.name, "foo");
    }

    #[test]
    fn test_parse_conc_block() {
        let source = "fn main() -> Int32 { conc { let x: Int32 = 0; } return 0; }";
        let module = parse_source(source);
        if let DeclarationKind::Function { body, .. } = &module.declarations[0].node {
            assert!(matches!(
                body.statements[0].node,
                StatementKind::Conc { .. }
            ));
        } else {
            panic!("Expected function declaration");
        }
    }

    #[test]
    fn test_parse_newtype_declaration() {
        let source = "newtype UserId = Int32";
        let module = parse_source(source);
        if let DeclarationKind::Newtype { name, type_alias } = &module.declarations[0].node {
            assert_eq!(name.name, "UserId");
            assert_eq!(type_alias.node.name, "Int32");
        } else {
            panic!("Expected newtype declaration");
        }
    }

    #[test]
    fn test_parse_merge_expression() {
        let source =
            "fn main() -> Int32 { let updated: User = { ...user, name: \"x\" }; return 0; }";
        let module = parse_source(source);
        if let DeclarationKind::Function { body, .. } = &module.declarations[0].node {
            if let StatementKind::LetBinding { initializer, .. } = &body.statements[0].node {
                assert!(matches!(
                    initializer.node,
                    ExpressionKind::MergeExpression { .. }
                ));
            } else {
                panic!("Expected let binding");
            }
        } else {
            panic!("Expected function declaration");
        }
    }

    #[test]
    fn test_parse_generic_type_arguments() {
        let source = "fn main() -> Result<Int32, Str> { return 0; }";
        let module = parse_source(source);
        if let DeclarationKind::Function { return_type, .. } = &module.declarations[0].node {
            let ty = return_type.as_ref().unwrap();
            assert_eq!(ty.node.name, "Result");
            assert_eq!(ty.node.generic_args.len(), 2);
            assert_eq!(ty.node.generic_args[0].node.name, "Int32");
            assert_eq!(ty.node.generic_args[1].node.name, "Str");
        } else {
            panic!("Expected function declaration");
        }
    }

    #[test]
    fn test_parse_generic_function_declaration() {
        let source = "fn id<T>(x: T) -> T { return x; }";
        let module = parse_source(source);
        if let DeclarationKind::Function {
            generics,
            params,
            return_type,
            ..
        } = &module.declarations[0].node
        {
            assert_eq!(generics.len(), 1);
            assert_eq!(generics[0].node.name.name, "T");
            assert_eq!(params[0].type_annotation.node.name, "T");
            assert_eq!(return_type.as_ref().unwrap().node.name, "T");
        } else {
            panic!("Expected generic function declaration");
        }
    }

    #[test]
    fn test_parse_if_statement() {
        let source = "fn main(flag: Bool) -> Int32 { if flag { return 1; } else { return 2; } }";
        let module = parse_source(source);
        if let DeclarationKind::Function { body, .. } = &module.declarations[0].node {
            assert!(matches!(body.statements[0].node, StatementKind::If { .. }));
        } else {
            panic!("Expected function declaration");
        }
    }

    #[test]
    fn test_parse_while_statement() {
        let source = "fn main(flag: Bool) -> Int32 { while flag { return 1; } return 0; }";
        let module = parse_source(source);
        if let DeclarationKind::Function { body, .. } = &module.declarations[0].node {
            assert!(matches!(
                body.statements[0].node,
                StatementKind::Loop { .. }
            ));
        } else {
            panic!("Expected function declaration");
        }
    }

    #[test]
    fn parse_namespace_main() {
        let source = "namespace main\nfn main() -> Int32 { return 0; }";
        let module = parse_source(source);
        assert_eq!(module.name.as_deref(), Some("main"));
    }

    #[test]
    fn test_parse_ref_type() {
        let source = "fn main() -> ref Int32 { return 0; }";
        let module = parse_source(source);
        if let DeclarationKind::Function { return_type, .. } = &module.declarations[0].node {
            let ty = return_type.as_ref().unwrap();
            assert_eq!(ty.node.name, "Ref");
            assert_eq!(ty.node.generic_args.len(), 1);
            assert_eq!(ty.node.generic_args[0].node.name, "Int32");
        } else {
            panic!("Expected function declaration");
        }
    }

    #[test]
    fn test_parse_match_statement_with_result_patterns() {
        let source = "fn main() -> Int32 { match foo() { Ok(x) => 1, Err(_) => 2, } return 0; }";
        let module = parse_source(source);
        if let DeclarationKind::Function { body, .. } = &module.declarations[0].node {
            assert!(matches!(
                body.statements[0].node,
                StatementKind::Match { .. }
            ));
        } else {
            panic!("Expected function declaration");
        }
    }

    #[test]
    fn test_parse_let_else() {
        let source = "fn main() -> Int32 { let Ok(x) = foo() else { return 1; }; return 0; }";
        let module = parse_source(source);
        if let DeclarationKind::Function { body, .. } = &module.declarations[0].node {
            if let StatementKind::LetBinding { else_block, .. } = &body.statements[0].node {
                assert!(else_block.is_some());
            } else {
                panic!("Expected let binding");
            }
        } else {
            panic!("Expected function declaration");
        }
    }

    #[test]
    fn test_parse_if_let_else_statement() {
        let source = "fn main() -> Int32 { if let Ok(x) = foo() { return 1; } else { return 2; } return 0; }";
        let module = parse_source(source);
        if let DeclarationKind::Function { body, .. } = &module.declarations[0].node {
            assert!(matches!(
                body.statements[0].node,
                StatementKind::Expression(_)
            ));
        } else {
            panic!("Expected function declaration");
        }
    }

    #[test]
    fn test_parse_const_declaration_global() {
        let source = "const X: Int32 = 42; fn main() -> Int32 { return X; }";
        let module = parse_source(source);
        let mut found_main = false;
        for decl in &module.declarations {
            if let DeclarationKind::Function { name, body, .. } = &decl.node {
                if name.name == "main" {
                    assert!(matches!(body.statements[0].node, StatementKind::Return(..)));
                    found_main = true;
                }
            }
        }
        assert!(found_main, "Expected function main");
    }

    #[test]
    fn test_parse_const_declaration_local() {
        let source = "fn main() -> Int32 { const X: Int32 = 42; return X; }";
        let module = parse_source(source);
        if let DeclarationKind::Function { body, .. } = &module.declarations[0].node {
            assert!(matches!(
                body.statements[0].node,
                StatementKind::Const { .. }
            ));
        } else {
            panic!("Expected function declaration");
        }
    }
}
