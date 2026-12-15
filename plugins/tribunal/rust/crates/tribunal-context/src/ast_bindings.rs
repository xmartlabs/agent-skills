//! `bindingRefs`, the parser half of the retired `lib/blast-radius.mjs`, which
//! the pre-existing label uses to find where a pull request calls a binding.
//!
//! The script parses with the reviewed repo's `typescript` package
//! (`ts.createSourceFile`, syntax only). This port parses with oxc and reads
//! the result through [`Tree`], a view shaped like the TypeScript AST where
//! the two differ in a way the script can observe:
//!
//! - `a?.b()` has no `ChainExpression` above it: the call's parent is what
//!   TypeScript says it is.
//! - A method's `Function` is folded into the method node, so a class or
//!   object method is one function-like node, and a constructor or accessor
//!   is none (TypeScript's `isFunctionLike` checks in the script leave those
//!   out).
//! - Every place TypeScript has an `Identifier` has one identifier node: oxc's
//!   two nodes at one span (`{ a }`, `import { a }`) become one, and
//!   `import.meta` / `new.target` get the `meta` / `target` identifier
//!   TypeScript gives them.
//! - A function declaration under `export` starts at `export`, as a
//!   TypeScript node with that modifier does.
//! - `implements a.B` and an interface's `extends a.B` are property accesses
//!   (TypeScript reads a heritage clause as an expression), not qualified
//!   names.
//! - A class element named `constructor` is a constructor even when static,
//!   with no name node and not function-like, as TypeScript parses it.
//! - Parentheses stay (`preserve_parens`), as in TypeScript. Where oxc drops
//!   them, around an assignment target, [`Tree::assign_left_text`] says so.
//!
//! Line numbers follow TypeScript's `getLineAndCharacterOfPosition`: `\n`,
//! `\r\n`, a lone `\r`, U+2028 and U+2029 each end a line. Positions are
//! compared as UTF-8 offsets, which order the same way as TypeScript's UTF-16
//! ones.

use std::collections::HashSet;
use std::sync::Mutex;

use oxc_allocator::Allocator;
use oxc_ast::ast::{
    Argument, ArrowFunctionBody, BindingPattern, ChainElement, Expression, Function, FunctionType,
    ImportDeclarationSpecifier, JSXMemberExpressionObject, MethodDefinitionKind, ModuleExportName,
    PropertyKey, PropertyKind, TSTypeName,
};
use oxc_ast::AstKind;
use oxc_ast_visit::Visit;
use oxc_parser::{ParseOptions, Parser};
use oxc_span::{GetSpan, SourceType, Span};
use tribunal_core::js;

use crate::ts_scan::{spec_points_at, utf16_prefix};

const TEXT_CHARS: usize = 100;

/// TypeScript's `ScriptKind` for a path, which picks JSX or not.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ScriptKind {
    Ts,
    Tsx,
    Js,
    Jsx,
}

fn js_ext(file: &str) -> bool {
    file.ends_with(".js") || file.ends_with(".mjs") || file.ends_with(".cjs")
}

impl ScriptKind {
    /// `bindingRefs`: `.tsx`, `.jsx`, `.js|.mjs|.cjs`, else TS.
    #[must_use]
    pub fn of(file: &str) -> Self {
        if file.ends_with(".tsx") {
            Self::Tsx
        } else if file.ends_with(".jsx") {
            Self::Jsx
        } else if js_ext(file) {
            Self::Js
        } else {
            Self::Ts
        }
    }

    fn source_type(self, file: &str) -> SourceType {
        match self {
            Self::Ts => SourceType::ts().with_typescript_definition(file.ends_with(".d.ts")),
            Self::Tsx => SourceType::tsx(),
            // TypeScript parses every JS file with the JSX variant, as a
            // module or a script by what it contains.
            Self::Js | Self::Jsx => SourceType::unambiguous().with_jsx(true),
        }
    }
}

/// The TypeScript node kinds the binding search tests for. Everything else
/// is [`Tag::Other`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Tag {
    Identifier,
    /// `PropertyAccessExpression`: `a.b`, `a.#b`, and `<a.b>` in JSX.
    PropertyAccess,
    Call,
    /// `import(...)`, a `CallExpression` to TypeScript.
    ImportCall,
    Await,
    Return,
    Arrow,
    FunctionExpr,
    FunctionDecl,
    /// `MethodDeclaration`: a class or object method, not a constructor or
    /// accessor.
    Method,
    /// `VariableDeclaration` (oxc's `VariableDeclarator`).
    VarDecl,
    Other,
}

pub(crate) struct Node<'a> {
    pub kind: AstKind<'a>,
    pub tag: Tag,
    pub start: u32,
    pub end: u32,
    pub parent: Option<usize>,
    pub children: Vec<usize>,
    /// The identifier's text, or the property name of a property access.
    pub name: &'a str,
}

impl Node<'_> {
    #[must_use]
    pub fn span(&self) -> Span {
        Span::new(self.start, self.end)
    }
}

/// A parsed file seen as TypeScript would shape it.
pub(crate) struct Tree<'a> {
    pub nodes: Vec<Node<'a>>,
    line_starts: Vec<usize>,
}

