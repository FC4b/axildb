//! TypeScript/JavaScript source file parser.
//!
//! Extracts functions, classes with their methods, interfaces, types and enums
//! (the ones a file keeps to itself on request), and the functions that an
//! assignment or an object gives a name. Also exported names, JSDoc comments,
//! and patterns like React components, API routes, and middleware.

use regex::Regex;
use std::collections::{HashMap, HashSet};
use std::sync::LazyLock;

use super::{blank_text, brace_match_body, read_params, ParsedFile, ParsedSymbol, SymbolKind};
use crate::indexer::scanner::Language;

/// `rest` where a declaration can begin: after the white space of the line
/// (group 1) and `export` (group 2).
fn declaration(rest: &str) -> Regex {
    let start = r"(?m)^([ \t]*)(export\s+(?:default\s+)?)?(?:declare\s+)?";
    Regex::new(&format!("{start}{rest}")).unwrap()
}

/// A function up to its name. What follows the name nests, so [`read_params`]
/// reads it.
static RE_FN: LazyLock<Regex> =
    LazyLock::new(|| declaration(r"(?:async\s+)?function\b\s*\*?\s*([\w$]*)"));

static RE_VARIABLE: LazyLock<Regex> =
    LazyLock::new(|| declaration(r"(?:const|let|var)\s+([\w$]+)"));

static RE_CLASS: LazyLock<Regex> =
    LazyLock::new(|| declaration(r"(?:abstract\s+)?class\b\s*([\w$]*)"));

static RE_INTERFACE: LazyLock<Regex> = LazyLock::new(|| declaration(r"interface\s+([\w$]+)"));

static RE_TYPE: LazyLock<Regex> = LazyLock::new(|| declaration(r"type\s+([\w$]+)\s*[<=]"));

static RE_ENUM: LazyLock<Regex> = LazyLock::new(|| declaration(r"(?:const\s+)?enum\s+([\w$]+)"));

/// `module.exports = `, `exports.name = `, `Type.prototype.name = `, `a.name = `,
/// also with ` module.exports =` behind it (group 3).
static RE_ASSIGNMENT: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?m)^([ \t]*)((?:[\w$]+\.)*[\w$]+)[ \t]*=([ \t]*(?:module\.)?exports[ \t]*=)?\s*")
        .unwrap()
});

/// `Object.assign(Type.prototype, {`, which gives a type its methods.
static RE_ASSIGN_ALL: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?m)^([ \t]*)[\w$]+\.(?:assign|extend)\(\s*([\w$.]+)\s*,\s*\{").unwrap()
});

static RE_DEFAULT: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?m)^[ \t]*export\s+default\s+").unwrap());

static RE_EXPORT_LIST: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?m)^[ \t]*export\s*(?:type\s*)?\{([^{}]*)\}\s*(from\b)?").unwrap()
});

/// A name given away as it is: `export default name`, `exports.name = name`,
/// `exports = module.exports = name`.
static RE_EXPORT_NAME: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"(?m)^[ \t]*(?:export\s+default\s+|(?:(?:(?:const|let|var)[ \t]+)?[\w$.]+[ \t]*=[ \t]*)?(?:module\.)?exports(?:\.[\w$]+)?\s*=\s*)([\w$]+)[ \t\r]*;?[ \t\r]*$",
    )
    .unwrap()
});

/// A block whose items are as good as those of the file: a namespace, or the
/// function that a script wraps itself in.
static RE_WRAPPER: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r#"(?m)^[ \t]*(?:export\s+)?(?:declare\s+)?(?:(?:namespace|module)\s+(?:[\w$.]+|"[^"\n]*"|'[^'\n]*')|global)\s*\{|^(?:[;!+(}]|define\()[^\n]*(?:\bfunction\b[^{\n]*|=>\s*)\{[ \t]*(?:["'][^"'\n]*["'];?)?[ \t\r]*$"#,
    )
    .unwrap()
});

static RE_CALL: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"^(?:new\s+)?([\w$]+(?:\.[\w$]+)*)\s*(?:<[^>\n()]*>\s*)?\(\s*").unwrap()
});

static RE_RETURNED: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?m)^[ \t]+return\s*\(?\s*\{").unwrap());

static RE_IMPORT: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r#"(?m)^import\s+.*?\s+from\s+['"]([^'"]+)['"]"#).unwrap());

/// Words that can stand before the name of a member.
const MODIFIERS: &[&str] = &[
    "public",
    "private",
    "protected",
    "readonly",
    "static",
    "abstract",
    "async",
    "override",
    "declare",
    "accessor",
    "get",
    "set",
];

/// What a function or class without a name is called.
const DEFAULT: &str = "default";
const MODULE_EXPORTS: &str = "module.exports";

/// Signatures longer than this say no more to a search.
const MAX_SIGNATURE: usize = 400;

/// So many arguments of a call are looked at for a function or an object.
const MAX_ARGUMENTS: usize = 3;

/// Objects in objects are read this deep.
const MAX_DEPTH: usize = 3;

/// The functions in a function of at least so many lines have places of their
/// own: the name of one that goes on for pages is no pointer.
const LONG_FUNCTION: usize = 100;

/// Begins the signature of a function that only the one around it can use.
const INNER: &str = "inner function ";

pub fn parse(source: &str, include_private: bool) -> ParsedFile {
    // Items are looked for in the code alone; what they say is read from the
    // source at the same offsets.
    let code = &blank_text(source, Language::TypeScript);
    let mut reader = Reader {
        source,
        code,
        layout: Layout::of(code),
        include_private,
        exported: HashSet::new(),
        file: ParsedFile::default(),
        listed: HashSet::new(),
        members: Vec::new(),
        without_body: Vec::new(),
        bodies: HashMap::new(),
    };
    reader.read_export_lists();
    reader.read_functions();
    reader.read_variables();
    reader.read_classes();
    reader.read_types();
    reader.read_assignments();
    reader.read_inner_functions();
    reader.finish()
}

/// Whether other files can't use `symbol`: what it belongs to isn't exported,
/// or its own name or signature says so.
pub(super) fn is_private(symbol: &ParsedSymbol, file: &ParsedFile) -> bool {
    export_name(&symbol.name).is_some_and(|owner| !file.exports.iter().any(|name| name == owner))
        || symbol.signature.starts_with(INNER)
        || is_kept(symbol)
}

/// The name that others get `symbol` by, or what it belongs to. `None` for what
/// a file exports without one.
fn export_name(symbol: &str) -> Option<&str> {
    let is_of = |all: &str| {
        let rest = symbol.strip_prefix(all);
        rest.is_some_and(|rest| rest.is_empty() || rest.starts_with('.'))
    };
    symbol
        .split('.')
        .next()
        .filter(|_| !is_of(DEFAULT) && !is_of(MODULE_EXPORTS))
}

/// Whether a class or object keeps this member to itself.
fn is_kept(member: &ParsedSymbol) -> bool {
    let mut names = member.name.split('.').skip(1);
    member.signature.starts_with("private ") || names.any(|name| name.starts_with(['_', '#']))
}

/// Where the lines and the blocks of a file are.
struct Layout {
    starts: Vec<usize>,
    /// For each line: the opening bracket of what it begins in.
    inside: Vec<Option<usize>>,
    /// The closing brace of each opening one.
    close: HashMap<usize, usize>,
    /// The braces of the blocks [`RE_WRAPPER`] finds.
    wrappers: HashSet<usize>,
}

impl Layout {
    fn of(code: &str) -> Self {
        let mut layout = Self {
            starts: vec![0],
            inside: vec![None],
            close: HashMap::new(),
            wrappers: HashSet::new(),
        };
        let mut open: Vec<(u8, usize)> = Vec::new();
        for (at, byte) in code.bytes().enumerate() {
            match byte {
                b'{' | b'(' | b'[' => open.push((byte, at)),
                b'}' => {
                    // The text of a page has parentheses that never close.
                    while let Some((sign, bracket)) = open.pop() {
                        if sign == b'{' {
                            layout.close.insert(bracket, at);
                            break;
                        }
                    }
                }
                b')' if open.last().is_some_and(|(sign, _)| *sign == b'(') => {
                    open.pop();
                }
                b']' if open.last().is_some_and(|(sign, _)| *sign == b'[') => {
                    open.pop();
                }
                b'\n' => {
                    layout.starts.push(at + 1);
                    layout.inside.push(open.last().map(|(_, bracket)| *bracket));
                }
                _ => {}
            }
        }
        for wrapper in RE_WRAPPER.find_iter(code) {
            if layout.is_top(wrapper.start(), code) {
                let brace = wrapper.as_str().rfind('{').unwrap_or(0);
                layout.wrappers.insert(wrapper.start() + brace);
            }
        }
        layout
    }

    /// The line of an offset, counted from 1.
    fn line(&self, at: usize) -> usize {
        self.starts.partition_point(|start| *start <= at)
    }

    /// Whether the line that begins at `start` is in no other block than
    /// wrappers. One without indentation always counts as such: a brace that
    /// was misread then hides nothing below it.
    fn is_top(&self, start: usize, code: &str) -> bool {
        !code[start..].starts_with([' ', '\t'])
            || self.inside[self.line(start) - 1].is_none_or(|b| self.wrappers.contains(&b))
    }

    /// The offset after the block that opens at `brace`, at most `end`.
    fn after_block(&self, brace: usize, end: usize) -> usize {
        self.close
            .get(&brace)
            .map_or(end, |close| (close + 1).min(end))
    }

    /// The offset of the brace that closes the block that opens at `brace`, or
    /// the end of the file.
    fn end_of_block(&self, brace: usize, code: &str) -> usize {
        self.close.get(&brace).copied().unwrap_or(code.len())
    }
}

/// What a name is given.
enum Value<'a> {
    Function(Function<'a>),
    /// The offset after the word `class`.
    Class(usize),
    /// The offset of the opening brace.
    Object(usize),
    Other,
}

#[derive(Default)]
struct Function<'a> {
    params: &'a str,
    ret: &'a str,
    /// The offset of the brace that opens its body, if it has one.
    body: Option<usize>,
}

struct Reader<'a> {
    source: &'a str,
    code: &'a str,
    layout: Layout,
    include_private: bool,
    /// Names that the file exports, also those it doesn't declare.
    exported: HashSet<String>,
    file: ParsedFile,
    /// What is in `file.exports`.
    listed: HashSet<String>,
    members: Vec<ParsedSymbol>,
    /// Functions seen without a body, with whether they are exported: they
    /// count unless the body follows.
    without_body: Vec<(ParsedSymbol, bool)>,
    /// The braces that open the bodies of long functions, each with the name
    /// of its function.
    bodies: HashMap<usize, String>,
}

