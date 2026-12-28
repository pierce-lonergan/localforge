//! Pull definitions and calls out of one source file.

use super::resolve::{file_parts, is_index};
use crate::scrub::scrub;
use std::collections::{HashMap, HashSet};
use std::ops::ControlFlow;
use std::time::{Duration, Instant};
use tree_sitter::{Language, Node, ParseOptions, ParseState, Parser, Tree};

/// A file that needs longer than this is listed without its symbols.
const PARSE_LIMIT: Duration = Duration::from_secs(5);
const MAX_SIGNATURE: usize = 160;
const MAX_NAME: usize = 120;
const MAX_NESTING: usize = 32;
/// Imports of one name in one scope that are followed.
const MAX_IMPORTS: usize = 4;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(super) enum Lang {
    Rust,
    Python,
    JavaScript,
    TypeScript,
    Tsx,
}

impl Lang {
    pub(super) fn of(path: &str) -> Option<Self> {
        Some(match path.rsplit_once('.')?.1 {
            "rs" => Self::Rust,
            "py" | "pyi" => Self::Python,
            "js" | "jsx" | "mjs" | "cjs" => Self::JavaScript,
            "ts" | "mts" | "cts" => Self::TypeScript,
            "tsx" => Self::Tsx,
            _ => return None,
        })
    }

    /// Languages that can call each other directly.
    pub(super) fn family(self) -> Self {
        match self {
            Self::TypeScript | Self::Tsx => Self::JavaScript,
            other => other,
        }
    }

    fn grammar(self) -> Language {
        match self {
            Self::Rust => tree_sitter_rust::LANGUAGE.into(),
            Self::Python => tree_sitter_python::LANGUAGE.into(),
            Self::JavaScript => tree_sitter_javascript::LANGUAGE.into(),
            Self::TypeScript => tree_sitter_typescript::LANGUAGE_TYPESCRIPT.into(),
            Self::Tsx => tree_sitter_typescript::LANGUAGE_TSX.into(),
        }
    }
}

#[derive(Debug)]
pub(super) struct Symbol {
    pub id: usize,
    pub name: String,
    pub qualified: String,
    pub kind: &'static str,
    pub start: usize,
    pub end: usize,
    pub signature: String,
    /// Defined inside a function, so code elsewhere cannot name it.
    pub local: bool,
    /// The default export of its file, so an import can give it any name.
    pub default: bool,
    /// A TypeScript signature without a body, which may be one of several overloads.
    bodiless: bool,
}

impl Symbol {
    /// All that a call in another file can depend on.
    pub(super) fn key(&self) -> (String, String, bool, bool) {
        (self.qualified.clone(), self.kind.to_owned(), self.local, self.default)
    }
}

/// What the call site says about its target.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Form {
    /// `name()` with a name the file does not import.
    Bare,
    /// `a::name()`, `module.name()` or an imported name.
    Path,
    /// `self.name()`. The path is the enclosing type, then the name.
    Own,
    /// `value.name()`, where the type of the value is not known.
    Method,
    Macro,
    /// `super().name()`. The path is the class that makes the call, then the name.
    Super,
    /// A Python name that the file neither defines nor imports, such as `open`.
    Builtin,
}

#[derive(Debug)]
pub(super) struct Call {
    /// Id of the symbol that contains the call, if any.
    pub caller: Option<usize>,
    pub form: Form,
    /// The last part is the name. A leading "" starts the path at the workspace root.
    pub path: Vec<String>,
    pub line: usize,
    scope: usize,
}

#[derive(Debug, Default)]
pub(super) struct Parsed {
    pub symbols: Vec<Symbol>,
    pub calls: Vec<Call>,
    /// Some of the file could not be parsed.
    pub partial: bool,
}

pub(super) fn extract(path: &str, lang: Lang, src: &str) -> Parsed {
    let Some(tree) = parse(lang, src) else {
        return Parsed { partial: true, ..Parsed::default() };
    };
    let mut walk = Walk {
        src,
        lang: lang.family(),
        dir: path.split('/').rev().skip(1).map(str::to_owned).collect(),
        file: file_parts(path).pop().unwrap_or_default(),
        frames: vec![Frame { depth: usize::MAX, place: Place::Module, caller: None, owner: None, names: 0, locals: vec![], scope: 0 }],
        names: vec![],
        scopes: vec![usize::MAX],
        locals: HashMap::new(),
        imports: HashMap::new(),
        constants: HashSet::new(),
        loops: HashMap::new(),
        defaults: HashSet::new(),
        import_all: false,
        out: Parsed { partial: tree.root_node().has_error(), ..Parsed::default() },
    };
    walk.dir.reverse();
    walk.run(&tree);
    walk.finish()
}