fn line_starts(src: &str) -> Vec<usize> {
    let b = src.as_bytes();
    let mut out = vec![0];
    let mut i = 0;
    while i < b.len() {
        match b[i] {
            b'\r' => {
                if b.get(i + 1) == Some(&b'\n') {
                    i += 1;
                }
                out.push(i + 1);
            }
            b'\n' => out.push(i + 1),
            0xE2 if b.get(i + 1) == Some(&0x80) && matches!(b.get(i + 2), Some(0xA8 | 0xA9)) => {
                i += 2;
                out.push(i + 1);
            }
            _ => {}
        }
        i += 1;
    }
    out
}

/// Nesting the port parses at most. TypeScript's recursive parser runs out
/// of V8's stack at about this depth (the script then catches the
/// `RangeError` and the file yields nothing); oxc's would abort the process,
/// so a file nested deeper is not parsed at all, which yields the same
/// nothing.
pub(crate) const MAX_NESTING: usize = 1000;
/// The stack a parse runs on: deep enough for [`MAX_NESTING`] levels of any
/// construct in a debug build, reserved rather than committed.
const PARSE_STACK: usize = 256 << 20;

/// The deepest nesting of `(`, `[`, `{` and `${` in `src`, outside comments,
/// strings, template text and regular expressions.
///
/// A quote that does not close on its own line opens no string (a string
/// cannot span lines), and a `/` where an operand is expected starts a
/// regular expression when it closes on its line. Without both, a quote or a
/// bracket in a regular expression or in JSX text hid a closing bracket on
/// every such line, and a long but shallow file passed the limit.
#[must_use]
pub(crate) fn nesting_depth(src: &str) -> usize {
    #[derive(PartialEq)]
    enum Mode {
        Code,
        Template,
    }
    let b = src.as_bytes();
    let mut modes = vec![Mode::Code];
    // Per code level: how deep the brackets go inside it.
    let mut depth = 0usize;
    let mut max = 0usize;
    let mut opened_at: Vec<usize> = Vec::new();
    // The last significant byte in code, `a` after an operand that is not
    // a plain byte (a string, a template or a regular expression).
    let mut prev = b'\n';
    let mut i = 0;
    while i < b.len() {
        if *modes.last().expect("a mode") == Mode::Template {
            match b[i] {
                b'\\' => i += 1,
                b'`' => {
                    modes.pop();
                    prev = b'a';
                }
                b'$' if b.get(i + 1) == Some(&b'{') => {
                    i += 1;
                    modes.push(Mode::Code);
                    opened_at.push(depth);
                    depth += 1;
                    max = max.max(depth);
                    prev = b'{';
                }
                _ => {}
            }
            i += 1;
            continue;
        }
        let c = b[i];
        match c {
            b'/' if b.get(i + 1) == Some(&b'/') => {
                while i < b.len() && b[i] != b'\n' {
                    i += 1;
                }
            }
            b'/' if b.get(i + 1) == Some(&b'*') => {
                i += 2;
                while i + 1 < b.len() && !(b[i] == b'*' && b[i + 1] == b'/') {
                    i += 1;
                }
                i += 1;
            }
            b'/' if b"(,=:[!&|?{};+-*%<>~^\n".contains(&prev) => {
                if let Some(end) = regex_end(b, i) {
                    i = end;
                    prev = b'a';
                } else {
                    prev = c;
                }
            }
            q @ (b'\'' | b'"') => {
                let mut j = i + 1;
                while j < b.len() && b[j] != q && b[j] != b'\n' {
                    if b[j] == b'\\' {
                        j += 1;
                    }
                    j += 1;
                }
                if j < b.len() && b[j] == q {
                    i = j;
                    prev = b'a';
                } else {
                    prev = c;
                }
            }
            b'`' => modes.push(Mode::Template),
            b'(' | b'[' | b'{' => {
                depth += 1;
                max = max.max(depth);
                prev = c;
            }
            b')' | b']' => {
                depth = depth.saturating_sub(1);
                prev = c;
            }
            b'}' => {
                if modes.len() > 1 && opened_at.last() == Some(&(depth - depth.min(1))) {
                    opened_at.pop();
                    modes.pop();
                    prev = b'a';
                } else {
                    prev = c;
                }
                depth = depth.saturating_sub(1);
            }
            b' ' | b'\t' | b'\r' => {}
            _ => prev = c,
        }
        i += 1;
    }
    max
}

/// Where a regular expression literal starting at the `/` at `i` closes,
/// when it closes on its own line.
fn regex_end(b: &[u8], i: usize) -> Option<usize> {
    let mut j = i + 1;
    let mut class = false;
    while j < b.len() && b[j] != b'\n' && b[j] != b'\r' {
        match b[j] {
            b'\\' => j += 1,
            b'[' => class = true,
            b']' => class = false,
            b'/' if !class => return Some(j),
            _ => {}
        }
        j += 1;
    }
    None
}