impl<'a> Reader<'a> {
    fn read_export_lists(&mut self) {
        for list in RE_EXPORT_LIST.captures_iter(self.code) {
            if list.get(2).is_some() || !self.is_top(&list) {
                continue;
            }
            for name in list.get(1).unwrap().as_str().split(',') {
                let from = skip_space(name, 0);
                let mut word = word_at(name, from);
                // `type Shape`, but also `type as Type`.
                if word == "type" {
                    let next = word_at(name, skip_space(name, from + word.len()));
                    if !matches!(next, "" | "as") {
                        word = next;
                    }
                }
                self.exported.insert(word.to_string());
            }
        }
        for name in RE_EXPORT_NAME.captures_iter(self.code) {
            if self.is_top(&name) {
                self.exported.insert(name[1].to_string());
            }
        }
        for object in RE_ASSIGNMENT.captures_iter(self.code) {
            let open = object.get(0).unwrap().end();
            let is_exports = &object[2] == MODULE_EXPORTS || object.get(3).is_some();
            if !is_exports || !self.code[open..].starts_with('{') {
                continue;
            }
            let end = self.layout.end_of_block(open, self.code);
            let mut at = open + 1;
            while at < end {
                // `name`, or `key: name`.
                let mut from = skip_space(self.code, at);
                let mut name = word_at(self.code, from);
                let mut next = skip_space(self.code, from + name.len());
                if self.code[next..].starts_with(':') {
                    from = skip_space(self.code, next + 1);
                    name = word_at(self.code, from);
                    next = skip_space(self.code, from + name.len());
                }
                if !name.is_empty() && self.code[next..].starts_with([',', '}']) {
                    self.exported.insert(name.to_string());
                }
                at = self.after_value(at, end, false) + 1;
            }
        }
    }

    fn read_functions(&mut self) {
        for cap in RE_FN.captures_iter(self.code) {
            let Some((at, name, exported)) = self.declared(&cap) else {
                continue;
            };
            let Some((params, end)) = self.params(cap.get(0).unwrap().end()) else {
                continue;
            };
            let function = |ret| {
                self.symbol(
                    name,
                    SymbolKind::Function,
                    at,
                    signature("function ", name, params, ret),
                )
            };
            match read_return_type(self.source, self.code, end) {
                Some((ret, body)) => {
                    let function = function(ret);
                    self.add(function, exported);
                    self.note_body(name, Some(body));
                }
                None => {
                    let function = function("");
                    self.without_body.push((function, exported));
                }
            }
        }
    }

    fn read_variables(&mut self) {
        for cap in RE_VARIABLE.captures_iter(self.code) {
            // `const enum Level` is one of the types.
            let declared = self.declared(&cap).filter(|(_, name, _)| *name != "enum");
            let Some((at, name, exported)) = declared else {
                continue;
            };
            let after = skip_space(self.code, cap.get(0).unwrap().end());
            let value = self.value_after(after, self.code.len());
            let value = value.map_or(Value::Other, |at| self.value(at));
            // Other constants that a file keeps to itself are left out: unlike
            // exported ones, nobody looks them up.
            match value {
                Value::Function(Function { params, ret, body }) => {
                    let text = signature("function ", name, params, ret);
                    let function = self.symbol(name, SymbolKind::Function, at, text);
                    self.add(function, exported);
                    self.note_body(name, body);
                }
                Value::Class(from) => self.add_class(name, at, from, exported),
                value => {
                    if exported && !self.listed.contains(name) {
                        let constant = self.symbol(name, SymbolKind::Function, at, String::new());
                        self.add(constant, true);
                    }
                    if let Value::Object(open) = value {
                        self.read_members(name, open, false, exported, 1);
                    }
                }
            }
        }
    }

    fn read_classes(&mut self) {
        for cap in RE_CLASS.captures_iter(self.code) {
            if let Some((at, name, exported)) = self.declared(&cap) {
                let word = cap.get(3).unwrap();
                let from = if name == DEFAULT {
                    word.start()
                } else {
                    word.end()
                };
                self.add_class(name, at, from, exported);
            }
        }
    }

    fn read_types(&mut self) {
        for cap in RE_INTERFACE.captures_iter(self.code) {
            if let Some((at, name, exported)) = self.declared(&cap) {
                let open = class_body(self.code, cap.get(3).unwrap().end()).unwrap_or(at);
                let text = member_signature(&format!("interface {name}"), self.source, open);
                let interface = self.symbol(name, SymbolKind::Interface, at, text);
                self.add_type(interface, "interface", exported);
            }
        }
        for cap in RE_TYPE.captures_iter(self.code) {
            let Some((at, name, exported)) = self.declared(&cap) else {
                continue;
            };
            let word = cap.get(3).unwrap();
            let Some(value) = after_generics(self.code, skip_space(self.code, word.end()))
                .filter(|at| self.code[*at..].starts_with('='))
            else {
                continue;
            };
            let end = self.after_value(value + 1, self.code.len(), true);
            let text = format!("type {}", squeeze(&self.source[word.start()..end]));
            let alias = self.symbol(name, SymbolKind::Type, at, text);
            self.add_type(alias, "type", exported);
        }
        for cap in RE_ENUM.captures_iter(self.code) {
            if let Some((at, name, exported)) = self.declared(&cap) {
                let of_file = self.symbol(name, SymbolKind::Enum, at, String::new());
                self.add_type(of_file, "enum", exported);
            }
        }
    }

    fn read_assignments(&mut self) {
        for cap in RE_ASSIGNMENT.captures_iter(self.code) {
            if !self.is_top(&cap) {
                continue;
            }
            let whole = cap.get(0).unwrap();
            let written = cap.get(2).unwrap();
            let at = written.start();
            let (name, exported) = self.assigned(written.as_str(), cap.get(3).is_some());
            match self.value(whole.end()) {
                Value::Function(Function { params, ret, body }) => {
                    let of_file = self.function_name(whole.end());
                    let name = match name.as_str() {
                        "" => of_file.unwrap_or(MODULE_EXPORTS),
                        name => name,
                    };
                    let text = signature("function ", name, params, ret);
                    let function = self.symbol(name, SymbolKind::Function, at, text);
                    self.note_body(if name == MODULE_EXPORTS { "" } else { name }, body);
                    if name.contains('.') && name != MODULE_EXPORTS {
                        self.add_member(function, exported);
                    } else {
                        self.add(function, exported);
                    }
                }
                Value::Class(from) => {
                    let of_file = word_at(self.code, skip_space(self.code, from));
                    let name = match name.as_str() {
                        "" if matches!(of_file, "" | "extends" | "implements") => MODULE_EXPORTS,
                        "" => of_file,
                        name => name,
                    };
                    self.add_class(name, at, from, exported);
                }
                Value::Object(open) => {
                    self.read_members(&name, open, false, exported, 1);
                }
                Value::Other => {}
            }
        }
        for cap in RE_ASSIGN_ALL.captures_iter(self.code) {
            if self.is_top(&cap) {
                let (owner, exported) = self.assigned(&cap[2], false);
                let open = cap.get(0).unwrap().end() - 1;
                self.read_members(&owner, open, false, exported, 1);
            }
        }
        for default in RE_DEFAULT.find_iter(self.code) {
            let at = skip_space(self.code, default.start());
            if !self.layout.is_top(default.start(), self.code) {
                continue;
            }
            match self.value(default.end()) {
                // Others were found as a function.
                Value::Function(Function { params, ret, body })
                    if after_function(self.code, default.end()).is_none() =>
                {
                    let text = signature("function ", DEFAULT, params, ret);
                    let function = self.symbol(DEFAULT, SymbolKind::Function, at, text);
                    self.add(function, true);
                    self.note_body("", body);
                }
                Value::Object(open) => self.read_members("", open, false, true, 1),
                _ => {}
            }
        }
    }