fn parse(lang: Lang, src: &str) -> Option<Tree> {
    let mut parser = Parser::new();
    parser.set_language(&lang.grammar()).ok()?;
    let start = Instant::now();
    let mut watch = |_: &ParseState| {
        if start.elapsed() > PARSE_LIMIT { ControlFlow::Break(()) } else { ControlFlow::Continue(()) }
    };
    let bytes = src.as_bytes();
    let options = ParseOptions::new().progress_callback(&mut watch);
    parser.parse_with_options(&mut |at, _| bytes.get(at..).unwrap_or_default(), None, Some(options))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Place {
    /// A file, `mod` or namespace.
    Module,
    /// A class, trait, impl block or object.
    Type,
    /// Inside a function or an initial value.
    Code,
}

/// One open scope while walking down the tree.
struct Frame {
    depth: usize,
    place: Place,
    caller: Option<usize>,
    /// Which of the open names is the type that `self` refers to.
    owner: Option<usize>,
    /// How many names were open before this scope.
    names: usize,
    locals: Vec<String>,
    /// Index in `Walk::scopes`.
    scope: usize,
}

struct Walk<'s> {
    src: &'s str,
    lang: Lang,
    /// Folder of the file, one part per entry.
    dir: Vec<String>,
    /// File name without its extension.
    file: String,
    frames: Vec<Frame>,
    names: Vec<String>,
    /// For every scope so far, the last scope inside it.
    scopes: Vec<usize>,
    /// Local names in open scopes. A call through one of them has no known target.
    locals: HashMap<String, usize>,
    /// Local name to the scopes that import it and the full paths it comes from.
    imports: HashMap<String, Vec<(usize, Vec<String>)>>,
    constants: HashSet<String>,
    /// Names of a Rust `for` loop, by the id of its body. They do not exist before that.
    loops: HashMap<usize, Vec<String>>,
    /// Names that a JavaScript file exports as its default.
    defaults: HashSet<String>,
    /// `from a import *` can bring in any name.
    import_all: bool,
    out: Parsed,
}

impl<'s> Walk<'s> {
    /// Visit every node without recursion, since broken files can nest very deeply.
    fn run(&mut self, tree: &Tree) {
        let mut cursor = tree.walk();
        let mut depth = 0;
        loop {
            if self.enter(cursor.node(), depth) && cursor.goto_first_child() {
                depth += 1;
                continue;
            }
            loop {
                self.leave(cursor.node(), depth);
                if cursor.goto_next_sibling() {
                    break;
                }
                if !cursor.goto_parent() {
                    return;
                }
                depth -= 1;
            }
        }
    }

    /// Returns whether to look inside the node.
    fn enter(&mut self, n: Node, depth: usize) -> bool {
        if !n.is_named() {
            return false;
        }
        let inside = match self.lang {
            Lang::Rust => self.rust(n, depth),
            Lang::Python => self.python(n, depth),
            _ => self.javascript(n, depth),
        };
        if let Some((field, false)) = binding(self.lang, n.kind()) {
            self.bind(n, field);
        }
        inside
    }

    fn leave(&mut self, n: Node, depth: usize) {
        let mut defined = false;
        while self.frames.last().is_some_and(|f| f.depth == depth) {
            let f = self.frames.pop().expect("checked above");
            self.scopes[f.scope] = self.scopes.len() - 1;
            self.names.truncate(f.names);
            defined |= f.caller != self.top().caller;
            for name in f.locals {
                if let Some(count) = self.locals.get_mut(&name) {
                    *count -= 1;
                }
            }
        }
        if let (Some((field, true)), false) = (binding(self.lang, n.kind()), defined) {
            self.bind(n, field);
        }
    }

    // ---- scopes and definitions ----

    fn top(&self) -> &Frame {
        self.frames.last().expect("the file itself is always open")
    }

    fn open(&mut self, depth: usize, place: Place) {
        let (caller, owner) = (self.top().caller, self.top().owner);
        let scope = self.scopes.len();
        self.scopes.push(usize::MAX);
        self.frames.push(Frame { depth, place, caller, owner, names: self.names.len(), locals: vec![], scope });
    }

    /// Open a scope whose name is added to everything inside it.
    fn open_named(&mut self, depth: usize, place: Place, name: String) {
        self.open(depth, place);
        self.names.push(clean(name));
        if place == Place::Type {
            let owner = Some(self.names.len() - 1);
            self.frames.last_mut().expect("just opened").owner = owner;
        }
    }

    /// Record a definition and open its scope. `cut` is where its body starts.
    fn define(&mut self, n: Node, depth: usize, name: &str, kind: &'static str, place: Place, cut: Option<Node>) {
        let odd = |c: char| c.is_whitespace() || "./:\\".contains(c);
        if name.is_empty() || name.len() > MAX_NAME || name.contains(odd) || self.names.len() >= MAX_NESTING {
            return;
        }
        let id = self.out.symbols.len();
        let local = self.top().place == Place::Code;
        self.open_named(depth, place, name.to_owned());
        let separator = if self.lang == Lang::Rust { "::" } else { "." };
        self.out.symbols.push(Symbol {
            id,
            name: self.names.last().cloned().unwrap_or_default(),
            qualified: self.names.join(separator),
            kind,
            start: n.start_position().row + 1,
            end: n.end_position().row + 1,
            signature: signature(self.src, n, cut),
            local,
            default: false,
            bodiless: matches!(n.kind(), "function_signature" | "method_signature" | "abstract_method_signature"),
        });
        if place != Place::Module {
            self.frames.last_mut().expect("just opened").caller = Some(id);
        }
    }

    /// Define a node that has the usual `name` and `body` fields.
    fn define_plain(&mut self, n: Node, depth: usize, kind: &'static str, place: Place) {
        if let Some(name) = n.child_by_field_name("name") {
            let body = n.child_by_field_name("body");
            self.define(n, depth, unquote(self.text(name)), kind, place, body);
        }
    }