/// Parses `content` as TypeScript would for `file` with `kind`, and hands the
/// tree to `f`. A file oxc cannot parse at all, or nested deeper than
/// [`MAX_NESTING`], is an empty program.
pub(crate) fn with_tree<R: Send>(
    file: &str,
    content: &str,
    kind: ScriptKind,
    f: impl FnOnce(&Tree<'_>) -> R + Send,
) -> R {
    std::thread::scope(|scope| {
        std::thread::Builder::new()
            .stack_size(PARSE_STACK)
            .spawn_scoped(scope, || parse_and(file, content, kind, f))
            .expect("a parse thread")
            .join()
            .unwrap_or_else(|e| std::panic::resume_unwind(e))
    })
}

static PANIC_MARKERS: Mutex<Vec<String>> = Mutex::new(Vec::new());

fn parse_and<R>(file: &str, content: &str, kind: ScriptKind, f: impl FnOnce(&Tree<'_>) -> R) -> R {
    let markers = PANIC_MARKERS.lock().map(|m| m.clone()).unwrap_or_default();
    for m in &markers {
        assert!(
            !content.contains(m.as_str()),
            "injected parser panic in {file}"
        );
    }
    let content = if nesting_depth(content) > MAX_NESTING {
        ""
    } else {
        content
    };
    let alloc = Allocator::default();
    let ret = Parser::new(&alloc, content, kind.source_type(file))
        .with_options(ParseOptions {
            preserve_parens: true,
            allow_return_outside_function: true,
            ..ParseOptions::default()
        })
        .parse();
    let mut b = Builder {
        nodes: Vec::new(),
        stack: Vec::new(),
        merged: HashSet::new(),
        idents: HashSet::new(),
        src: content,
    };
    b.visit_program(&ret.program);
    let mut nodes = b.nodes;
    let starts: Vec<u32> = nodes.iter().map(|n| n.start).collect();
    for n in &mut nodes {
        n.children.sort_by_key(|&c| starts[c]);
    }
    let tree = Tree {
        nodes,
        line_starts: line_starts(content),
    };
    f(&tree)
}

struct Builder<'a> {
    nodes: Vec<Node<'a>>,
    /// `None` for a node the view leaves out; its children go to the
    /// nearest node above.
    stack: Vec<Option<usize>>,
    /// The `Function`s a method node absorbs.
    merged: HashSet<usize>,
    idents: HashSet<(u32, u32)>,
    src: &'a str,
}

fn addr<T>(r: &T) -> usize {
    std::ptr::from_ref(r) as usize
}

impl<'a> Builder<'a> {
    fn parent(&self) -> Option<usize> {
        self.stack.iter().rev().find_map(|x| *x)
    }

    /// Is the qualified name being entered a heritage clause's name, or the
    /// left side of one?
    fn in_heritage_name(&self) -> bool {
        self.parent().is_some_and(|p| match self.nodes[p].kind {
            AstKind::TSClassImplements(_) | AstKind::TSInterfaceHeritage(_) => true,
            AstKind::TSQualifiedName(_) => self.nodes[p].tag == Tag::PropertyAccess,
            _ => false,
        })
    }

    fn push(&mut self, kind: AstKind<'a>, tag: Tag, span: Span, name: &'a str) -> usize {
        let parent = self.parent();
        let i = self.nodes.len();
        self.nodes.push(Node {
            kind,
            tag,
            start: span.start,
            end: span.end,
            parent,
            children: Vec::new(),
            name,
        });
        if let Some(p) = parent {
            self.nodes[p].children.push(i);
        }
        i
    }

    /// An identifier node, unless one already stands at this span.
    fn ident(&mut self, kind: AstKind<'a>, span: Span, name: &'a str) -> Option<usize> {
        self.idents
            .insert((span.start, span.end))
            .then(|| self.push(kind, Tag::Identifier, span, name))
    }

    fn tag_of(&mut self, kind: AstKind<'a>) -> (Tag, &'a str) {
        match kind {
            AstKind::StaticMemberExpression(m) => (Tag::PropertyAccess, m.property.name.as_str()),
            AstKind::PrivateFieldExpression(m) => {
                let s = m.field.span;
                (
                    Tag::PropertyAccess,
                    &self.src[s.start as usize..s.end as usize],
                )
            }
            AstKind::JSXMemberExpression(m) => (Tag::PropertyAccess, m.property.name.as_str()),
            // `implements a.B` and an interface's `extends a.B` are
            // expressions to TypeScript (`ExpressionWithTypeArguments` over a
            // property access) and type names to oxc.
            AstKind::TSQualifiedName(q) if self.in_heritage_name() => {
                (Tag::PropertyAccess, q.right.name.as_str())
            }
            AstKind::CallExpression(_) => (Tag::Call, ""),
            AstKind::ImportExpression(_) => (Tag::ImportCall, ""),
            AstKind::AwaitExpression(_) => (Tag::Await, ""),
            AstKind::ReturnStatement(_) => (Tag::Return, ""),
            AstKind::ArrowFunctionExpression(_) => (Tag::Arrow, ""),
            AstKind::Function(f) => match f.r#type {
                FunctionType::FunctionDeclaration | FunctionType::TSDeclareFunction => {
                    (Tag::FunctionDecl, "")
                }
                _ => (Tag::FunctionExpr, ""),
            },
            AstKind::MethodDefinition(m) => {
                self.merged.insert(addr::<Function>(&m.value));
                // TypeScript parses a class element named `constructor` (or
                // `'constructor'`) as a constructor even when it is static,
                // and gives a constructor no name node.
                let ctor = !m.computed
                    && m.kind != MethodDefinitionKind::Get
                    && m.kind != MethodDefinitionKind::Set
                    && match &m.key {
                        PropertyKey::StaticIdentifier(k) => k.name.as_str() == "constructor",
                        PropertyKey::StringLiteral(s) => s.value.as_str() == Some("constructor"),
                        _ => false,
                    };
                if ctor {
                    let k = m.key.span();
                    self.idents.insert((k.start, k.end));
                }
                let tag = if m.kind == MethodDefinitionKind::Method && !ctor {
                    Tag::Method
                } else {
                    Tag::Other
                };
                (tag, "")
            }
            AstKind::ObjectProperty(p) => {
                let mut tag = Tag::Other;
                if p.method || p.kind != PropertyKind::Init {
                    if let Expression::FunctionExpression(f) = &p.value {
                        self.merged.insert(addr::<Function>(f));
                        if p.method && p.kind == PropertyKind::Init {
                            tag = Tag::Method;
                        }
                    }
                }
                (tag, "")
            }
            AstKind::VariableDeclarator(_) => (Tag::VarDecl, ""),
            _ => (Tag::Other, ""),
        }
    }
}