    /// The name that an assignment to `written` gives, without what stands for
    /// the module or for everything, and whether it is exported.
    fn assigned(&self, written: &str, also_exports: bool) -> (String, bool) {
        let of_module = written
            .strip_prefix(MODULE_EXPORTS)
            .or(written.strip_prefix("exports"));
        match of_module {
            Some("") => return (String::new(), true),
            Some(name) if name.starts_with('.') => {
                return (name[1..].replace(".prototype", ""), true);
            }
            _ => {}
        }
        let everything = ["this.", "window.", "global.", "globalThis.", "self."];
        let name = everything.iter().find_map(|all| written.strip_prefix(all));
        let name = name.unwrap_or(written).replace(".prototype", "");
        let first = name.split('.').next().unwrap_or("");
        let exported = also_exports || self.exported.contains(first);
        (name, exported)
    }

    fn note_body(&mut self, name: &str, body: Option<usize>) {
        let Some(open) = body.filter(|_| self.include_private) else {
            return;
        };
        let close = self.layout.after_block(open, self.code.len());
        if self.layout.line(close - 1) - self.layout.line(open) + 1 >= LONG_FUNCTION {
            let name = if name == DEFAULT { "" } else { name };
            self.bodies.insert(open, name.to_string());
        }
    }

    /// The functions with a name that stand in a long one, and those of the
    /// object it returns.
    fn read_inner_functions(&mut self) {
        let bodies = std::mem::take(&mut self.bodies);
        let owner = |reader: &Self, start: usize| {
            let block = reader.layout.inside[reader.layout.line(start) - 1]?;
            bodies.get(&block).cloned()
        };
        let mut inner = Vec::new();
        for cap in RE_FN.captures_iter(self.code) {
            let whole = cap.get(0).unwrap();
            let name = cap.get(3).unwrap().as_str();
            let function = self.function(whole.start() + cap.get(1).unwrap().len());
            if let (Some(owner), Some(function), false) =
                (owner(self, whole.start()), function, name.is_empty())
            {
                inner.push((owner, name, cap.get(1).unwrap().end(), function));
            }
        }
        for cap in RE_VARIABLE.captures_iter(self.code) {
            let whole = cap.get(0).unwrap();
            let Some(owner) = owner(self, whole.start()) else {
                continue;
            };
            let after = skip_space(self.code, whole.end());
            let value = self.value_after(after, self.code.len());
            if let Some(Value::Function(function)) = value.map(|at| self.value(at)) {
                let name = cap.get(3).unwrap().as_str();
                inner.push((owner, name, cap.get(1).unwrap().end(), function));
            }
        }
        for (owner, name, at, Function { params, ret, .. }) in inner {
            let text = signature(INNER, name, params, ret);
            let function = self.symbol(&joined(&owner, name), SymbolKind::Function, at, text);
            self.add_member(function, false);
        }
        for returned in RE_RETURNED.find_iter(self.code) {
            if let Some(owner) = owner(self, returned.start()) {
                self.read_members(&owner, returned.end() - 1, false, false, MAX_DEPTH);
            }
        }
    }

    /// Whether what was found is no part of another item.
    fn is_top(&self, cap: &regex::Captures) -> bool {
        self.layout.is_top(cap.get(0).unwrap().start(), self.code)
    }

    /// Where a declaration found by [`declaration`] stands, its name and
    /// whether it is exported. `None` for one inside of another item, and for
    /// one that isn't asked for.
    fn declared(&self, cap: &regex::Captures<'a>) -> Option<(usize, &'a str, bool)> {
        if !self.is_top(cap) {
            return None;
        }
        let start = cap.get(0).unwrap().start();
        let export = cap.get(2).map(|export| export.as_str());
        let name = match cap.get(3).unwrap().as_str() {
            "" | "extends" | "implements" if export?.contains(DEFAULT) => DEFAULT,
            "" => return None,
            name => name,
        };
        let exported = export.is_some() || self.exported.contains(name);
        let at = start + cap.get(1).unwrap().len();
        (exported || self.include_private).then_some((at, name, exported))
    }

    fn export(&mut self, symbol: &str) {
        let Some(name) = export_name(symbol) else {
            return;
        };
        self.exported.insert(name.to_string());
        if self.listed.insert(name.to_string()) {
            self.file.exports.push(name.to_string());
        }
    }

    fn symbol(&self, name: &str, kind: SymbolKind, at: usize, signature: String) -> ParsedSymbol {
        ParsedSymbol {
            name: name.to_string(),
            kind,
            line: self.layout.line(at),
            signature: match signature.len() {
                0..=MAX_SIGNATURE => signature,
                _ => crate::util::truncate_str(&signature, MAX_SIGNATURE).to_string(),
            },
            doc: self.doc_before(at),
        }
    }

    fn add(&mut self, symbol: ParsedSymbol, exported: bool) {
        if exported {
            self.export(&symbol.name);
        }
        if exported || self.include_private {
            self.file.symbols.push(symbol);
        }
    }

    fn add_type(&mut self, symbol: ParsedSymbol, what: &str, exported: bool) {
        if exported && symbol.name != DEFAULT {
            self.file.key_types.push(format!("{} {what}", symbol.name));
        }
        self.add(symbol, exported);
    }

    /// The class `name` that begins at `at`, and its methods. `from` is after
    /// its name.
    fn add_class(&mut self, name: &str, at: usize, from: usize, exported: bool) {
        let open = class_body(self.code, from);
        let text = member_signature(&format!("class {name}"), self.source, open.unwrap_or(at));
        let class = self.symbol(name, SymbolKind::Class, at, text);
        self.add_type(class, "class", exported);
        if let Some(open) = open {
            self.read_members(name, open, true, exported, 1);
        }
    }

    fn add_member(&mut self, symbol: ParsedSymbol, exported: bool) {
        let is_public = exported && !is_kept(&symbol);
        if is_public {
            self.export(&symbol.name);
        }
        if is_public || self.include_private {
            self.members.push(symbol);
        }
    }

    /// The methods of the class or object `owner` whose body opens at `open`,
    /// but for those without a body: another one or another class has that.
    /// An object without a name gives its functions no other name than theirs.
    fn read_members(
        &mut self,
        owner: &str,
        open: usize,
        of_class: bool,
        exported: bool,
        depth: usize,
    ) {
        if !exported && !self.include_private {
            return;
        }
        let code = self.code;
        let end = self.layout.end_of_block(open, code);
        let mut seen: HashSet<&str> = HashSet::new();
        let mut at = open + 1;
        loop {
            at += code[at..end].len()
                - code[at..end]
                    .trim_start_matches(|c: char| c.is_whitespace() || c == ';' || c == ',')
                    .len();
            if at >= end {
                return;
            }
            let start = at;
            if code[at..].starts_with('@') {
                at = after_decorator(code, at, end);
                continue;
            }
            let mut before = String::new();
            let mut is_accessor = false;
            loop {
                let word = word_at(code, at);
                let next = skip_space(code, at + word.len());
                let is_name = code[next..end].is_empty()
                    || code[next..].starts_with(['(', '=', ':', ';', ',', '?', '!', '<', '}']);
                if is_name || !MODIFIERS.contains(&word) {
                    break;
                }
                if matches!(word, "private" | "static" | "async" | "get") {
                    before.push_str(word);
                    before.push(' ');
                }
                is_accessor |= matches!(word, "get" | "set");
                at = next;
            }
            if code[at..].starts_with('*') {
                at = skip_space(code, at + 1);
            }
            // `static { … }`
            if code[at..].starts_with('{') {
                at = self.layout.after_block(at, end);
                continue;
            }
            let (name, after) = self.member_name(at, end);
            if after == at {
                at += code[at..].chars().next().map_or(1, char::len_utf8);
                continue;
            }
            let mut next = skip_space(code, after);
            if code[next..end].starts_with(['?', '!']) {
                next = skip_space(code, next + 1);
            }
            let rest = &code[next.min(end)..end];
            let mut function = None;
            if rest.starts_with(['(', '<']) {
                let Some((params, after)) = self.params(next).filter(|(_, at)| *at <= end) else {
                    at = self.after_value(next, end, of_class);
                    continue;
                };
                match read_return_type(self.source, code, after) {
                    Some((ret, body)) if body < end => {
                        function = Some((params, ret, Some(body)));
                        at = self.layout.after_block(body, end);
                    }
                    _ => at = self.after_value(after, end, of_class),
                }
            } else if rest.starts_with(':') || (of_class && rest.starts_with('=')) {
                let value = match of_class {
                    true => self.value_after(next, end),
                    false => Some(skip_space(code, next + 1)),
                };
                let from = value.unwrap_or(next);
                match value.map_or(Value::Other, |at| self.value(at)) {
                    Value::Function(Function { params, ret, body }) => {
                        function = Some((params, ret, body));
                    }
                    Value::Object(open) if !of_class && depth < MAX_DEPTH && open < end => {
                        if let Some(name) = name {
                            self.read_members(
                                &joined(owner, name),
                                open,
                                false,
                                exported,
                                depth + 1,
                            );
                        }
                    }
                    _ => {}
                }
                at = self.after_value(from, end, of_class);
            } else {
                at = after;
            }
            if let (Some(name), Some((params, ret, body))) = (name, function) {
                // A property that is read and written is shown once.
                if is_accessor && seen.contains(name) {
                    continue;
                }
                seen.insert(name);
                let text = signature(&before, name, params, ret);
                let name = joined(owner, name);
                let member = self.symbol(&name, SymbolKind::Function, start, text);
                self.add_member(member, exported);
                self.note_body(&name, body);
            }
        }
    }