    fn text(&self, n: Node) -> &'s str {
        self.src.get(n.byte_range()).unwrap_or_default()
    }

    /// Remember the local names that a parameter list or pattern introduces.
    fn bind(&mut self, n: Node, field: &str) {
        let pattern = if field.is_empty() { Some(n) } else { n.child_by_field_name(field) };
        if self.top().place == Place::Code {
            self.add_locals(pattern.map(|p| bound_names(self.src, p)).unwrap_or_default());
        }
    }

    fn add_locals(&mut self, names: Vec<String>) {
        for name in names {
            *self.locals.entry(name.clone()).or_default() += 1;
            self.frames.last_mut().expect("the file itself is always open").locals.push(name);
        }
    }

    fn is_local(&self, name: &str) -> bool {
        self.locals.get(name).is_some_and(|n| *n > 0)
    }

    /// An import counts in the scope that holds it and in the scopes inside that one.
    fn import(&mut self, name: String, path: Vec<String>) {
        let scope = self.top().scope;
        self.imports.entry(name).or_default().push((scope, path));
    }

    /// The paths of `name` in the nearest scope around `at` that imports it. There can be
    /// several, as in `try: from a import x` with another module after `except`.
    fn imported(&self, name: &str, at: usize) -> Vec<Vec<String>> {
        let all = self.imports.get(name).map_or(&[][..], Vec::as_slice);
        let around = |s: &usize| *s <= at && at <= self.scopes[*s];
        let nearest = all.iter().map(|(s, _)| *s).filter(around).max();
        let paths = all.iter().filter(|(s, _)| Some(*s) == nearest).map(|(_, p)| p.clone());
        paths.take(MAX_IMPORTS).collect()
    }

    // ---- calls ----

    fn call(&mut self, at: Node, form: Form, path: Vec<String>) {
        if path.last().is_some_and(|name| !name.is_empty() && name.len() <= MAX_NAME) {
            let line = at.start_position().row + 1;
            let path = path.into_iter().map(clean).collect();
            self.out.calls.push(Call { caller: self.top().caller, form, path, line, scope: self.top().scope });
        }
    }

    fn bare(&mut self, at: Node) {
        let name = self.text(at);
        let prelude = self.lang == Lang::Rust && matches!(name, "Some" | "Ok" | "Err");
        if !prelude && !self.is_local(name) {
            self.call(at, Form::Bare, vec![name.to_owned()]);
        }
    }

    fn method(&mut self, at: Node, own: bool) {
        let name = self.text(at).to_owned();
        match self.top().owner.and_then(|i| self.names.get(i)).filter(|_| own) {
            Some(owner) => self.call(at, Form::Own, vec![owner.clone(), name]),
            None => self.call(at, Form::Method, vec![name]),
        }
    }

    /// Fill in imports, which can come after the code that uses them.
    fn finish(mut self) -> Parsed {
        // Not every scope is a symbol, so take the outermost part of each name.
        let top: HashSet<&str> = self.out.symbols.iter().filter_map(|s| s.qualified.split('.').next()).collect();
        let defined: HashSet<&str> = self.out.symbols.iter().map(|s| s.name.as_str()).collect();
        let mut calls = std::mem::take(&mut self.out.calls);
        let mut more = Vec::new();
        for c in &mut calls {
            if !matches!(c.form, Form::Bare | Form::Path) {
                continue;
            }
            let root = c.path[0].clone();
            let from = self.imported(&root, c.scope);
            if !from.is_empty() {
                c.form = Form::Path;
                let mut paths = from.into_iter().map(|p| through(self.lang, p, &c.path)).collect::<Vec<_>>().into_iter();
                let first = paths.next();
                // One call can only be listed once for each path it may take.
                more.extend(paths.map(|path| Call { path, ..*c }));
                c.path = first.unwrap_or_default();
            } else if c.form == Form::Bare && self.lang == Lang::Python {
                if !self.import_all && !defined.contains(root.as_str()) {
                    c.form = Form::Builtin;
                }
            } else if c.form == Form::Path
                && self.lang != Lang::Rust
                && !root.starts_with(char::is_uppercase)
                && !top.contains(root.as_str())
            {
                // Some object that this file got from elsewhere.
                c.path.drain(..c.path.len() - 1);
                c.form = Form::Method;
            }
        }
        calls.append(&mut more);
        for s in &mut self.out.symbols {
            s.default = s.name == s.qualified && self.defaults.contains(&s.name);
        }
        // Of several TypeScript overloads keep the one with a body, or else the first.
        let mut seen: HashSet<String> =
            self.out.symbols.iter().filter(|s| !s.bodiless).map(|s| s.qualified.clone()).collect();
        self.out.symbols.retain(|s| !s.bodiless || seen.insert(s.qualified.clone()));
        self.out.calls = calls;
        self.out
    }

    // ---- Rust ----

    fn rust(&mut self, n: Node, depth: usize) -> bool {
        match n.kind() {
            "function_item" | "function_signature_item" => {
                let kind = match self.top().place {
                    Place::Type if takes_self(n) => "method",
                    Place::Type => "associated fn",
                    _ => "function",
                };
                self.define_plain(n, depth, kind, Place::Code);
            }
            "struct_item" => self.define_plain(n, depth, "struct", Place::Type),
            "enum_item" => self.define_plain(n, depth, "enum", Place::Type),
            "union_item" => self.define_plain(n, depth, "union", Place::Type),
            "trait_item" => self.define_plain(n, depth, "trait", Place::Type),
            "type_item" | "associated_type" => self.define_plain(n, depth, "type", Place::Type),
            "const_item" => self.define_value(n, depth, "const"),
            "static_item" => self.define_value(n, depth, "static"),
            "macro_definition" => {
                if let Some(name) = n.child_by_field_name("name") {
                    self.define(n, depth, self.text(name), "macro", Place::Code, name.next_sibling());
                }
            }
            "mod_item" if n.child_by_field_name("body").is_some() => {
                self.define_plain(n, depth, "module", Place::Module);
            }
            "impl_item" => {
                let name = n.child_by_field_name("type").map_or("impl", |t| self.type_name(t));
                self.open_named(depth, Place::Type, name.to_owned());
            }
            "closure_expression" | "match_arm" | "if_expression" | "while_expression" => self.open(depth, Place::Code),
            "for_expression" => {
                if let (Some(p), Some(body)) = (n.child_by_field_name("pattern"), n.child_by_field_name("body")) {
                    self.loops.insert(body.id(), bound_names(self.src, p));
                }
            }
            "block" => {
                self.open(depth, Place::Code);
                let names = self.loops.remove(&n.id()).unwrap_or_default();
                self.add_locals(names);
            }
            "call_expression" => self.rust_call(n),
            "macro_invocation" => {
                if let Some(m) = n.child_by_field_name("macro") {
                    let m = m.child_by_field_name("name").unwrap_or(m);
                    self.call(m, Form::Macro, vec![self.text(m).to_owned()]);
                }
            }
            "token_tree" => self.rust_tokens(n),
            "use_declaration" => {
                if let Some(tree) = n.child_by_field_name("argument") {
                    self.rust_use(tree, &[], 0);
                }
                return false;
            }
            "attribute_item" | "inner_attribute_item" => return false,
            _ => {}
        }
        true
    }

    fn define_value(&mut self, n: Node, depth: usize, kind: &'static str) {
        if let Some(name) = n.child_by_field_name("name") {
            let cut = n.child_by_field_name("value").filter(|v| spans_lines(*v));
            self.define(n, depth, self.text(name), kind, Place::Code, cut);
        }
    }

    /// `Foo` for `Foo<T>`, `&Foo`, `a::Foo` and `dyn Foo`.
    fn type_name(&self, mut n: Node) -> &'s str {
        for _ in 0..MAX_NESTING {
            let inner = match n.kind() {
                "type_identifier" | "primitive_type" => return self.text(n),
                "scoped_type_identifier" => n.child_by_field_name("name"),
                "dynamic_type" => n.child_by_field_name("trait"),
                _ => n.child_by_field_name("type"),
            };
            let Some(inner) = inner else { break };
            n = inner;
        }
        "impl"
    }

    fn rust_call(&mut self, n: Node) {
        let Some(mut f) = n.child_by_field_name("function") else { return };
        if f.kind() == "generic_function" {
            f = f.child_by_field_name("function").unwrap_or(f);
        }
        match f.kind() {
            "identifier" => self.bare(f),
            "scoped_identifier" => {
                let path = self.rust_path(f);
                self.rust_scoped(f.child_by_field_name("name").unwrap_or(f), path);
            }
            "field_expression" => {
                let own = f.child_by_field_name("value").is_some_and(|v| v.kind() == "self");
                if let Some(name) = f.child_by_field_name("field").filter(|f| f.kind() == "field_identifier") {
                    self.method(name, own);
                }
            }
            _ => {}
        }
    }

    fn rust_scoped(&mut self, at: Node, path: Vec<String>) {
        if path.len() == 2 && path[0] == "Self" {
            self.method(at, true);
        } else {
            let path = self.rust_rooted(path);
            self.call(at, Form::Path, path);
        }
    }

    /// `crate::a`, `self::a` and `super::a` as a path from the workspace root.
    fn rust_rooted(&self, path: Vec<String>) -> Vec<String> {
        let lead = path.iter().take_while(|p| matches!(p.as_str(), "crate" | "$crate" | "self" | "super")).count();
        if lead == 0 {
            return path;
        }
        let mut base = self.dir.clone();
        let own_crate = self.dir.last().is_some_and(|d| matches!(d.as_str(), "tests" | "examples" | "benches" | "bin"));
        let in_crate = path[0].ends_with("crate");
        if !is_index(&self.file) && (own_crate || !in_crate) {
            base.push(self.file.clone());
        }
        if !in_crate {
            let modules = self.frames[1..].iter().filter(|f| f.place == Place::Module);
            base.extend(modules.filter_map(|f| self.names.get(f.names).cloned()));
            base.truncate(base.len().saturating_sub(path[..lead].iter().filter(|p| *p == "super").count()));
        } else if let Some(src) = base.iter().rposition(|d| d == "src").filter(|_| !own_crate) {
            base.truncate(src + 1);
        }
        [&[String::new()], base.as_slice(), &path[lead..]].concat()
    }

    fn rust_path(&self, mut n: Node) -> Vec<String> {
        let mut path = Vec::new();
        for _ in 0..MAX_NESTING {
            let next = match n.kind() {
                "scoped_identifier" | "scoped_type_identifier" => {
                    path.extend(n.child_by_field_name("name").map(|p| self.text(p).to_owned()));
                    n.child_by_field_name("path")
                }
                "bracketed_type" => n.named_child(0),
                "generic_type" | "generic_type_with_turbofish" | "qualified_type" => n.child_by_field_name("type"),
                _ => {
                    path.push(self.text(n).to_owned());
                    None
                }
            };
            let Some(next) = next else { break };
            n = next;
        }
        path.reverse();
        path
    }

    /// Macro arguments are plain tokens to the parser, so look for `name(` in them.
    fn rust_tokens(&mut self, n: Node) {
        let tokens: Vec<Node> = n.children(&mut n.walk()).collect();
        let kind = |i: Option<usize>| i.and_then(|i| tokens.get(i)).map_or("", |t| t.kind());
        for (i, pair) in tokens.windows(2).enumerate() {
            if pair[0].kind() != "identifier" {
                continue;
            }
            if pair[1].kind() == "!" && kind(Some(i + 2)) == "token_tree" {
                self.call(pair[0], Form::Macro, vec![self.text(pair[0]).to_owned()]);
            }
            if pair[1].kind() != "token_tree" || !self.text(pair[1]).starts_with('(') {
                continue;
            }
            match kind(i.checked_sub(1)) {
                "." => {
                    let own = kind(i.checked_sub(2)) == "self" && kind(i.checked_sub(3)) != ".";
                    self.method(pair[0], own);
                }
                "::" => {
                    let mut path = vec![self.text(pair[0]).to_owned()];
                    let mut at = i;
                    while at >= 2 && tokens[at - 1].kind() == "::" {
                        at -= 2;
                        path.push(self.text(tokens[at]).to_owned());
                    }
                    path.reverse();
                    self.rust_scoped(pair[0], path);
                }
                "fn" => {}
                _ => self.bare(pair[0]),
            }
        }
    }

    fn rust_use(&mut self, n: Node, before: &[String], level: usize) {
        if level > MAX_NESTING {
            return;
        }
        let join = |rest: Vec<String>| [before, &rest].concat();
        match n.kind() {
            "use_list" => {
                for item in n.named_children(&mut n.walk()) {
                    self.rust_use(item, before, level + 1);
                }
            }
            "scoped_use_list" => {
                let base = join(n.child_by_field_name("path").map(|p| self.rust_path(p)).unwrap_or_default());
                if let Some(list) = n.child_by_field_name("list") {
                    self.rust_use(list, &base, level + 1);
                }
            }
            "use_as_clause" => {
                if let (Some(p), Some(alias)) = (n.child_by_field_name("path"), n.child_by_field_name("alias")) {
                    let mut path = join(self.rust_path(p));
                    // `use a::{self as b}` names the module itself.
                    path.truncate(path.iter().rposition(|p| p != "self").map_or(1, |i| i + 1));
                    self.import(self.text(alias).to_owned(), self.rust_rooted(path));
                }
            }
            "self" => {
                if let Some(name) = before.last() {
                    self.import(name.clone(), self.rust_rooted(before.to_vec()));
                }
            }
            "identifier" | "scoped_identifier" => {
                let path = join(self.rust_path(n));
                self.import(path.last().cloned().unwrap_or_default(), self.rust_rooted(path));
            }
            _ => {}
        }
    }

    // ---- Python ----

    fn python(&mut self, n: Node, depth: usize) -> bool {
        match n.kind() {
            "function_definition" => {
                let kind = if self.top().place == Place::Type { "method" } else { "function" };
                self.define_plain(n, depth, kind, Place::Code);
            }
            "class_definition" => self.define_plain(n, depth, "class", Place::Type),
            "assignment" if self.top().place == Place::Module => {
                let left = n.child_by_field_name("left").filter(|l| l.kind() == "identifier");
                if let Some(name) = left.map(|l| self.text(l)).filter(|l| self.constants.insert((*l).to_owned())) {
                    let cut = n.child_by_field_name("right").filter(|v| spans_lines(*v));
                    self.define(n, depth, name, "const", Place::Code, cut);
                }
            }
            // `@cached` calls `cached`. With arguments it holds a normal call.
            "decorator" => {
                if let Some(f) = n.named_child(0).filter(|f| f.kind() != "call") {
                    self.dotted_call(f, "attribute");
                }
            }
            "lambda" => self.open(depth, Place::Code),
            "list_comprehension" | "set_comprehension" | "dictionary_comprehension" | "generator_expression" => {
                self.open(depth, Place::Code);
                // The loop names come after the expression that uses them.
                for part in n.named_children(&mut n.walk()).filter(|c| c.kind() == "for_in_clause") {
                    self.bind(part, "left");
                }
            }
            "call" => {
                if let Some(f) = n.child_by_field_name("function") {
                    self.dotted_call(f, "attribute");
                }
            }
            "import_statement" => {
                for item in n.children_by_field_name("name", &mut n.walk()) {
                    let (path, alias) = self.python_name(item);
                    match alias {
                        Some(a) => self.import(a, path),
                        None => self.import(path[0].clone(), path[..1].to_vec()),
                    }
                }
                return false;
            }
            "import_from_statement" => {
                let module = n.child_by_field_name("module_name").map_or("", |m| self.text(m));
                let base = self.python_module(module);
                self.import_all |= n.named_children(&mut n.walk()).any(|c| c.kind() == "wildcard_import");
                for item in n.children_by_field_name("name", &mut n.walk()) {
                    let (path, alias) = self.python_name(item);
                    let name = alias.unwrap_or_else(|| path[0].clone());
                    self.import(name, [base.as_slice(), &path].concat());
                }
                return false;
            }
            _ => {}
        }
        true
    }

    fn python_name(&self, n: Node) -> (Vec<String>, Option<String>) {
        let name = n.child_by_field_name("name").unwrap_or(n);
        let alias = n.child_by_field_name("alias").map(|a| self.text(a).to_owned());
        (self.text(name).split('.').map(|p| p.trim().to_owned()).collect(), alias)
    }

    /// `.a` is next to this file, `..a` is one folder up, and `a` can be anywhere.
    fn python_module(&self, module: &str) -> Vec<String> {
        let name = module.trim_start_matches('.');
        let parts = name.split('.').map(str::trim).filter(|p| !p.is_empty()).map(str::to_owned);
        match module.len() - name.len() {
            0 => parts.collect(),
            dots => self.above(dots - 1).into_iter().chain(parts).collect(),
        }
    }

    /// The folder `levels` above this file, as a path from the workspace root.
    fn above(&self, levels: usize) -> Vec<String> {
        let keep = self.dir.len().saturating_sub(levels);
        std::iter::once(String::new()).chain(self.dir[..keep].iter().cloned()).collect()
    }

    /// `name()` and `a.b.name()` in Python and JavaScript.
    fn dotted_call(&mut self, f: Node, field: &str) {
        if f.kind() == "identifier" {
            return self.bare(f);
        }
        let (Some(name), Some(object)) = (f.child_by_field_name(field), f.child_by_field_name("object")) else {
            return;
        };
        let mut path = vec![self.text(name).to_owned()];
        let mut base = object;
        while let (true, Some(part), Some(next)) = (
            base.kind() == f.kind() && path.len() < MAX_NESTING,
            base.child_by_field_name(field),
            base.child_by_field_name("object"),
        ) {
            path.push(self.text(part).to_owned());
            base = next;
        }
        let root = self.text(base);
        let python_super = |b: Node| b.child_by_field_name("function").is_some_and(|f| self.text(f) == "super");
        let is_super = base.id() == object.id() && (base.kind() == "super" || base.kind() == "call" && python_super(base));
        if let Some(owner) = self.top().owner.and_then(|i| self.names.get(i)).filter(|_| is_super) {
            return self.call(name, Form::Super, vec![owner.clone(), self.text(name).to_owned()]);
        }
        let own = base.kind() == "this" || self.lang == Lang::Python && matches!(root, "self" | "cls");
        if base.kind() == "identifier" && !own && !self.is_local(root) {
            path.push(root.to_owned());
            path.reverse();
            self.call(name, Form::Path, path);
        } else {
            self.method(name, own && base.id() == object.id());
        }
    }

    // ---- JavaScript and TypeScript ----

    fn javascript(&mut self, n: Node, depth: usize) -> bool {
        match n.kind() {
            "function_declaration" | "generator_function_declaration" | "function_signature" => {
                self.define_plain(n, depth, "function", Place::Code);
            }
            "class_declaration" | "abstract_class_declaration" | "class" => {
                self.define_plain(n, depth, "class", Place::Type);
            }
            "interface_declaration" => self.define_plain(n, depth, "interface", Place::Type),
            "enum_declaration" => self.define_plain(n, depth, "enum", Place::Type),
            "type_alias_declaration" => self.define_plain(n, depth, "type", Place::Type),
            "internal_module" | "module" => {
                let Some(name) = n.child_by_field_name("name") else { return true };
                let mut name = self.text(name);
                // `namespace A.B {}` is short for one inside the other.
                while let Some((outer, rest)) = name.split_once('.').filter(|_| !name.starts_with(['"', '\''])) {
                    self.open_named(depth, Place::Module, outer.trim().to_owned());
                    name = rest.trim();
                }
                self.define(n, depth, unquote(name), "module", Place::Module, n.child_by_field_name("body"));
            }
            "pair" if self.top().place == Place::Type && n.child_by_field_name("value").is_some_and(|v| v.kind() == "object") => {
                let key = n.child_by_field_name("key").map_or("", |k| unquote(self.text(k)));
                self.open_named(depth, Place::Type, key.to_owned());
            }
            "method_definition" | "method_signature" | "abstract_method_signature" => {
                self.define_plain(n, depth, "method", Place::Code);
            }
            "field_definition" => self.define_member(n, depth, "property"),
            "public_field_definition" => self.define_member(n, depth, "name"),
            "pair" => self.define_member(n, depth, "key"),
            "variable_declarator" => self.declarator(n, depth),
            "assignment_expression" if self.top().place == Place::Module => self.assigned_function(n, depth),
            "export_statement" if n.children(&mut n.walk()).any(|c| c.kind() == "default") => {
                self.export_default(n.child_by_field_name("value").or(n.child_by_field_name("declaration")));
            }
            "export_specifier" if n.child_by_field_name("alias").is_some_and(|a| self.text(a) == "default") => {
                self.export_default(n.child_by_field_name("name"));
            }
            "arrow_function" | "function_expression" | "generator_function" | "for_statement"
            | "for_in_statement" | "catch_clause" => self.open(depth, Place::Code),
            // Names in a type, as in `(url: string) => void`, are not variables.
            "function_type" | "constructor_type" | "call_signature" | "construct_signature" => {
                self.open(depth, Place::Code);
            }
            // The braces of a namespace are not a new scope.
            "statement_block" if self.top().place != Place::Module || self.top().depth.wrapping_add(1) != depth => {
                self.open(depth, Place::Code);
            }
            "call_expression" => {
                let f = n.child_by_field_name("function");
                if let Some(f) = f.filter(|f| self.text(*f) != "require") {
                    self.dotted_call(f, "property");
                }
            }
            "new_expression" => {
                if let Some(f) = n.child_by_field_name("constructor") {
                    self.dotted_call(f, "property");
                }
            }
            "decorator" => {
                if let Some(f) = n.named_child(0).filter(|f| f.kind() != "call_expression") {
                    self.dotted_call(f, "property");
                }
            }
            // `<Button/>` runs the function or class called Button. `<div>` is plain HTML.
            "jsx_opening_element" | "jsx_self_closing_element" => {
                let name = n.child_by_field_name("name");
                if let Some(f) = name.filter(|f| f.kind() != "identifier" || self.text(*f).starts_with(char::is_uppercase)) {
                    self.dotted_call(f, "property");
                }
            }
            "import_statement" => {
                self.js_import(n);
                return false;
            }
            _ => {}
        }
        true
    }

    /// A class field or object entry that holds a function.
    fn define_member(&mut self, n: Node, depth: usize, field: &str) {
        let value = n.child_by_field_name("value").filter(is_function);
        if let (Some(name), Some(value)) = (n.child_by_field_name(field), value) {
            let body = value.child_by_field_name("body");
            self.define(n, depth, unquote(self.text(name)), "method", Place::Code, body);
        }
    }

    fn declarator(&mut self, n: Node, depth: usize) {
        let Some(name) = n.child_by_field_name("name") else { return };
        let value = n.child_by_field_name("value");
        if let Some(source) = value.and_then(|v| self.required(v)) {
            return self.js_require(name, &source);
        }
        if name.kind() != "identifier" {
            return;
        }
        let body = value.and_then(|v| v.child_by_field_name("body"));
        let long = value.filter(|v| spans_lines(*v));
        let (kind, place, cut) = match value {
            Some(v) if is_function(&v) => ("function", Place::Code, body),
            Some(v) if v.kind() == "class" => ("class", Place::Type, body),
            _ if self.top().place != Place::Module => return,
            Some(v) if v.kind() == "object" => ("const", Place::Type, long),
            _ => ("const", Place::Code, long),
        };
        self.define(n, depth, self.text(name), kind, place, cut);
    }

    /// Remember the name of an exported definition or variable.
    fn export_default(&mut self, value: Option<Node>) {
        let name = value.and_then(|v| if v.kind() == "identifier" { Some(v) } else { v.child_by_field_name("name") });
        self.defaults.extend(name.map(|n| self.text(n).to_owned()));
    }

    /// `exports.run = function () {}` and `Foo.prototype.run = () => {}`.
    fn assigned_function(&mut self, n: Node, depth: usize) {
        let (Some(left), Some(right)) = (n.child_by_field_name("left"), n.child_by_field_name("right")) else {
            return;
        };
        if self.text(left) == "module.exports" {
            self.export_default(Some(right));
        }
        let mut parts: Vec<&str> = self.text(left).split('.').map(str::trim).collect();
        parts.retain(|p| !matches!(*p, "module" | "exports" | "prototype" | "window" | "globalThis"));
        if !is_function(&right) || parts.len() > 2 {
            return;
        }
        // `module.exports = function name() {}` has its name on the right.
        let named = || right.child_by_field_name("name").map(|n| self.text(n));
        let Some(name) = parts.pop().or_else(named) else { return };
        let kind = if parts.is_empty() { "function" } else { "method" };
        if let Some(owner) = parts.pop() {
            self.open_named(depth, Place::Type, owner.to_owned());
        }
        self.define(n, depth, name, kind, Place::Code, right.child_by_field_name("body"));
    }

    fn js_import(&mut self, n: Node) {
        let Some(source) = n.child_by_field_name("source") else { return };
        let from = self.js_module(unquote(self.text(source)));
        let clause = n.named_children(&mut n.walk()).find(|c| c.kind() == "import_clause");
        for part in clause.into_iter().flat_map(|c| c.named_children(&mut c.walk()).collect::<Vec<_>>()) {
            match part.kind() {
                "identifier" => {
                    let name = self.text(part).to_owned();
                    self.import(name.clone(), [from.as_slice(), &["default".to_owned(), name]].concat());
                }
                "namespace_import" => {
                    if let Some(name) = part.named_child(0) {
                        self.js_module_as(&from, name);
                    }
                }
                _ => {
                    for item in part.named_children(&mut part.walk()) {
                        if let Some(name) = item.child_by_field_name("name") {
                            self.js_named(&from, name, item.child_by_field_name("alias").unwrap_or(name));
                        }
                    }
                }
            }
        }
    }

    fn js_named(&mut self, from: &[String], name: Node, local: Node) {
        let path = [from, &[self.text(name).to_owned()]].concat();
        self.import(self.text(local).to_owned(), path);
    }

    fn js_module_as(&mut self, from: &[String], local: Node) {
        self.import(self.text(local).to_owned(), [from, &["default".to_owned()]].concat());
    }

    /// The module name in `require('./x')`.
    fn required(&self, v: Node) -> Option<String> {
        let f = v.child_by_field_name("function").filter(|_| v.kind() == "call_expression")?;
        let arg = v.child_by_field_name("arguments")?.named_child(0)?;
        (self.text(f) == "require" && arg.kind() == "string").then(|| unquote(self.text(arg)).to_owned())
    }

    fn js_require(&mut self, name: Node, source: &str) {
        let from = self.js_module(source);
        if name.kind() == "identifier" {
            return self.js_module_as(&from, name);
        }
        for item in name.named_children(&mut name.walk()) {
            match (item.child_by_field_name("key"), item.child_by_field_name("value")) {
                (Some(key), Some(value)) => self.js_named(&from, key, value),
                _ => self.js_named(&from, item, item),
            }
        }
    }

    /// `./a` and `../a` are relative to this file, other names can be anywhere.
    fn js_module(&self, source: &str) -> Vec<String> {
        // A URL can hold a password, which is no longer recognized once it is split.
        let source = &scrub(source).0;
        let source = [".js", ".jsx", ".mjs", ".cjs", ".ts", ".tsx"]
            .iter()
            .find_map(|e| source.strip_suffix(e))
            .unwrap_or(source.as_str());
        let up = source.split('/').filter(|p| *p == "..").count();
        let mut path = if source.starts_with('.') { self.above(up) } else { vec![] };
        let parts = source.split('/').filter(|p| !matches!(*p, "" | "." | ".." | "@" | "~"));
        path.extend(parts.map(str::to_owned));
        path
    }
}