impl<'a> Visit<'a> for Builder<'a> {
    fn enter_node(&mut self, kind: AstKind<'a>) {
        let ident = match kind {
            AstKind::IdentifierName(x) => Some(x.name.as_str()),
            AstKind::IdentifierReference(x) => Some(x.name.as_str()),
            AstKind::BindingIdentifier(x) => Some(x.name.as_str()),
            AstKind::LabelIdentifier(x) => Some(x.name.as_str()),
            AstKind::JSXIdentifier(x) => Some(x.name.as_str()),
            AstKind::TSIndexSignatureName(x) => Some(x.name.as_str()),
            _ => None,
        };
        if let Some(name) = ident {
            let i = self.ident(kind, kind.span(), name);
            self.stack.push(i);
            return;
        }
        let skip = match kind {
            AstKind::ChainExpression(_) => true,
            AstKind::Function(f) => self.merged.contains(&addr::<Function>(f)),
            _ => false,
        };
        if skip {
            self.stack.push(None);
            return;
        }
        let (tag, name) = self.tag_of(kind);
        let mut span = kind.span();
        if tag == Tag::FunctionDecl {
            if let Some(p) = self.parent() {
                if matches!(
                    self.nodes[p].kind,
                    AstKind::ExportDeclaration(_) | AstKind::ExportDefaultDeclaration(_)
                ) {
                    span.start = self.nodes[p].start;
                }
            }
        }
        let i = self.push(kind, tag, span, name);
        self.stack.push(Some(i));
        let meta = match kind {
            AstKind::ImportMeta(_) => Some("meta"),
            AstKind::NewTarget(_) => Some("target"),
            _ => None,
        };
        if let Some(word) = meta {
            let end = span.end;
            let start = end - u32::try_from(word.len()).expect("short");
            self.ident(kind, Span::new(start, end), word);
        }
    }

    fn leave_node(&mut self, _kind: AstKind<'a>) {
        self.stack.pop();
    }
}

/// `ts.isStringLiteralLike(e)` and its `.text`: a string literal or a
/// template with no substitutions.
#[must_use]
pub(crate) fn string_like(e: &Expression<'_>) -> Option<String> {
    match e {
        Expression::StringLiteral(s) => Some(js_string!(s.value)),
        Expression::TemplateLiteral(t) if t.expressions.is_empty() => {
            t.quasis.first()?.value.cooked.map(|c| js_string!(c))
        }
        _ => None,
    }
}

/// [`string_like`] for a call argument; a spread is not one.
#[must_use]
pub(crate) fn arg_string_like(a: &Argument<'_>) -> Option<String> {
    a.as_expression().and_then(string_like)
}

/// A JavaScript string as Rust holds it: a lone surrogate becomes U+FFFD.
/// Called through [`js_string!`] with oxc's string value.
#[must_use]
pub(crate) fn wtf_string(utf8: Option<&str>, units: impl Iterator<Item = u16>) -> String {
    match utf8 {
        Some(t) => t.to_owned(),
        None => String::from_utf16_lossy(&units.collect::<Vec<_>>()),
    }
}

/// [`wtf_string`] of an oxc `JSStr`, whose type this crate cannot name.
#[macro_export]
macro_rules! js_string {
    ($v:expr) => {{
        let v = $v;
        $crate::ast_bindings::wtf_string(v.as_str(), v.encode_utf16())
    }};
}
pub use js_string;

fn export_name(n: &ModuleExportName<'_>) -> String {
    match n {
        ModuleExportName::IdentifierName(x) => x.name.as_str().to_owned(),
        ModuleExportName::IdentifierReference(x) => x.name.as_str().to_owned(),
        ModuleExportName::StringLiteral(s) => js_string!(s.value),
    }
}

impl<'a> Tree<'a> {
    /// 1-based line of a UTF-8 offset, by TypeScript's line breaks.
    #[must_use]
    pub fn line_of(&self, pos: u32) -> usize {
        self.line_starts.partition_point(|&s| s <= pos as usize)
    }