    /// The name of the member at `at`, if it is a plain one, and the offset
    /// after it.
    fn member_name(&self, at: usize, end: usize) -> (Option<&'a str>, usize) {
        let code = &self.code[..end];
        let hash = usize::from(code[at..].starts_with('#'));
        let word = word_at(code, at + hash).len();
        if word > 0 {
            return (Some(&code[at..at + hash + word]), at + hash + word);
        }
        match code[at..].chars().next() {
            Some(quote @ ('"' | '\'')) => match code[at + 1..].find(quote) {
                Some(len) => {
                    let name = &self.source[at + 1..at + 1 + len];
                    let is_plain = !name.is_empty() && word_at(name, 0).len() == name.len();
                    (Some(name).filter(|_| is_plain), at + len + 2)
                }
                None => (None, at + 1),
            },
            Some('[') => {
                let close =
                    find_outside(code, at + 1, end, false, |at| code[at..].starts_with(']'));
                (None, close.unwrap_or(at) + 1)
            }
            _ => (None, at),
        }
    }

    /// What stands at `at`.
    fn value(&self, at: usize) -> Value<'a> {
        let rest = &self.code[at..];
        if rest.starts_with('{') {
            return Value::Object(at);
        }
        if word_at(rest, 0) == "class" {
            return Value::Class(at + "class".len());
        }
        if let Some(function) = self.function(at) {
            return Value::Function(function);
        }
        // `<Type>{ … }`, but not `<div>{ … }</div>`.
        if let Some(object) =
            after_generics(self.code, at).filter(|o| self.code[*o..].starts_with('{'))
        {
            let after = self.layout.after_block(object, self.code.len());
            let on_line = self.code[after..].trim_start_matches([' ', '\t']);
            let is_whole = on_line.is_empty()
                || on_line.starts_with(['\n', '\r', ';', ',', ')', ']', '}'])
                || matches!(word_at(on_line, 0), "as" | "satisfies");
            let next = &self.code[skip_space(self.code, after)..];
            if is_whole && !next.starts_with(['<', '{']) {
                return Value::Object(object);
            }
        }
        let Some(call) = RE_CALL.captures(rest) else {
            return Value::Other;
        };
        let callee = call.get(1).unwrap().as_str().trim_start_matches("React.");
        // `memo(Component)` and `debounce(() => …)` are functions,
        // `list.map(x => …)` isn't.
        let wraps = matches!(callee, "memo" | "forwardRef" | "useCallback");
        // Nor is what `new Promise(done => …)` makes.
        let runs = matches!(callee, "setTimeout" | "setInterval" | "require" | "useMemo")
            || word_at(rest, 0) == "new";
        // `defineStore("cart", { … })`, `new Reader(source, { … })`
        let mut argument = at + call.get(0).unwrap().end();
        for _ in 0..MAX_ARGUMENTS {
            let rest = &self.code[argument..];
            if rest.starts_with('{') {
                return Value::Object(argument);
            }
            if wraps || (!callee.contains('.') && !runs) {
                if let Some(function) = self.function(argument) {
                    return Value::Function(function);
                }
            }
            let end = self.after_value(argument, self.code.len(), false);
            if !self.code[end..].starts_with(',') {
                break;
            }
            argument = skip_space(self.code, end + 1);
        }
        if wraps {
            Value::Function(Function::default())
        } else {
            Value::Other
        }
    }

    /// The function at `at`, if one begins there.
    fn function(&self, at: usize) -> Option<Function<'a>> {
        let code = self.code;
        if let Some(at) = after_function(code, at) {
            let (params, end) = self.params(at + word_at(code, at).len())?;
            let (ret, body) = read_return_type(self.source, code, end)?;
            let body = Some(body);
            return Some(Function { params, ret, body });
        }
        let mut at = at;
        if word_at(code, at) == "async" {
            let next = skip_space(code, at + "async".len());
            // It can be the name of a parameter.
            if !code[next..].starts_with("=>") {
                at = next;
            }
        }
        let after_arrow = |at: usize| {
            let body = skip_space(code, at + "=>".len());
            Some(body).filter(|body| code[*body..].starts_with('{'))
        };
        let word = word_at(code, at);
        if !word.is_empty() {
            let next = skip_space(code, at + word.len());
            return code[next..].starts_with("=>").then(|| Function {
                params: word,
                ret: "",
                body: after_arrow(next),
            });
        }
        if !code[at..].starts_with(['(', '<']) {
            return None;
        }
        let (params, end) = self.params(at)?;
        let next = skip_space(code, end);
        let mut arrow = next;
        let mut ret = "";
        if code[next..].starts_with(':') {
            arrow = find_outside(code, next + 1, code.len(), true, |at| {
                code[at..].starts_with("=>") || code[at..].starts_with(';')
            })?;
            ret = self.source[next + 1..arrow].trim();
        }
        let body = after_arrow(arrow);
        code[arrow..]
            .starts_with("=>")
            .then_some(Function { params, ret, body })
    }

    /// The name that a function expression at `at` has itself.
    fn function_name(&self, at: usize) -> Option<&'a str> {
        let name = word_at(self.code, after_function(self.code, at)?);
        Some(name).filter(|name| !name.is_empty())
    }

    /// The parameters from `from` on, as they are in the source, and the
    /// offset after them.
    fn params(&self, from: usize) -> Option<(&'a str, usize)> {
        let (params, end) = read_params(self.code, from)?;
        Some((self.source[end - 1 - params.len()..end - 1].trim(), end))
    }

    /// Where the value begins of a variable or field whose name ends at `at`.
    fn value_after(&self, at: usize, end: usize) -> Option<usize> {
        let code = self.code;
        let is_value = |at: usize| code[at..].starts_with('=') && !code[at..].starts_with("=>");
        let mut at = at;
        if code[at..end].starts_with(':') {
            let ends = |at: usize| is_value(at) || ends_statement(code, at);
            at = find_outside(code, at + 1, end, true, ends)?;
        }
        is_value(at)
            .then(|| skip_space(code, at + 1))
            .filter(|at| *at < end)
    }

    /// The offset after the value that begins at `from`: at its `;` or line
    /// end in a class or between statements, at its `,` in an object.
    fn after_value(&self, from: usize, end: usize, by_line: bool) -> usize {
        let code = self.code;
        let mut at = from;
        let mut depth = 0i32;
        while at < end {
            match code.as_bytes()[at] {
                b'{' => {
                    at = self.layout.after_block(at, end);
                    continue;
                }
                b'(' | b'[' => depth += 1,
                b')' | b']' | b'}' => {
                    depth -= 1;
                    if depth < 0 {
                        return at;
                    }
                }
                b',' if depth == 0 && !by_line => return at,
                _ if depth == 0 && by_line && ends_statement(code, at) => return at,
                _ => {}
            }
            at += 1;
        }
        end
    }

    /// The JSDoc comment that stands right before `at`, without its tags.
    fn doc_before(&self, at: usize) -> Option<String> {
        let at = before_decorators(self.code, at);
        // Behind the last code there are only comments.
        let before = &self.source[self.code[..at].trim_end().len()..at];
        let text = before.trim_end();
        if before[text.len()..].matches('\n').count() > 3 {
            return None;
        }
        let text = text.strip_suffix("*/")?;
        let doc = &text[text.rfind("/**")? + "/**".len()..];
        let lines = doc.lines().map(|l| l.trim().trim_start_matches('*').trim());
        let lines: Vec<&str> = lines
            .filter(|l| !l.is_empty() && !l.starts_with('@'))
            .collect();
        (!doc.contains("*/") && !lines.is_empty()).then(|| lines.join(" "))
    }

    fn finish(mut self) -> ParsedFile {
        let without_body = std::mem::take(&mut self.without_body);
        let mut names: HashSet<String> = HashSet::new();
        if !without_body.is_empty() {
            names.extend(self.file.symbols.iter().map(|s| s.name.clone()));
        }
        for (function, exported) in without_body {
            if names.insert(function.name.clone()) {
                self.add(function, exported);
            }
        }
        let mut file = self.file;
        let source = self.source;

        for cap in RE_IMPORT.captures_iter(source) {
            let module = cap[1].to_string();
            // Skip relative imports
            if !module.starts_with('.') && !file.imports.contains(&module) {
                file.imports.push(module);
            }
        }

        // File-level comment (first few lines)
        for line in source.lines().take(5) {
            let trimmed = line.trim();
            if let Some(comment) = trimmed.strip_prefix("// ") {
                if file.module_doc.is_none() && !comment.is_empty() {
                    file.module_doc = Some(comment.to_string());
                }
            } else if trimmed.starts_with("/**") {
                // Belongs to what follows.
                break;
            } else if !trimmed.is_empty() && !trimmed.starts_with("//") {
                break;
            }
        }

        detect_patterns(source, &mut file);

        // What one method does says less of a file than what is in it.
        let of_items = generate_summary(&file);
        file.symbols.append(&mut self.members);
        (file.summary, file.summary_low_confidence) = match of_items {
            (_, true) => generate_summary(&file),
            confident => confident,
        };
        file
    }
}