/// The path of a call through an import. In JavaScript, `default` in an import stands for a
/// whole module if it is the last part, or else for the default export with its local name.
/// It stays only where the import itself is called.
fn through(lang: Lang, mut import: Vec<String>, call: &[String]) -> Vec<String> {
    let rest = &call[1..];
    match import.iter().rev().take(2).position(|p| p == "default" && lang == Lang::JavaScript) {
        Some(0) if rest.is_empty() => import.push(call[0].clone()),
        Some(at) if !rest.is_empty() => drop(import.remove(import.len() - 1 - at)),
        _ => {}
    }
    import.extend_from_slice(rest);
    import
}

/// Which part of a node holds new local names, and whether they start after the node.
fn binding(lang: Lang, kind: &str) -> Option<(&'static str, bool)> {
    Some(match (lang, kind) {
        (Lang::Rust, "let_declaration" | "let_condition") => ("pattern", true),
        (Lang::Rust, "parameter" | "match_arm") => ("pattern", false),
        (Lang::Rust, "closure_parameters") => ("", false),
        (Lang::Python, "assignment") => ("left", true),
        (Lang::Python, "parameters" | "lambda_parameters" | "as_pattern_target") => ("", false),
        (Lang::Python, "for_statement") => ("left", false),
        (Lang::Python, "named_expression") => ("name", true),
        (Lang::JavaScript, "variable_declarator") => ("name", true),
        (Lang::JavaScript, "formal_parameters") => ("", false),
        (Lang::JavaScript, "arrow_function" | "catch_clause") => ("parameter", false),
        (Lang::JavaScript, "for_in_statement") => ("left", false),
        _ => return None,
    })
}