    /// `lineOf(n)`: the line `n.getStart(sf)` is on.
    #[must_use]
    pub fn line(&self, i: usize) -> usize {
        self.line_of(self.nodes[i].start)
    }

    #[must_use]
    pub fn tag(&self, i: usize) -> Tag {
        self.nodes[i].tag
    }

    #[must_use]
    pub fn parent(&self, i: usize) -> Option<usize> {
        self.nodes[i].parent
    }

    /// Pre-order from `root`, the order `ts.forEachChild` recursion visits;
    /// `f` returns whether to go into the node's children.
    pub fn walk(&self, root: usize, mut f: impl FnMut(usize) -> bool) {
        let mut stack = vec![root];
        while let Some(i) = stack.pop() {
            if f(i) {
                stack.extend(self.nodes[i].children.iter().rev());
            }
        }
    }

    /// Every node in pre-order.
    #[must_use]
    pub fn preorder(&self, root: usize) -> Vec<usize> {
        let mut out = Vec::new();
        self.walk(root, |i| {
            out.push(i);
            true
        });
        out
    }

    /// The script's `isFunctionLike`: a function declaration or expression,
    /// an arrow function or a method.
    #[must_use]
    pub fn is_function_like(&self, i: usize) -> bool {
        matches!(
            self.tag(i),
            Tag::FunctionDecl | Tag::FunctionExpr | Tag::Arrow | Tag::Method
        )
    }

    /// The expression body of an arrow function, as a span.
    #[must_use]
    pub fn arrow_expr_body(&self, i: usize) -> Option<Span> {
        match self.nodes[i].kind {
            AstKind::ArrowFunctionExpression(a) => match &a.body {
                ArrowFunctionBody::FunctionBody(_) => None,
                e => Some(e.to_expression().span()),
            },
            _ => None,
        }
    }

    /// Is `i` the name of the property access above it?
    #[must_use]
    pub fn is_property_name(&self, i: usize) -> bool {
        let Some(p) = self.parent(i) else {
            return false;
        };
        let name_span = match self.nodes[p].kind {
            AstKind::StaticMemberExpression(m) => m.property.span,
            AstKind::JSXMemberExpression(m) => m.property.span,
            AstKind::TSQualifiedName(q) if self.nodes[p].tag == Tag::PropertyAccess => q.right.span,
            _ => return false,
        };
        name_span == self.nodes[i].span()
    }

    /// `call.expression === node`.
    #[must_use]
    pub fn is_callee(&self, call: usize, node: usize) -> bool {
        match self.nodes[call].kind {
            AstKind::CallExpression(c) => c.callee.span() == self.nodes[node].span(),
            _ => false,
        }
    }
}

// ---------------------------------------------------------------------------
// bindingRefs

/// One reference site `bindingRefs` reports.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Ref {
    pub line: usize,
    pub call: bool,
    pub awaited: Option<bool>,
    pub in_try: Option<bool>,
    pub text: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Bound {
    pub refs: Vec<Ref>,
    pub reexports: bool,
}

/// Is `e` a direct `require("<spec>")` whose spec points at `target`?
/// `require?.("<spec>")` is one too: TypeScript has no node for the chain.
fn require_of(e: &Expression<'_>, points: &dyn Fn(&str) -> bool) -> bool {
    let c = match e {
        Expression::CallExpression(c) => c,
        Expression::ChainExpression(ch) => match &ch.expression {
            ChainElement::CallExpression(c) => c,
            _ => return false,
        },
        _ => return false,
    };
    let Expression::Identifier(id) = &c.callee else {
        return false;
    };
    id.name.as_str() == "require"
        && c.arguments
            .first()
            .and_then(arg_string_like)
            .is_some_and(|s| points(&s))
}

/// `bindingRefs(ts, importer, content, target, name, aliases)`: the
/// references `importer` makes to `name` exported by `target`, or `None`
/// when it binds nothing from `target`.
#[must_use]
pub fn binding_refs(
    importer: &str,
    content: &str,
    target: &str,
    name: &str,
    aliases: &[(String, String)],
) -> Option<Bound> {
    with_tree(importer, content, ScriptKind::of(importer), |t| {
        binding_refs_in(t, importer, content, target, name, aliases)
    })
}