fn joined(owner: &str, name: &str) -> String {
    match owner {
        "" => name.to_string(),
        owner => format!("{owner}.{name}"),
    }
}

fn signature(before: &str, name: &str, params: &str, ret: &str) -> String {
    let params = squeeze(params);
    match ret {
        "" => format!("{before}{name}({params})"),
        ret => format!("{before}{name}({params}): {}", squeeze(ret)),
    }
}

/// `text` in one line.
fn squeeze(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// The word that begins at `at`, empty if none does.
fn word_at(code: &str, at: usize) -> &str {
    let rest = code.get(at..).unwrap_or("");
    let of_word = |c: char| c.is_alphanumeric() || c == '_' || c == '$';
    &rest[..rest.find(|c| !of_word(c)).unwrap_or(rest.len())]
}

/// The offset of what follows the white space at `at`, at most the end.
fn skip_space(code: &str, at: usize) -> usize {
    code.len() - code.get(at..).unwrap_or("").trim_start().len()
}

/// The offset of what follows the word `function`, if a function begins with it
/// at `at`: its name or its parameters.
fn after_function(code: &str, at: usize) -> Option<usize> {
    let at = match word_at(code, at) {
        "async" => skip_space(code, at + "async".len()),
        _ => at,
    };
    if word_at(code, at) != "function" {
        return None;
    }
    let at = skip_space(code, at + "function".len());
    let star = usize::from(code[at..].starts_with('*'));
    Some(skip_space(code, at + star))
}

/// The first offset from `from` on where `is_it` holds, outside of brackets. In
/// a type those of generic parameters count too.
fn find_outside(
    code: &str,
    from: usize,
    end: usize,
    in_type: bool,
    is_it: impl Fn(usize) -> bool,
) -> Option<usize> {
    let mut depth = 0i32;
    for (at, byte) in code.as_bytes().iter().enumerate().take(end).skip(from) {
        if depth == 0 && code.is_char_boundary(at) && is_it(at) {
            return Some(at);
        }
        match byte {
            b'(' | b'[' | b'{' => depth += 1,
            b'<' if in_type => depth += 1,
            // The arrow of a function type closes nothing.
            b'>' if !in_type || code[..at].ends_with('=') => {}
            b')' | b']' | b'}' | b'>' => {
                depth -= 1;
                if depth < 0 {
                    return None;
                }
            }
            _ => {}
        }
    }
    None
}

/// Whether a statement or field ends at `at`: with a semicolon, or with its
/// line if neither that line nor the next one shows that it goes on.
fn ends_statement(code: &str, at: usize) -> bool {
    match code.as_bytes()[at] {
        b';' => true,
        b'\n' => {
            let before = code[..at].trim_end();
            let after = code[at..].trim_start();
            // `count++` ends one, and so does the slash of a regular expression.
            let is_whole = before.ends_with("++")
                || before.ends_with("--")
                || (before.ends_with('/') && slashes_of_last_line(before) % 2 == 0);
            let goes_on = before.ends_with("=>")
                || (!is_whole
                    && before.ends_with([
                        '=', '(', '[', '{', ',', '?', ':', '&', '|', '+', '-', '*', '/', '<', '.',
                    ]))
                || after.starts_with([
                    '.', '?', ':', '&', '|', '+', '/', '%', '=', ')', ']', ',', '>',
                ])
                || ["extends ", "in ", "instanceof "]
                    .iter()
                    .any(|word| after.starts_with(word));
            !goes_on
        }
        _ => false,
    }
}

fn slashes_of_last_line(text: &str) -> usize {
    let line = text.bytes().rev().take_while(|byte| *byte != b'\n');
    line.filter(|byte| *byte == b'/').count()
}

/// The offset after the generic parameters at `at`, `at` itself if there are
/// none.
fn after_generics(code: &str, at: usize) -> Option<usize> {
    if !code[at..].starts_with('<') {
        return Some(at);
    }
    let (mut depth, mut inner) = (0i32, 0i32);
    let mut before = ' ';
    for (i, c) in code[at..].char_indices() {
        match c {
            '{' | '[' => inner += 1,
            '}' | ']' => {
                inner -= 1;
                if inner < 0 {
                    return None;
                }
            }
            _ if inner > 0 => {}
            '<' => depth += 1,
            '>' if before != '=' => {
                depth -= 1;
                if depth == 0 {
                    return Some(skip_space(code, at + i + 1));
                }
            }
            // It was the less-than sign, or a tag.
            ';' => return None,
            _ => {}
        }
        before = c;
    }
    None
}

/// The brace that opens the body of the class whose name ends at `from`.
fn class_body(code: &str, from: usize) -> Option<usize> {
    let mut depth = 0i32;
    let mut before = ' ';
    for (i, c) in code[from..].char_indices() {
        match c {
            '{' if depth == 0 => return Some(from + i),
            ';' if depth == 0 => return None,
            '(' | '[' | '{' | '<' => depth += 1,
            '>' if before == '=' => {}
            ')' | ']' | '}' | '>' => depth -= 1,
            _ => {}
        }
        before = c;
    }
    None
}

/// The offset after the decorator at `at`.
fn after_decorator(code: &str, at: usize, end: usize) -> usize {
    let name = code[at + 1..end].find(|c: char| !c.is_alphanumeric() && !"_$.".contains(c));
    let after = name.map_or(end, |len| at + 1 + len);
    if !code[after..end].starts_with('(') {
        return after;
    }
    let close = find_outside(code, after + 1, end, false, |at| {
        code[at..].starts_with(')')
    });
    close.map_or(end, |close| close + 1)
}

/// The offset where the decorators right before `at` begin, `at` itself if
/// there are none.
fn before_decorators(code: &str, at: usize) -> usize {
    const FURTHEST: usize = 4_000;
    let mut start = at;
    loop {
        let text = code[..start].trim_end();
        let mut name_end = text.len();
        if text.ends_with(')') {
            let mut depth = 0i32;
            let open = text.bytes().rev().take(FURTHEST).position(|byte| {
                depth += i32::from(byte == b')') - i32::from(byte == b'(');
                depth == 0
            });
            let Some(open) = open else {
                return start;
            };
            name_end = text.len() - open - 1;
        }
        let of_name = |c: char| c.is_alphanumeric() || "_$.".contains(c);
        let name = text[..name_end].trim_end_matches(of_name).len();
        if name == name_end || !text[..name].ends_with('@') {
            return start;
        }
        start = name - 1;
    }
}

/// The return type of a function whose parameters end at `from`, empty if it
/// names none, and the offset of the brace that opens its body. `None` without
/// a body: it is then a signature of an overload.
///
/// A type can have braces itself, so the brace that opens the body is the
/// first one where the type could already end.
fn read_return_type<'a>(source: &'a str, code: &str, from: usize) -> Option<(&'a str, usize)> {
    let start = from + code[from..].find(|c: char| !c.is_whitespace())?;
    if code[start..].starts_with('{') {
        return Some(("", start));
    }
    let start = start + code[start..].strip_prefix(':').map(|_| 1)?;
    let (mut depth, mut wants_type) = (0i32, true);
    let mut word_at = None;
    let mut new_line = false;
    for (i, c) in code[start..].char_indices() {
        let at = start + i;
        if c.is_alphanumeric() || c == '_' || c == '$' {
            // The next item of code without semicolons.
            if word_at.is_none() && new_line && depth == 0 && !wants_type {
                return None;
            }
            word_at.get_or_insert(at);
            continue;
        }
        if let Some(word_at) = word_at.take().filter(|_| depth == 0) {
            wants_type = match &code[word_at..at] {
                "is" | "extends" | "keyof" | "readonly" | "infer" | "asserts" => true,
                // The next statement of a file without semicolons.
                "function" | "export" | "async" | "const" | "let" | "var" | "class"
                | "interface" | "type" | "enum" | "namespace" | "declare" => return None,
                // But `import("./a").A` is a type.
                "import" if c != '(' => return None,
                _ => false,
            };
        }
        new_line = c == '\n' || (new_line && c.is_whitespace());
        match c {
            '{' if depth == 0 && !wants_type => return Some((source[start..at].trim(), at)),
            '{' | '(' | '[' | '<' => depth += 1,
            '>' if code[..at].ends_with('=') => wants_type |= depth == 0,
            '}' | ')' | ']' | '>' => {
                depth -= 1;
                if depth < 0 {
                    return None;
                }
                wants_type &= depth != 0;
            }
            ';' if depth == 0 => return None,
            '|' | '&' | '?' | ':' if depth == 0 => wants_type = true,
            // A string as a type.
            '"' | '\'' | '`' if depth == 0 => wants_type = false,
            _ => {}
        }
    }
    None
}