fn bound_names(src: &str, pattern: Node) -> Vec<String> {
    let mut names = Vec::new();
    let mut stack = vec![pattern];
    while let Some(n) = stack.pop() {
        match n.kind() {
            "identifier" | "shorthand_property_identifier_pattern" | "shorthand_field_identifier" => {
                names.extend(src.get(n.byte_range()).map(str::to_owned));
            }
            // These set something that already exists, or name a type or constant.
            "attribute" | "subscript" | "member_expression" | "subscript_expression" | "scoped_identifier" => {}
            kind => {
                let mut c = n.walk();
                let mut more = c.goto_first_child();
                while more {
                    let skip = match c.field_name() {
                        Some("type" | "return_type" | "condition" | "right") => true,
                        Some("value") => kind != "pair_pattern",
                        _ => false,
                    };
                    if !skip {
                        stack.push(c.node());
                    }
                    more = c.goto_next_sibling();
                }
            }
        }
    }
    names
}

fn takes_self(n: Node) -> bool {
    n.child_by_field_name("parameters")
        .and_then(|p| p.named_child(0))
        .is_some_and(|p| p.kind() == "self_parameter" || p.kind() == "parameter" && starts_with_self(p))
}

/// `self: Arc<Self>` is written like any other parameter.
fn starts_with_self(p: Node) -> bool {
    p.child_by_field_name("pattern").is_some_and(|p| p.kind() == "self")
}