#[allow(clippy::too_many_lines)]
fn binding_refs_in(
    t: &Tree<'_>,
    importer: &str,
    content: &str,
    target: &str,
    name: &str,
    aliases: &[(String, String)],
) -> Option<Bound> {
    let points = |spec: &str| spec_points_at(spec, importer, target, aliases);
    let mut locals: HashSet<String> = HashSet::new();
    let mut modules: HashSet<String> = HashSet::new();
    let mut declared: HashSet<u32> = HashSet::new();
    let mut reexports = false;
    let mut direct: Vec<usize> = Vec::new();
    for i in t.preorder(0) {
        match t.nodes[i].kind {
            AstKind::ImportDeclaration(d) => {
                let Some(specs) = &d.specifiers else { continue };
                if !points(&js_string!(d.source.value)) {
                    continue;
                }
                for s in specs {
                    match s {
                        ImportDeclarationSpecifier::ImportNamespaceSpecifier(n) => {
                            modules.insert(n.local.name.as_str().to_owned());
                        }
                        ImportDeclarationSpecifier::ImportSpecifier(s) => {
                            if export_name(&s.imported) == name {
                                locals.insert(s.local.name.as_str().to_owned());
                                declared.insert(s.local.span.start);
                            }
                        }
                        ImportDeclarationSpecifier::ImportDefaultSpecifier(_) => {}
                    }
                }
            }
            AstKind::ExportAllDeclaration(e) => {
                if e.exported.is_none() && points(&js_string!(e.source.value)) {
                    reexports = true;
                }
            }
            AstKind::ExportFromDeclaration(e) => {
                if points(&js_string!(e.source.value))
                    && e.specifiers.iter().any(|s| export_name(&s.local) == name)
                {
                    reexports = true;
                }
            }
            AstKind::VariableDeclarator(v) => {
                if !v.init.as_ref().is_some_and(|e| require_of(e, &points)) {
                    continue;
                }
                match &v.id {
                    BindingPattern::BindingIdentifier(b) => {
                        modules.insert(b.name.as_str().to_owned());
                    }
                    BindingPattern::ObjectPattern(p) => {
                        for prop in &p.properties {
                            let bound = match &prop.value {
                                BindingPattern::BindingIdentifier(b) => Some(b),
                                BindingPattern::AssignmentPattern(a) => match &a.left {
                                    BindingPattern::BindingIdentifier(b) => Some(b),
                                    _ => None,
                                },
                                _ => None,
                            };
                            let Some(b) = bound else { continue };
                            let key = match (&prop.key, prop.shorthand || prop.computed) {
                                (PropertyKey::StaticIdentifier(k), false) => k.name.as_str(),
                                _ => b.name.as_str(),
                            };
                            if key == name {
                                locals.insert(b.name.as_str().to_owned());
                                declared.insert(b.span.start);
                            }
                        }
                        if let Some(r) = &p.rest {
                            if let BindingPattern::BindingIdentifier(b) = &r.argument {
                                if b.name.as_str() == name {
                                    locals.insert(b.name.as_str().to_owned());
                                    declared.insert(b.span.start);
                                }
                            }
                        }
                    }
                    _ => {}
                }
            }
            AstKind::StaticMemberExpression(m)
                if m.property.name.as_str() == name && require_of(&m.object, &points) =>
            {
                direct.push(i);
            }
            _ => {}
        }
    }
    if locals.is_empty() && modules.is_empty() && direct.is_empty() && !reexports {
        return None;
    }
    let mut sites = direct;
    for i in t.preorder(0) {
        let n = &t.nodes[i];
        if n.tag == Tag::Identifier
            && locals.contains(n.name)
            && !declared.contains(&n.start)
            && !t.is_property_name(i)
        {
            sites.push(i);
        }
        if n.tag == Tag::PropertyAccess && n.name == name {
            let object = match n.kind {
                AstKind::StaticMemberExpression(m) => match &m.object {
                    Expression::Identifier(id) => Some(id.name.as_str()),
                    _ => None,
                },
                AstKind::JSXMemberExpression(m) => match &m.object {
                    JSXMemberExpressionObject::IdentifierReference(id) => Some(id.name.as_str()),
                    _ => None,
                },
                AstKind::TSQualifiedName(q) => match &q.left {
                    TSTypeName::IdentifierReference(id) => Some(id.name.as_str()),
                    _ => None,
                },
                _ => None,
            };
            if object.is_some_and(|o| modules.contains(o)) {
                sites.push(i);
            }
        }
    }
    let lines: Vec<&str> = content.split('\n').collect();
    let refs = sites
        .into_iter()
        .map(|node| {
            let parent = t.parent(node);
            let call = parent.is_some_and(|p| t.tag(p) == Tag::Call && t.is_callee(p, node));
            let site = if call { parent.expect("a call") } else { node };
            let awaited = call.then(|| {
                t.parent(site).is_some_and(|p| match t.tag(p) {
                    Tag::Await | Tag::Return | Tag::VarDecl | Tag::Call | Tag::ImportCall => true,
                    Tag::Arrow => t.arrow_expr_body(p) == Some(t.nodes[site].span()),
                    Tag::PropertyAccess => {
                        matches!(t.nodes[p].name, "then" | "catch" | "finally")
                    }
                    _ => false,
                })
            });
            let mut in_try = false;
            let mut m = t.parent(site);
            while let Some(q) = m {
                if t.is_function_like(q) {
                    break;
                }
                if let AstKind::TryStatement(ts) = t.nodes[q].kind {
                    let b = ts.block.span;
                    let s = t.nodes[site].span();
                    if b.start <= s.start && s.end <= b.end {
                        in_try = true;
                    }
                }
                m = t.parent(q);
            }
            let line = t.line(node);
            let text = lines.get(line - 1).copied().unwrap_or("");
            Ref {
                line,
                call,
                awaited,
                in_try: call.then_some(in_try),
                text: utf16_prefix(js::trim(text), TEXT_CHARS).to_owned(),
            }
        })
        .collect();
    Some(Bound { refs, reexports })
}