/// Build a class/interface signature enriched with a member-name digest, so a
/// type with no JSDoc embeds more than its breadcrumb. Method and field names
/// (`validateToken`, `resolve`, `userId`) are the concept terms conceptual
/// queries actually use. Mirrors the Python parser's class digest.
fn member_signature(head: &str, source: &str, decl_offset: usize) -> String {
    let members = ts_member_names(source, decl_offset, 12);
    if members.is_empty() {
        head.to_string()
    } else {
        format!("{head} — members: {}", members.join(", "))
    }
}

/// Names of methods/fields declared directly inside a class or interface body
/// (one nesting level deep — method bodies are skipped). Naive but sufficient
/// for a keyword digest.
fn ts_member_names(source: &str, decl_offset: usize, max: usize) -> Vec<String> {
    let Some(body) = brace_match_body(source, decl_offset) else {
        return Vec::new();
    };
    let mut depth = 0i32;
    let mut out = Vec::new();
    let mut seen = std::collections::HashSet::new();
    for line in body.lines() {
        let start_depth = depth;
        for c in line.chars() {
            match c {
                '{' => depth += 1,
                '}' => depth -= 1,
                _ => {}
            }
        }
        // Only harvest members at the body's top level, not inside a method.
        if start_depth == 0 {
            if let Some(name) = leading_member_name(line) {
                if seen.insert(name.clone()) {
                    out.push(name);
                    if out.len() >= max {
                        break;
                    }
                }
            }
        }
    }
    out
}

/// Extract the leading member name from a class/interface body line, or `None`
/// if the line isn't a member declaration. Strips access/modifier keywords,
/// then accepts an identifier immediately followed by `(`, `<`, `:`, `?`, or
/// `=` (method, generic method, field, optional field, or arrow-fn field).
fn leading_member_name(line: &str) -> Option<String> {
    let mut t = line.trim_start();
    if t.is_empty()
        || t.starts_with("//")
        || t.starts_with('/')
        || t.starts_with('*')
        || t.starts_with('}')
        || t.starts_with('@')
    {
        return None;
    }
    // Strip leading modifier keywords (each followed by whitespace).
    loop {
        let stripped = ["public", "private", "protected", "readonly", "static", "abstract",
            "async", "override", "declare", "get", "set"]
            .iter()
            .find_map(|kw| {
                t.strip_prefix(kw)
                    .filter(|rest| rest.starts_with(char::is_whitespace))
                    .map(str::trim_start)
            });
        match stripped {
            Some(rest) => t = rest,
            None => break,
        }
    }
    let name: String = t
        .chars()
        .take_while(|c| c.is_alphanumeric() || *c == '_' || *c == '$')
        .collect();
    if name.is_empty() || name == "constructor" {
        return None;
    }
    // Reject control-flow keywords that can appear at body top level (rare).
    if matches!(
        name.as_str(),
        "if" | "for" | "while" | "switch" | "return" | "else" | "do" | "try" | "catch"
    ) {
        return None;
    }
    let after = t[name.len()..].trim_start();
    let next = after.chars().next()?;
    if matches!(next, '(' | '<' | ':' | '?' | '=' | '!') {
        Some(name)
    } else {
        None
    }
}

fn detect_patterns(source: &str, file: &mut ParsedFile) {
    // React patterns
    if source.contains("React.")
        || source.contains("useState")
        || source.contains("useEffect")
        || source.contains("jsx")
        || source.contains("tsx")
    {
        file.patterns.push("react_component".to_string());
    }

    // API routes (Next.js, Express, etc.)
    if source.contains("app.get(")
        || source.contains("app.post(")
        || source.contains("router.get(")
        || source.contains("router.post(")
        || source.contains("export async function GET")
        || source.contains("export async function POST")
    {
        file.patterns.push("api_route".to_string());
    }

    // Middleware
    if source.contains("middleware")
        || source.contains("(req, res, next)")
        || source.contains("NextResponse")
    {
        file.patterns.push("middleware".to_string());
    }

    // Tests
    if source.contains("describe(")
        || source.contains("it(")
        || source.contains("test(")
        || source.contains("expect(")
    {
        file.patterns.push("tests".to_string());
    }
}

const TS_PATTERN_LABELS: &[(&str, &str)] = &[
    ("react_component", "React component"),
    ("api_route", "API route handler"),
    ("middleware", "middleware"),
    ("tests", "tests"),
];