fn is_function(n: &Node) -> bool {
    matches!(n.kind(), "arrow_function" | "function_expression" | "generator_function")
}

fn spans_lines(n: Node) -> bool {
    n.start_position().row != n.end_position().row
}

fn unquote(s: &str) -> &str {
    s.trim_matches(['"', '\'', '`'])
}

/// A key of an object can be a secret. Known secrets are longer than most names.
fn clean(name: String) -> String {
    if name.len() < 15 || !name.bytes().any(|b| b.is_ascii_digit()) { name } else { scrub(&name).0 }
}

/// The source from the start of a definition to its body, on one line.
fn signature(src: &str, n: Node, cut: Option<Node>) -> String {
    // `struct A(u8);` has a body too, but it is short and worth showing.
    let cut = cut.filter(|c| c.kind() != "ordered_field_declaration_list");
    let end = cut.map_or(n.end_byte(), |c| c.start_byte());
    let text = src.get(n.start_byte()..end).unwrap_or_default();
    let mut line = String::new();
    for word in text.split_whitespace() {
        if !line.is_empty() {
            line.push(' ');
        }
        line.push_str(word);
        if line.len() > MAX_SIGNATURE * 4 {
            break;
        }
    }
    // Before the cut, because half a secret no longer looks like one.
    let line = scrub(line.trim_end_matches(['{', ';', ':', '=', ' '])).0;
    match line.char_indices().nth(MAX_SIGNATURE) {
        Some((at, _)) => format!("{}...", &line[..at]),
        None => line,
    }
}