// ---------------------------------------------------------------------------
// returnsPromise

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lines_follow_typescript() {
        let src = "a\r\nb\rc\u{2028}d\ne";
        assert_eq!(line_starts(src), [0, 3, 5, 9, 11]);
        // `–` starts with the same byte as U+2028 and ends no line.
        assert_eq!(line_starts("a\u{2013}b\nc"), [0, 6]);
    }

    #[test]
    fn nesting_counts_brackets_outside_strings_and_comments() {
        assert_eq!(nesting_depth("f(a[b{c}])"), 3);
        assert_eq!(nesting_depth("'((((' // ((((\n/* [[[[ */ x"), 0);
        assert_eq!(nesting_depth("`a ${ f(`b ${ g() }`) } c`"), 4);
        assert_eq!(nesting_depth("\"\\\"((\" (x)"), 1);
        // Quotes and brackets in regular expressions and JSX text hide
        // nothing, however many lines repeat them.
        assert_eq!(nesting_depth(&"s = s.replace(/'/g, '');\n".repeat(50)), 1);
        assert_eq!(
            nesting_depth(&"if (/[\"']/.test(s)) { n++; }\n".repeat(50)),
            2
        );
        assert_eq!(nesting_depth(&"x = /[([{]/;\ny = /\\(/;\n".repeat(50)), 0);
        assert_eq!(nesting_depth(&"<p>(you can't)</p>\n".repeat(50)), 1);
        assert_eq!(nesting_depth("a = (b) / (c) / (d)"), 1);
        assert_eq!(nesting_depth("'a\\\n(b' (c)"), 1);
    }

    #[test]
    fn nesting_resumes_where_a_comment_template_or_regex_ends() {
        let cases = [
            // Comments: a line comment at the start, a block comment at the
            // start, one in the middle with a lone `*`, one that never closes,
            // an empty one, and code between two block comments.
            ("// ((\n(a)", 1),
            ("/* (( */ (a)", 1),
            ("x /* a * (( */ (b)", 1),
            ("(a) /* ((", 1),
            ("abc /**/ ((a)) /* */", 2),
            ("x = /* c */ ((a)) / 2", 2),
            // Templates: one that closes, one with no substitution, a `$`
            // without `{`, an escaped backtick, and a closing `}` that ends the
            // substitution while an inner one does not.
            ("`a` (b)", 1),
            ("`((`", 0),
            ("`$ (` (a)", 1),
            ("`a\\` (( ` (b)", 1),
            ("`${a} ((((`", 1),
            ("`${ {a} }` ((a))", 2),
            // A `/` after an operand divides; one after `=` opens a regular
            // expression, which a `/` inside a class does not close.
            ("x = a / ((b)) / 2", 2),
            ("x = /[/(]/;", 0),
            ("x = /\\/(/;", 0),
            // A regular expression ends at its line: one that does not close
            // there is a division.
            ("x = /a\n(b)/", 1),
            // A comment, quote or regular expression the file ends inside.
            ("(a) // ((", 1),
            ("(a) /* (( *", 1),
            // A quote that does not close on its line opens no string.
            ("(a) '((", 2),
            ("x = /((", 2),
        ];
        for (src, depth) in cases {
            assert_eq!(nesting_depth(src), depth, "{src}");
        }
    }

    #[test]
    fn a_file_nested_past_the_limit_is_not_parsed() {
        let refs = |depth: usize| {
            let src = format!(
                "import {{ a }} from './b';\nconst v = {}a{};\n",
                "(".repeat(depth),
                ")".repeat(depth)
            );
            binding_refs("src/a.ts", &src, "src/b.ts", "a", &[]).map(|b| b.refs.len())
        };
        assert_eq!(refs(MAX_NESTING), Some(1));
        assert_eq!(refs(MAX_NESTING + 1), None);
    }

    // Shapes where TypeScript's tree differs from oxc's, with the answers the
    // script gives (TypeScript 6.0.3); `tests/diff_ast_bindings.rs`
    // compares the two directly.
    #[test]
    fn typescript_shapes() {
        let lines = |r: Option<Bound>| r.map(|b| b.refs.iter().map(|x| x.line).collect::<Vec<_>>());
        let heritage = "import * as ns from './b';\nclass X implements ns.Foo {}\ninterface I extends ns.Foo {}\nclass Z implements y.Foo {}\n";
        assert_eq!(
            lines(binding_refs("src/a.ts", heritage, "src/b.ts", "Foo", &[])),
            Some(vec![2, 3])
        );
        let named = "import { Foo } from './b';\nclass Z implements y.Foo {}\n";
        assert_eq!(
            lines(binding_refs("src/a.ts", named, "src/b.ts", "Foo", &[])),
            Some(vec![])
        );
        let optional = "const svc = require?.('./b');\nsvc.Foo();\n";
        assert_eq!(
            lines(binding_refs("src/a.js", optional, "src/b.ts", "Foo", &[])),
            Some(vec![2])
        );
        let ctor = "import { constructor } from './b';\nclass X { constructor() {} }\nclass Z { static constructor() {} }\nconst o = { constructor() {} };\n";
        assert_eq!(
            lines(binding_refs(
                "src/a.ts",
                ctor,
                "src/b.ts",
                "constructor",
                &[]
            )),
            Some(vec![4])
        );
    }

    // More shapes, each answered as TypeScript's tree answers it.
    #[test]
    fn typescript_shapes_of_names_calls_and_specifiers() {
        let refs = |file: &str, src: &str, name: &str| {
            binding_refs(file, src, "src/b.ts", name, &[]).map(|b| {
                b.refs
                    .iter()
                    .map(|r| (r.line, r.call, r.in_try))
                    .collect::<Vec<_>>()
            })
        };
        // A property access under `export default` starts where it is
        // written; only a function declaration takes the `export` in.
        let default = "import * as ns from './b';\nexport default\n  ns.f;\n";
        assert_eq!(refs("src/a.ts", default, "f"), Some(vec![(3, false, None)]));
        // A class element named `'constructor'` is a constructor to
        // TypeScript even when static, and a constructor is not function-like,
        // so the `try` around the class still holds the call.
        let ctor = "import { f } from './b';\ntry {\n  class X { static 'constructor'() { f(); } }\n} catch (e) {}\n";
        assert_eq!(
            refs("src/a.ts", ctor, "f"),
            Some(vec![(3, true, Some(true))])
        );
        // A parenthesized callee is not the call's expression.
        let paren = "import { f } from './b';\n(f)();\n";
        assert_eq!(refs("src/a.ts", paren, "f"), Some(vec![(2, false, None)]));
        // A template with a substitution is not a `require` specifier.
        let template = "const svc = require(`./b${suffix}`);\nsvc.f();\n";
        assert_eq!(refs("src/a.js", template, "f"), None);
    }

    // The expectations of `eval/replay-binding-graph.mjs`, which the script
    // meets; `tests/diff_ast_bindings.rs` compares the two directly.
    const ALIASED: &str = "import { getAccount as fetchAccount } from '@services/auth';\n\nexport async function handle(req) {\n  const a = await fetchAccount(req.id);\n  try {\n    fetchAccount(req.other);\n  } catch (e) {}\n  return a;\n}\n";

    fn aliases() -> Vec<(String, String)> {
        vec![("@services/*".into(), "src/services/*".into())]
    }

    #[test]
    fn replay_binding_graph_import_forms() {
        let r = binding_refs(
            "src/controllers/aliased.ts",
            ALIASED,
            "src/services/auth.ts",
            "getAccount",
            &aliases(),
        )
        .unwrap();
        let at = |l: usize| r.refs.iter().find(|x| x.line == l).cloned();
        assert_eq!(
            at(4).map(|x| (x.call, x.awaited, x.in_try)),
            Some((true, Some(true), Some(false)))
        );
        assert_eq!(
            at(6).map(|x| (x.call, x.awaited, x.in_try)),
            Some((true, Some(false), Some(true)))
        );
        assert!(at(1).is_none());
        let ns = "import * as authSvc from '../services/auth';\n\nexport function poke(id) {\n  authSvc.getAccount(id);\n}\n";
        let r = binding_refs(
            "src/controllers/namespace.ts",
            ns,
            "src/services/auth.ts",
            "getAccount",
            &[],
        )
        .unwrap();
        assert_eq!(
            r.refs.iter().map(|x| (x.line, x.call)).collect::<Vec<_>>(),
            [(4, true)]
        );
        let de = "const {\n  getAccount\n} = require('../services/auth');\n\nexports.run = (id) => getAccount(id);\n";
        let r = binding_refs(
            "src/legacy/destructured.js",
            de,
            "src/services/auth.ts",
            "getAccount",
            &[],
        )
        .unwrap();
        assert_eq!(
            r.refs
                .iter()
                .map(|x| (x.line, x.call, x.awaited))
                .collect::<Vec<_>>(),
            [(5, true, Some(true))]
        );
        let module = "const svc = require('../services/auth');\n\nexports.go = (id) => {\n  svc.getAccount(id);\n};\n";
        let r = binding_refs(
            "src/legacy/module.js",
            module,
            "src/services/auth.ts",
            "getAccount",
            &[],
        )
        .unwrap();
        assert_eq!(
            r.refs
                .iter()
                .map(|x| (x.line, x.awaited))
                .collect::<Vec<_>>(),
            [(4, Some(false))]
        );
        let collision = "import { getAccount } from './elsewhere';\n\nexport const unrelated = () => getAccount(9);\n";
        assert_eq!(
            binding_refs(
                "src/other/collision.ts",
                collision,
                "src/services/auth.ts",
                "getAccount",
                &[]
            ),
            None
        );
        let barrel = binding_refs(
            "src/services/index.ts",
            "export { getAccount } from './auth';\n",
            "src/services/auth.ts",
            "getAccount",
            &[],
        )
        .unwrap();
        assert!(barrel.reexports && barrel.refs.is_empty());
        let then = "import { getAccount } from './auth';\ngetAccount(1)?.then(f);\nconst x = a?.b(getAccount(2));\n";
        let r = binding_refs(
            "src/services/t.ts",
            then,
            "src/services/auth.ts",
            "getAccount",
            &[],
        )
        .unwrap();
        assert_eq!(
            r.refs.iter().map(|x| x.awaited).collect::<Vec<_>>(),
            [Some(true), Some(true)]
        );
    }
}