fn generate_summary(file: &ParsedFile) -> (String, bool) {
    super::generate_summary_common(file, TS_PATTERN_LABELS, || {
        "no summary available".to_string()
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The names of all symbols in order, private ones too.
    fn names(src: &str) -> Vec<String> {
        let symbols = parse(src, true).symbols;
        let mut names: Vec<String> = symbols.into_iter().map(|s| s.name).collect();
        names.sort();
        names
    }

    /// The names other files can't use.
    fn private_names(src: &str) -> Vec<String> {
        let file = parse(src, true);
        let private = file.symbols.iter().filter(|s| is_private(s, &file));
        let mut names: Vec<String> = private.map(|s| s.name.clone()).collect();
        names.sort();
        names
    }

    fn symbol(src: &str, name: &str) -> ParsedSymbol {
        let symbols = parse(src, true).symbols;
        let found = symbols.into_iter().find(|s| s.name == name);
        found.unwrap_or_else(|| panic!("{name} is not in {:?}", names(src)))
    }

    #[test]
    fn a_class_has_its_methods() {
        let src = r#"
/** Keeps the sessions. */
@Injectable({ scope: "all" })
export class Store<T extends { id: string }> extends Base {
  static count = 0;
  private readonly map = new Map<string, T>();
  #secret = 1;

  constructor(private readonly db: Db) {
    super();
    if (db) {
      open(db);
    }
  }

  /** Finds one by its id. */
  @Memo()
  async find(id: string): Promise<T | undefined> {
    return this.map.get(id);
  }

  get size(): number {
    return this.map.size;
  }

  static from<U>(all: U[]): Store<U> { return new Store(all) }
  onClose = async (reason: string) => {
    for (const one of this.map) { drop(one) }
  };
  private forget(id: string) {}
  #hidden() {}
  _internal() {}
  *[Symbol.iterator]() {}
  declared(a: string): void;
}
"#;
        let all = names(src);
        for name in [
            "Store",
            "Store.find",
            "Store.size",
            "Store.from",
            "Store.onClose",
            "Store.forget",
            "Store.#hidden",
            "Store._internal",
        ] {
            assert!(all.contains(&name.to_string()), "{name} is not in {all:?}");
        }
        for no_method in [
            "Store.if",
            "Store.for",
            "Store.open",
            "Store.super",
            "Store.map",
        ] {
            assert!(!all.contains(&no_method.to_string()), "{no_method}");
        }
        assert_eq!(
            private_names(src),
            ["Store.#hidden", "Store._internal", "Store.forget"]
        );
        let find = symbol(src, "Store.find");
        assert_eq!(find.doc.as_deref(), Some("Finds one by its id."));
        assert_eq!(
            src.lines().nth(find.line - 1).unwrap().trim(),
            "async find(id: string): Promise<T | undefined> {"
        );
        assert!(
            find.signature
                .contains("(id: string): Promise<T | undefined>"),
            "{}",
            find.signature
        );
        assert_eq!(
            symbol(src, "Store").doc.as_deref(),
            Some("Keeps the sessions.")
        );
        // What a file keeps to itself is only read on request.
        let public = parse(src, false).symbols;
        assert!(public.iter().any(|s| s.name == "Store.find"));
        for own in ["Store.forget", "Store.#hidden", "Store._internal"] {
            assert!(!public.iter().any(|s| s.name == own), "{own}");
        }
        let digest = symbol(src, "Store").signature;
        assert!(
            digest.contains("find") && !digest.contains("id"),
            "{digest}"
        );
    }

    #[test]
    fn what_a_file_exports_without_a_name_is_public() {
        for (src, expected) in [
            ("export default {\n  fetch(req) {\n  },\n  on: { close() {} },\n};\n", vec!["fetch", "on.close"]),
            ("export default class {\n  run() {}\n}\n", vec!["default", "default.run"]),
            ("module.exports = class {\n  run() {}\n};\n", vec!["module.exports", "module.exports.run"]),
            ("exports.db = { query(sql) {} };\nexports.db.close = () => {};\n", vec!["db.close", "db.query"]),
            ("Object.assign(exports, { start() {} });\nObject.assign(module.exports.api, { ping() {} });\n", vec!["api.ping", "start"]),
            ("App = module.exports = function () {\n};\n", vec!["App"]),
            ("export default async /* c */ function serve() {\n}\n", vec!["serve"]),
            ("export default function () {\n}\n", vec!["default"]),
            ("module.exports = functionWrapper(() => {\n});\n", vec!["module.exports"]),
            ("(function () {\n  function go() {\n  }\n  module.exports = go;\n})();\n", vec!["go"]),
        ] {
            assert_eq!(names(src), expected, "{src}");
            assert!(private_names(src).is_empty(), "{src}");
            assert_eq!(parse(src, false).symbols.len(), expected.len(), "{src}");
        }
        // What stands there without a function is not taken for a name.
        assert!(parse("exports.version = '1';\n", true).exports.is_empty());
    }

    #[test]
    fn exported_types_are_public() {
        let src = "type User = { id: string };\ninterface Config { port: number }\ntype type = 1;\nenum Own { A }\nexport type { User };\nexport { type Config, type as Kind, };\n";
        assert_eq!(private_names(src), ["Own"]);
    }

    #[test]
    fn types_and_line_ends_hide_no_method() {
        let src = "export class Router {\n  apiKey = process.env.API_KEY!\n  getUser(id: string) {\n  }\n  pattern = /^\\/api\\//\n  match(url: string) {\n    return url\n  }\n  half = total /\n    two\n  count = last++\n  [keys[0]](fn = () => {}) {\n  }\n  end() {}\n}\n";
        let expected = ["Router", "Router.end", "Router.getUser", "Router.match"];
        assert_eq!(names(src), expected);
        let src = "export const make = (id: string): Promise<() => void> => {\n};\nconst Card: React.FC<\n  Props\n> = ({ name }) => {\n};\nconst table: Record<\n  string,\n  () => void\n> = {\n  run() {},\n};\n";
        assert_eq!(names(src), ["Card", "make", "table.run"]);
        assert_eq!(
            symbol(src, "make").signature,
            "function make(id: string): Promise<() => void>"
        );
        // Read and written, in either order.
        let src = "class Box {\n  set value(v) {}\n  get value() { return 1 }\n}\n";
        assert_eq!(names(src), ["Box", "Box.value"]);
    }

    #[test]
    fn what_only_looks_like_a_function_is_none() {
        let src = "export function connect(\n  options = {\n    retry() {},\n  },\n  onError = (err) => {\n  },\n) {\n}\n";
        assert_eq!(names(src), ["connect"]);
        let src = "export const panel = <div>{\n  loading ? null : (data) => render(data)\n}</div>;\nexport const ready = new Promise((done) => {\n});\nconst own = new Promise((done) => done());\n";
        assert_eq!(names(src), ["panel", "ready"]);
        let badge =
            "export const badge = <span>{\n  count ? label : (n) => format(n)\n} items</span>;\n";
        assert_eq!(names(badge), ["badge"]);
        assert_eq!(symbol(src, "ready").signature, "");
    }

    #[test]
    fn a_division_is_no_regular_expression() {
        let src = "export class Calc {\n  run(i) {\n    return i++ / fn({ a: 1 / 2 });\n  }\n  next() {}\n}\nexport class View {\n  render() {\n    return <div>{page} / {ready ? <span /> : items.map((x) => {\n      return x;\n    })} :( </div>;\n  }\n  other() {}\n}\n";
        let expected = [
            "Calc",
            "Calc.next",
            "Calc.run",
            "View",
            "View.other",
            "View.render",
        ];
        assert_eq!(names(src), expected);
        for line in [
            "return <div>{page} / {total ? <b>{total}</b> : 0}</div>;",
            "return this.in / scale({ a: 1 / 2 });",
        ] {
            let src = format!(
                "export class Pager {{\n  render() {{\n    {line}\n  }}\n  next() {{}}\n}}\n"
            );
            assert_eq!(
                names(&src),
                ["Pager", "Pager.next", "Pager.render"],
                "{line}"
            );
        }
    }

    #[test]
    fn a_comment_belongs_to_what_follows_it() {
        let src = "/** The file. */\n/* eslint-disable */\nexport function a() {}\n/** Matches src/*.ts files. */\n// and more\nexport function b() {}\n/** Of b. */\nexport function c() {}\n";
        assert_eq!(symbol(src, "a").doc, None);
        assert_eq!(symbol(src, "b").doc, None);
        assert_eq!(symbol(src, "c").doc.as_deref(), Some("Of b."));
        let one = "/** Matches src/*.ts files. */\nexport function b() {}\n";
        assert_eq!(
            symbol(one, "b").doc.as_deref(),
            Some("Matches src/*.ts files.")
        );
    }

    #[test]
    fn without_semicolons_nothing_is_missed() {
        let src = "class Queue {\n  items = []\n  add(one) {\n    this.items.push(one)\n  }\n  size = () => this.items.length\n  clear() { this.items = [] }\n}\nconst run = (queue) => queue.items.map((one) => one())\nconst stop = function () {\n}\nfunction last() {}\n";
        let expected = [
            "Queue",
            "Queue.add",
            "Queue.clear",
            "Queue.size",
            "last",
            "run",
            "stop",
        ];
        assert_eq!(names(src), expected);
        assert_eq!(symbol(src, "last").line, 12);
    }

    #[test]
    fn the_functions_of_an_object_have_its_name() {
        let src = "export const routes = {\n  path: '/',\n  /** Shows it. */\n  get(id) {\n    return id;\n  },\n  remove: async (id) => {\n  },\n  'with-dash': function () {},\n  admin: {\n    list() {},\n  },\n};\nconst own = { a() {} };\n";
        let all = names(src);
        for name in [
            "routes",
            "routes.get",
            "routes.remove",
            "routes.admin.list",
            "own.a",
        ] {
            assert!(all.contains(&name.to_string()), "{name} is not in {all:?}");
        }
        assert!(
            !all.contains(&"own".to_string()),
            "a constant of the file's own"
        );
        assert_eq!(private_names(src), ["own.a"]);
        assert_eq!(symbol(src, "routes.get").doc.as_deref(), Some("Shows it."));
    }

    #[test]
    fn a_commonjs_module_has_what_it_exports() {
        let src = "module.exports = function serve(port) {\n};\nexports.close = function (cb) {\n};\nmodule.exports.open = (path) => path;\nfunction Server(port) {\n}\nServer.prototype.listen = function listen(cb) {\n};\nServer.of = () => new Server();\nfunction own() {\n}\nfunction later() {\n}\nexports.later = later;\n";
        let expected = [
            "Server",
            "Server.listen",
            "Server.of",
            "close",
            "later",
            "open",
            "own",
            "serve",
        ];
        assert_eq!(names(src), expected);
        let private = private_names(src);
        assert!(private.contains(&"own".to_string()), "{private:?}");
        for public in ["serve", "close", "open", "later"] {
            assert!(!private.contains(&public.to_string()), "{public}");
        }
        // Without a name it is what the file is.
        assert_eq!(names("module.exports = (a) => {\n};\n"), ["module.exports"]);
        assert_eq!(names("export default (a) => {\n};\n"), ["default"]);
        let list = "const a = () => {};\nconst b = () => {};\nconst c = () => {};\nmodule.exports = { a, key: b };\n";
        assert_eq!(private_names(list), ["c"]);
        for src in [
            "exports = module.exports = start;\nfunction start() {}\n",
            "var app = module.exports = start;\nfunction start() {}\n",
            "function start() {}\nexports = module.exports = { start };\n",
        ] {
            assert_eq!(names(src), ["start"], "{src}");
            assert!(private_names(src).is_empty(), "{src}");
        }
    }

    #[test]
    fn an_export_list_makes_a_name_public() {
        let src = "function a() {}\nclass B {\n  run() {}\n}\nfunction c() {}\nfunction d() {}\nexport { a, B as Bee };\nexport { d } from './other';\nexport default c;\n";
        assert_eq!(private_names(src), ["d"]);
        let file = parse(src, false);
        let public: Vec<&str> = file.symbols.iter().map(|s| s.name.as_str()).collect();
        for name in ["a", "B", "B.run", "c"] {
            assert!(public.contains(&name), "{name} is not in {public:?}");
        }
    }

    #[test]
    fn types_say_what_they_are() {
        let src = "export type Id = string | number;\ntype Handler<T = {}> =\n  | ((event: T) => void)\n  | null;\nexport const enum Level { Low, High }\nexport interface Shape {\n  area(): number;\n}\nconst type = 1;\n";
        assert_eq!(names(src), ["Handler", "Id", "Level", "Shape"]);
        let id = symbol(src, "Id");
        assert!(id.signature.contains("string | number"), "{}", id.signature);
        let handler = symbol(src, "Handler");
        assert_eq!(handler.kind, SymbolKind::Type);
        assert!(
            handler.signature.contains("(event: T) => void"),
            "{}",
            handler.signature
        );
    }

    #[test]
    fn declarations_and_namespaces_are_read() {
        let src = "declare module 'app' {\n  export function start(port: number): void;\n  export class App {\n    stop(): void;\n  }\n}\nexport declare function version(): string;\nexport namespace Util {\n  export function trim(s: string) {\n  }\n}\n";
        let all = names(src);
        for name in ["start", "App", "version", "trim"] {
            assert!(all.contains(&name.to_string()), "{name} is not in {all:?}");
        }
        let wrapped = "(function () {\n  'use strict';\n  function inside() {\n    function deeper() {}\n  }\n})();\n";
        assert_eq!(names(wrapped), ["inside"]);
    }

    #[test]
    fn only_a_long_function_has_places_inside() {
        let around = |lines: usize| {
            let filler = "    step();\n".repeat(lines);
            format!("export function setup() {{\n    function patch(a) {{\n    }}\n    const unmount = () => {{\n    }};\n{filler}}}\n")
        };
        assert_eq!(names(&around(20)), ["setup"]);
        let long = around(LONG_FUNCTION);
        assert_eq!(names(&long), ["setup", "setup.patch", "setup.unmount"]);
        assert_eq!(private_names(&long), ["setup.patch", "setup.unmount"]);
        assert_eq!(parse(&long, false).symbols.len(), 1);
    }

    #[test]
    fn broken_and_odd_files_are_survived() {
        for src in [
            "",
            "{",
            "}}}}",
            "export function",
            "export function (",
            "class {",
            "class A { b(",
            "class A { b() {",
            "const a =",
            "const a = {",
            "const a = { b: ",
            "type A<",
            "type A = ",
            "module.exports =",
            "Object.assign(a, {",
            "export default",
            "export {",
            "class É { ü() {} }\nconst ñ = { 'é': () => {} }",
            "const a = wrap(wrap(wrap(",
            "/** é */ /** */ function a() {}",
            "@",
            "class A { @",
            "class A { @x( b() {} }",
        ] {
            for cut in (0..=src.len()).filter(|cut| src.is_char_boundary(*cut)) {
                parse(&src[..cut], true);
            }
        }
    }

    #[test]
    fn parse_export_function() {
        let src = r#"
/**
 * Validates user authentication token.
 */
export async function validateToken(token: string): Promise<Claims> {
    return verify(token);
}
"#;
        let result = parse(src, false);
        assert!(result.exports.contains(&"validateToken".to_string()));
        assert_eq!(result.symbols.len(), 1);
        assert_eq!(result.symbols[0].kind, SymbolKind::Function);
    }

    #[test]
    fn types_with_braces_and_arrows_hide_no_function() {
        for (src, signature) in [
            (
                "export function debounce<F extends (...args: any[]) => void>(fn: F) {\n}\n",
                "function debounce(fn: F)",
            ),
            (
                "export function pair(s: string): { key: string; value: string } {\n}\n",
                "function pair(s: string): { key: string; value: string }",
            ),
            (
                "export async function get(): Promise<{ ok: boolean }> {\n}\n",
                "function get(): Promise<{ ok: boolean }>",
            ),
            (
                "export function wrap(end = \")\"): (a: number) => { b: A } | null {\n}\n",
                "function wrap(end = \")\"): (a: number) => { b: A } | null",
            ),
            (
                "export function isPair(x: any): x is Pair {\n}\n",
                "function isPair(x: any): x is Pair",
            ),
        ] {
            let file = parse(src, false);
            assert_eq!(file.symbols.len(), 1, "{src}");
            assert_eq!(file.symbols[0].signature, signature);
        }
        let overloads = "export function get(a: string): Promise<{ ok: boolean }>;\nexport function get(a: number): string\nexport function get(a: any): any {\n}\n";
        assert_eq!(parse(overloads, false).symbols.len(), 1);
        // Without a body in the file it is a declaration, and a place too.
        let next = "export function get(a: string): string\ninterface Shape {\n}\n";
        assert_eq!(names(next), ["Shape", "get"]);
        let imported = "export function get(): import(\"./a\").A {\n}\n";
        assert_eq!(parse(imported, false).symbols.len(), 1);
        // What a template and a regular expression hold hides nothing below.
        let quotes = "export const has = (s: string) => /[/*]/.test(s);\nexport function a(x: string) {\n    return `${x.replace(/'/g, \"&apos;\")}`;\n}\nexport function b() {\n    return `ok`;\n}\n";
        let names: Vec<String> = parse(quotes, false)
            .symbols
            .into_iter()
            .map(|s| s.name)
            .collect();
        assert!(names.contains(&"a".to_string()) && names.contains(&"b".to_string()));
        let typed = "const format: (n: number) => string = (n) => `${n}`;\n";
        assert_eq!(parse(typed, true).symbols.len(), 1);
        let text = "/*\nfunction old() {\n}\n*/\nconst page = `\nfunction shown() {\n}\n`;\n";
        assert!(parse(text, true).symbols.is_empty());
    }

    #[test]
    fn what_is_not_exported_follows_the_flag() {
        let src = "function inner(cb: (n: number) => void): void {\n}\nconst local = async (a: string) => {\n};\nexport default function main() {\n}\nclass Store {\n}\n";
        let names = |include_private| -> Vec<String> {
            let mut all: Vec<String> = parse(src, include_private)
                .symbols
                .into_iter()
                .map(|s| s.name)
                .collect();
            all.sort();
            all
        };
        assert_eq!(names(false), ["main"]);
        assert_eq!(names(true), ["Store", "inner", "local", "main"]);
        assert_eq!(parse(src, true).exports, ["main"]);
    }

    #[test]
    fn parse_export_class() {
        let src = r#"
export class AuthService {
    validate() {}
}
"#;
        let result = parse(src, false);
        assert!(result.exports.contains(&"AuthService".to_string()));
        assert!(result.key_types.contains(&"AuthService class".to_string()));
    }

    #[test]
    fn class_signature_includes_member_digest() {
        let src = r#"
export class AuthService {
    private store: Store;
    async validateToken(token: string): Promise<Claims> { return verify(token); }
    refresh() {}
}
"#;
        let result = parse(src, false);
        let c = result.symbols.iter().find(|s| s.name == "AuthService").unwrap();
        assert!(c.signature.contains("members:"), "got: {}", c.signature);
        assert!(c.signature.contains("validateToken"));
        assert!(c.signature.contains("refresh"));
        assert!(c.signature.contains("store"));
        // a call inside a method body must not leak into the digest
        assert!(!c.signature.contains("verify"), "got: {}", c.signature);
    }

    #[test]
    fn interface_signature_includes_member_digest() {
        let src = r#"
export interface Resolver {
    resolve(url: string): Match;
    pattern: string;
}
"#;
        let result = parse(src, false);
        let i = result.symbols.iter().find(|s| s.name == "Resolver").unwrap();
        assert!(i.signature.contains("resolve"), "got: {}", i.signature);
        assert!(i.signature.contains("pattern"));
    }

    #[test]
    fn parse_imports() {
        let src = r#"
import express from 'express';
import { Router } from 'express';
import './styles.css';
"#;
        let result = parse(src, false);
        assert!(result.imports.contains(&"express".to_string()));
        assert!(!result.imports.iter().any(|i| i.starts_with('.')));
    }

    #[test]
    fn detect_react() {
        let src = "import React from 'react';\nconst [state, setState] = useState(0);";
        let result = parse(src, false);
        assert!(result.patterns.contains(&"react_component".to_string()));
    }
}
