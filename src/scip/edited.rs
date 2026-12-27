//! Which functions and types an edit is in.
//!
//! Before an agent changes a function, a hook looks up what is remembered about
//! it. All the hook has is the file and the text that is going to be replaced.
//! The index knows where each symbol is, but as of the last ingest: after a few
//! edits its line numbers are off.
//!
//! So this reads the file, and goes by indentation and the words that declare
//! something. That is no parser. Code that isn't indented as usual, or text at
//! the margin in the middle of a function, gives no name or a wrong one. The
//! caller only takes names of symbols the file is known to define, so a wrong
//! one finds nothing.

use std::borrow::Cow;
use std::ops::Range;

use crate::scip::names::base_name;

/// An edit that touches more than this isn't about any of them in particular.
const MOST_SYMBOLS: usize = 5;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Language {
    Rust,
    Python,
    /// And JavaScript.
    TypeScript,
    Go,
    Java,
}

fn language_of(path: &str) -> Option<Language> {
    let (_, extension) = path.rsplit_once('.')?;
    Some(match extension.to_ascii_lowercase().as_str() {
        "rs" => Language::Rust,
        "py" | "pyi" => Language::Python,
        "ts" | "tsx" | "mts" | "cts" | "js" | "jsx" | "mjs" | "cjs" => Language::TypeScript,
        "go" => Language::Go,
        "java" => Language::Java,
        _ => return None,
    })
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Kind {
    /// Or a macro.
    Function,
    Type,
    /// What Rust adds to a type somewhere else. It says whose the functions in
    /// it are.
    Impl,
}

/// What a line declares.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Declared<'s> {
    kind: Kind,
    name: &'s str,
    /// The type, if the line itself has it: `func (s *Server) Run()`.
    of: Option<&'s str>,
}

/// A declaration, and how far it is indented. What follows it and is indented
/// further belongs to it.
#[derive(Debug, Clone, Copy)]
struct Scope<'s> {
    indent: usize,
    declared: Declared<'s>,
    /// How far what is directly in it is indented, by the lines so far.
    inside: usize,
}

/// Where an edit is: the lines that change or go away. Or, if there are none,
/// before the first of them, with what the new text looks like.
struct Place {
    lines: Range<usize>,
    added: Option<Added>,
}

struct Added {
    indent: usize,
    /// Nothing but comments and attributes.
    is_comment: bool,
}

/// The functions and types that `edits`, pairs of the text replaced and the new
/// one, change in the file: `name`, or `Type::name` for a method. In the order
/// of the file, for functions in functions the inner one first. A type is only
/// named if it is changed outside of its functions. Empty if the language isn't
/// known, or if what is replaced isn't in the file, or in more than one place.
///
/// `source` is the file as it is before the edits.
pub fn edited_symbols(path: &str, source: &str, edits: &[(String, String)]) -> Vec<String> {
    let Some(language) = language_of(path) else {
        return Vec::new();
    };
    let source = with_plain_line_ends(source);
    let places: Vec<Place> = edits
        .iter()
        .filter_map(|(old, new)| {
            let (old, new) = (with_plain_line_ends(old), with_plain_line_ends(new));
            place(language, &source, &old, &new)
        })
        .collect();
    let Some(end) = places.iter().map(|place| place.lines.end).max() else {
        return Vec::new();
    };
    let mut found = Found::default();
    let mut open: Vec<Scope> = Vec::new();
    // How far an edited comment is indented that may belong to what comes next.
    let mut comment: Option<usize> = None;
    for (at, line) in source.split('\n').chain([""]).enumerate() {
        for place in places.iter().filter(|place| place.lines == (at..at)) {
            match &place.added {
                Some(added) if added.is_comment => comment = Some(added.indent),
                Some(added) => found.add(&open, added.indent),
                None => {}
            }
        }
        if at >= end && comment.is_none() {
            break;
        }
        let indent = indent_of(line);
        let text = line.trim();
        if text.is_empty() {
            if let Some(indent) = comment.take() {
                found.add(&open, indent);
            }
            continue;
        }
        let is_edited = places.iter().any(|place| place.lines.contains(&at));
        if is_comment(language, text) {
            if is_edited {
                comment = Some(indent);
            }
            continue;
        }

        // `) -> Result<()> {` is still the function, and `}` is its end.
        let goes_on = text.starts_with(['}', ')', ']', '>', '{'])
            || text.starts_with("->")
            || text.split(' ').next() == Some("where");
        let still_open = open
            .iter()
            .take_while(|scope| scope.indent < indent + usize::from(goes_on))
            .count();
        let around = open[..still_open].last_mut().filter(|_| !goes_on);
        let within = around.and_then(|scope| {
            scope.inside = scope.inside.min(indent);
            (scope.inside == indent).then_some(scope.declared.kind)
        });
        let declared = match goes_on {
            true => None,
            false => declaration(language, text, within),
        };
        let scope = |declared| Scope {
            indent,
            declared,
            inside: usize::MAX,
        };
        if let Some(of_comment) = comment.take() {
            let is_about_this = declared.is_some() && (indent..indent + 2).contains(&of_comment);
            if !is_about_this {
                found.add(&open, of_comment);
            }
            open.truncate(still_open);
            open.extend(declared.map(scope));
            if is_about_this {
                found.add(&open, usize::MAX);
            }
        } else {
            open.truncate(still_open);
            open.extend(declared.map(scope));
        }
        if is_edited {
            found.add(&open, usize::MAX);
        }
        let ends = goes_on && without_comment(text).ends_with(';');
        if ends || is_end(text) || (declared.is_some() && is_whole(text)) {
            open.retain(|scope| scope.indent < indent);
        }
    }
    found.names.truncate(MOST_SYMBOLS);
    found.names
}

/// A line of code without the comment after it.
fn without_comment(text: &str) -> &str {
    text.split("//").next().unwrap_or(text).trim_end()
}

/// Whether a line ends what is indented as far as it is. `}) {` goes on.
fn is_end(text: &str) -> bool {
    without_comment(text).trim_end_matches(';') == "}"
}

/// Whether a declaration ends in the line it starts in: `struct Unit;` or
/// `fn get() { 1 }`.
fn is_whole(text: &str) -> bool {
    let text = without_comment(text);
    let count = |bracket| text.matches(bracket).count();
    match count('{') {
        0 => text.ends_with(';'),
        opened => text.ends_with(['}', ';']) && opened == count('}'),
    }
}

#[derive(Default)]
struct Found {
    names: Vec<String>,
}

impl Found {
    /// What something is in that is indented this far.
    fn add(&mut self, open: &[Scope], indent: usize) {
        let count = open.iter().take_while(|s| s.indent < indent).count();
        let around = &open[..count];
        let mut is_in_function = false;
        for (depth, scope) in around.iter().enumerate().rev() {
            let Declared { kind, name, of } = scope.declared;
            if kind != Kind::Function {
                continue;
            }
            is_in_function = true;
            let outer = depth.checked_sub(1).map(|outer| around[outer].declared);
            let of = of.or(outer
                .filter(|outer| outer.kind != Kind::Function)
                .map(|outer| outer.name));
            self.add_name(match of {
                Some(of) => format!("{of}::{name}"),
                None => name.to_string(),
            });
        }
        if let Some(last) = around.last().filter(|_| !is_in_function) {
            if last.declared.kind == Kind::Type {
                self.add_name(last.declared.name.to_string());
            }
        }
    }

    fn add_name(&mut self, name: String) {
        if !self.names.contains(&name) {
            self.names.push(name);
        }
    }
}

fn with_plain_line_ends(text: &str) -> Cow<'_, str> {
    match text.contains("\r\n") {
        true => text.replace("\r\n", "\n").into(),
        false => text.into(),
    }
}

fn indent_of(line: &str) -> usize {
    line.len() - line.trim_start().len()
}

/// Where in the file `old` becomes `new`. An edit quotes the lines around what
/// it changes to say where it is; they are left out.
fn place(language: Language, source: &str, old: &str, new: &str) -> Option<Place> {
    if old.trim().is_empty() {
        return None;
    }
    let at = source.find(old)?;
    if source.rfind(old) != Some(at) {
        // It doesn't say which of them.
        return None;
    }
    let first = source[..at].matches('\n').count();
    let old: Vec<&str> = old.split('\n').collect();
    let new: Vec<&str> = new.split('\n').collect();
    let before = old.iter().zip(&new).take_while(|(a, b)| a == b).count();
    let rest = old.len().min(new.len()) - before;
    let from_the_end = old.iter().rev().zip(new.iter().rev());
    let after = from_the_end.take(rest).take_while(|(a, b)| a == b).count();
    let is_blank = |line: &&&str| line.trim().is_empty();
    let mut lines = first + before..first + old.len() - after;
    if old[before..old.len() - after].iter().all(|l| is_blank(&l)) {
        // Filling an empty line is adding something before the next one.
        lines.start = lines.end;
    }
    let added: Vec<_> = new[before..new.len() - after]
        .iter()
        .filter(|line| !is_blank(line))
        .collect();
    if lines.is_empty() && added.is_empty() {
        return None;
    }
    let is_comment = added.iter().all(|line| is_comment(language, line.trim()));
    let added = added.first().map(|line| Added {
        indent: indent_of(line),
        is_comment,
    });
    Some(Place { lines, added })
}

/// Whether a line is only a comment, an attribute or a decorator: it may belong
/// to what is declared after it, and says nothing about where it is.
fn is_comment(language: Language, text: &str) -> bool {
    let starts = |with: &[&str]| with.iter().any(|with| text.starts_with(with));
    // One that goes on in the next line is code: it ends what is before it.
    let is_closed = || text.matches('(').count() == text.matches(')').count();
    match language {
        Language::Rust => starts(&["//"]) || (starts(&["#[", "#!["]) && text.ends_with(']')),
        Language::Python => starts(&["#"]) || (starts(&["@"]) && is_closed()),
        Language::Go => starts(&["//", "/*", "*"]),
        Language::TypeScript | Language::Java => {
            // `@Override public void run() {` has all in one line.
            let has_code = || without_comment(text).ends_with(['{', '}', ';']);
            starts(&["//", "/*", "*"]) || (starts(&["@"]) && is_closed() && !has_code())
        }
    }
}

/// The word a text starts with, and what follows it and the space after.
fn first_word(text: &str) -> (&str, &str) {
    let is_part = |c: char| c.is_alphanumeric() || matches!(c, '_' | '$');
    let end = text.find(|c| !is_part(c)).unwrap_or(text.len());
    (&text[..end], text[end..].trim_start())
}

/// `rest` without what is between a pair of brackets it starts with.
fn without_brackets(rest: &str, open: char, close: char) -> &str {
    let mut depth = 0;
    let mut before = ' ';
    for (at, c) in rest.char_indices() {
        if c == open {
            depth += 1;
        } else if c == close && before != '-' {
            depth -= 1;
        }
        if depth == 0 {
            let end = if at == 0 { 0 } else { at + c.len_utf8() };
            return rest[end..].trim_start();
        }
        before = c;
    }
    // Goes on in the next line.
    ""
}

/// The words of a language that declare something, and those that may stand
/// before them.
struct Words {
    before: &'static [&'static str],
    function: &'static str,
    types: &'static [&'static str],
}

fn words(language: Language) -> Words {
    let (before, function, types): (&[_], _, &[_]) = match language {
        Language::Rust => (
            &[
                "pub", "default", "const", "async", "unsafe", "safe", "extern",
            ],
            "fn",
            &["struct", "enum", "union", "trait", "type"],
        ),
        Language::Python => (&["async"], "def", &["class"]),
        Language::TypeScript => (
            &["export", "default", "declare", "abstract", "async", "const"],
            "function",
            &["class", "interface", "enum", "type"],
        ),
        Language::Go => (&[], "func", &["type"]),
        Language::Java => (
            &[
                "public",
                "protected",
                "private",
                "static",
                "final",
                "abstract",
                "sealed",
                "strictfp",
            ],
            // It has no such word.
            "",
            &["class", "interface", "enum", "record"],
        ),
    };
    Words {
        before,
        function,
        types,
    }
}

/// What a line of code declares. `within` is what it is directly in: a method
/// of TypeScript or Java has no word that says it is one.
fn declaration(language: Language, text: &str, within: Option<Kind>) -> Option<Declared<'_>> {
    let words = words(language);
    let (mut word, mut rest) = first_word(text);
    while words.before.contains(&word) {
        if word == "pub" && rest.starts_with('(') {
            rest = without_brackets(rest, '(', ')');
        }
        if let Some(abi) = rest.strip_prefix('"').filter(|_| word == "extern") {
            rest = abi
                .split_once('"')
                .map_or("", |(_, rest)| rest.trim_start());
        }
        (word, rest) = first_word(rest);
    }
    let mut of = None;
    let (kind, name) = match (language, word) {
        (Language::Rust, "impl") => (Kind::Impl, self_type(rest)),
        (Language::Rust, "macro_rules") => (
            Kind::Function,
            first_word(rest.strip_prefix('!')?.trim_start()).0,
        ),
        // A function without a name, as a value.
        (Language::Go, "func") if text.starts_with("func(") => return None,
        _ if !word.is_empty() && word == words.function => {
            if language == Language::Go && rest.starts_with('(') {
                let (receiver, name) = rest[1..].split_once(')')?;
                let receiver = receiver.split('[').next().unwrap_or(receiver);
                of = receiver.rsplit([' ', '*']).next();
                rest = name;
            }
            // `function* items()`
            let rest = rest.trim_start_matches(['*', ' ']);
            (Kind::Function, first_word(rest).0)
        }
        _ if words.types.contains(&word) => (Kind::Type, first_word(rest).0),
        (Language::TypeScript | Language::Java, _) if within == Some(Kind::Type) => {
            (Kind::Function, method_name(language, text)?)
        }
        _ => return None,
    };
    (!name.is_empty()).then_some(Declared { kind, name, of })
}

/// `Store` of `<T> fmt::Display for Store<T> where T: Clone {`.
fn self_type(rest: &str) -> &str {
    let rest = match rest.starts_with('<') {
        true => without_brackets(rest, '<', '>'),
        false => rest,
    };
    let rest = rest.split('{').next().unwrap_or(rest);
    let rest = rest.split(" where ").next().unwrap_or(rest).trim();
    let rest = rest.strip_suffix(" where").unwrap_or(rest);
    let rest = rest.rsplit(" for ").next().unwrap_or(rest);
    base_name(rest.trim())
}

/// `load` of `protected async load<T>(path: string) {` or `Map<K, V> load(`.
fn method_name(language: Language, text: &str) -> Option<&str> {
    const NO_NAMES: &[&str] = &["if", "for", "while", "switch", "catch", "return", "super"];
    let head = match text.split_once('(') {
        Some((head, _)) => head,
        // Type parameters that go on in the next line. In Java they come
        // before the name.
        None if language == Language::TypeScript => text.strip_suffix('<')?,
        None => return None,
    };
    // Type parameters after the name, not those of the type before it.
    let mut head = head.trim_end();
    let mut depth = 0;
    while head.ends_with('>') || depth > 0 {
        let bracket = head.rfind(['<', '>'])?;
        depth += if head[bracket..].starts_with('>') {
            1
        } else {
            -1
        };
        head = &head[..bracket];
        if depth == 0 {
            head = head.trim_end();
        }
    }
    // The value or the type of a field is no method.
    if head.contains(['=', ';', '"', '\'', ':']) {
        return None;
    }
    let is_part = |c: char| c.is_alphanumeric() || matches!(c, '_' | '$');
    let (before, name) = head.split_at(head.trim_end_matches(is_part).len());
    (!name.is_empty() && !before.ends_with('@') && !NO_NAMES.contains(&name)).then_some(name)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The names for replacing `old` by `new`.
    fn edited(path: &str, source: &str, old: &str, new: &str) -> Vec<String> {
        edited_symbols(path, source, &[(old.into(), new.into())])
    }

    const RUST: &str = r#"
//! A store.

/// Keeps things.
pub struct Store<T> {
    items: Vec<T>,
}

impl<T: Fn() -> u8> fmt::Display for Store<T>
where
    T: Clone,
{
    fn fmt(&self, f: &mut Formatter) -> fmt::Result {
        write!(f, "store")
    }
}

impl<T> Store<T> {
    /// Opens it.
    #[must_use]
    pub(crate) async fn open(
        path: &Path,
    ) -> Result<Self> {
        if path.exists() {
            read(path)?;
        }

        // Nothing there yet.
        create(path)
    }

    pub const fn len(&self) -> usize {
        self.items.len()
    }
}

macro_rules! store {
    () => {
        Store::new()
    };
}

fn outer() {
    fn inner() {
        one();
    }
    two();
}

unsafe extern "C" fn raw() {}

const LIMIT: usize = 3;
"#;

    #[test]
    fn a_line_belongs_to_the_function_around_it() {
        let rust = |old: &str| edited("src/store.rs", RUST, old, "changed();");
        assert_eq!(rust("read(path)?;"), ["Store::open"]);
        assert_eq!(rust("        create(path)"), ["Store::open"]);
        assert_eq!(rust("path: &Path,"), ["Store::open"]);
        assert_eq!(rust("        // Nothing there yet."), ["Store::open"]);
        assert_eq!(rust("write!(f, \"store\")"), ["Store::fmt"]);
        assert_eq!(rust("self.items.len()"), ["Store::len"]);
        assert_eq!(rust("items: Vec<T>"), ["Store"]);
        assert_eq!(rust("Store::new()"), ["store"]);
        assert_eq!(rust("one();"), ["inner", "outer"]);
        assert_eq!(rust("two();"), ["outer"]);
        assert_eq!(rust("fn raw() {}"), ["raw"]);
        assert_eq!(rust("const LIMIT: usize = 3;"), [""; 0]);
        assert_eq!(rust("    T: Clone,"), [""; 0]);
        assert_eq!(rust("//! A store."), [""; 0]);
        assert_eq!(rust("not in the file"), [""; 0]);
        assert_eq!(rust(""), [""; 0]);
    }

    #[test]
    fn what_stands_before_a_declaration_belongs_to_it() {
        let rust = |old: &str| edited("src/store.rs", RUST, old, "/// Other");
        assert_eq!(rust("/// Keeps things."), ["Store"]);
        assert_eq!(rust("    /// Opens it."), ["Store::open"]);
        assert_eq!(rust("    #[must_use]"), ["Store::open"]);
        let more = "    /// Opens it.\n    /// Or makes one.\n    #[must_use]";
        let old = "    /// Opens it.\n    #[must_use]";
        assert_eq!(edited("a.rs", RUST, old, more), ["Store::open"]);
        // Where there was an empty line.
        let source = "fn one() {\n    a();\n\n    b();\n}\n\nfn two() {\n    b();\n}\n";
        let fill = |old: &str, new| edited("a.rs", source, old, &old.replacen("\n\n", new, 1));
        assert_eq!(fill("}\n\nfn two", "\n/// Does two.\n"), ["two"]);
        assert_eq!(fill("a();\n\n    b();", "\n    c();\n"), ["one"]);
        assert_eq!(fill("}\n\nfn two", "\nfn three() {}\n"), [""; 0]);
    }

    #[test]
    fn lines_that_only_say_where_do_not_count() {
        let old = "        create(path)\n    }\n\n    pub const fn len(&self) -> usize {";
        let new = old.replace("create", "make");
        assert_eq!(edited("a.rs", RUST, old, &new), ["Store::open"]);
        let windows = RUST.replace('\n', "\r\n");
        assert_eq!(edited("a.rs", &windows, old, &new), ["Store::open"]);
        assert_eq!(edited("a.rs", RUST, old, old), [""; 0]);
    }

    #[test]
    fn a_new_function_is_not_in_the_one_before_it() {
        let end = "        self.items.len()\n    }\n";
        let and = |more: &str| edited("a.rs", RUST, end, &format!("{end}{more}"));
        assert_eq!(
            and("\n    fn is_empty(&self) -> bool {\n        true\n    }\n"),
            [""; 0]
        );
        let new = "        self.items.len()\n            + 1\n    }\n";
        assert_eq!(edited("a.rs", RUST, end, new), ["Store::len"]);
        // One after the last line of a function that ends without a bracket.
        let python = "def one():\n    a()\n\ndef two():\n    b()\n";
        let after_a = |new| edited("a.py", python, "    a()\n", new);
        let last = |new| edited("a.py", python, "    b()\n", new);
        assert_eq!(last("    b()\n\n    c()\n"), ["two"]);
        assert_eq!(last("    b()\n\ndef three():\n    c()\n"), [""; 0]);
        assert_eq!(after_a("    a()\n    c()\n"), ["one"]);
        assert_eq!(after_a("    a()\n\ndef three():\n    c()\n"), [""; 0]);
    }

    #[test]
    fn an_edit_of_everything_names_only_the_first() {
        let many: String = (0..9).map(|n| format!("fn f{n}() {{}}\n")).collect();
        assert_eq!(
            edited("a.rs", &many, &many, ""),
            ["f0", "f1", "f2", "f3", "f4"]
        );
        let edits = [("f3() {}", "x"), ("f1() {}", "y")];
        let edits = edits.map(|(old, new)| (old.to_string(), new.to_string()));
        assert_eq!(edited_symbols("a.rs", &many, &edits), ["f1", "f3"]);
    }

    #[test]
    fn python() {
        let source = r#"
class Store(Base):
    """Keeps things."""

    limit = 3

    @cached
    async def load(
        self,
        path: str,
    ) -> dict[str, int]:
        """Loads it."""
        for line in path:
            use(line)
        return {}


def main():
    run()
"#;
        let python = |old: &str| edited("clients/store.py", source, old, "x");
        assert_eq!(python("use(line)"), ["Store::load"]);
        assert_eq!(python("path: str,"), ["Store::load"]);
        assert_eq!(python("    @cached"), ["Store::load"]);
        assert_eq!(python("        return {}"), ["Store::load"]);
        assert_eq!(python("limit = 3"), ["Store"]);
        assert_eq!(python("run()"), ["main"]);
    }

    #[test]
    fn typescript() {
        let source = r#"
export default class Pool<T> extends Base {
  private size = max(1);

  /**
   * Takes one.
   */
  protected async take<K extends keyof T>(key: K): Promise<T[K]> {
    if (this.size) {
      wait();
    }
  }

  get free() { return 1; }
}

export interface Options {
  size: number;
}

export async function* items(pool: Pool) {
  yield pool;
}
"#;
        let typescript = |old: &str| edited("src/pool.tsx", source, old, "x");
        assert_eq!(typescript("wait();"), ["Pool::take"]);
        assert_eq!(typescript("   * Takes one."), ["Pool::take"]);
        assert_eq!(typescript("return 1;"), ["Pool::free"]);
        assert_eq!(typescript("max(1)"), ["Pool"]);
        assert_eq!(typescript("size: number;"), ["Options"]);
        assert_eq!(typescript("yield pool;"), ["items"]);
    }

    #[test]
    fn go() {
        let source = "type Pool struct {\n\tsize int\n}\n\n\
            // Take takes one.\nfunc (p *Pool[T]) Take(n int) error {\n\treturn nil\n}\n\n\
            func New() *Pool {\n\treturn &Pool{}\n}\n";
        let go = |old: &str| edited("pool.go", source, old, "x");
        assert_eq!(go("return nil"), ["Pool::Take"]);
        assert_eq!(go("// Take takes one."), ["Pool::Take"]);
        assert_eq!(go("return &Pool{}"), ["New"]);
        assert_eq!(go("size int"), ["Pool"]);
    }

    #[test]
    fn java() {
        let source = r#"
public final class Pool<T> {
    private final Map<K, V> byName = new HashMap<>();

    @Override
    public synchronized Map<String, List<T>> take(String key) throws IOException {
        return find(key);
    }

    Pool(int size) {
        this.size = size;
    }
}
"#;
        let java = |old: &str| edited("src/Pool.java", source, old, "x");
        assert_eq!(java("return find(key);"), ["Pool::take"]);
        assert_eq!(java("    @Override"), ["Pool::take"]);
        assert_eq!(java("this.size = size;"), ["Pool::Pool"]);
        assert_eq!(java("new HashMap<>()"), ["Pool"]);
    }

    #[test]
    fn what_is_in_two_places_is_in_neither() {
        let source = "fn one() {\n    save();\n}\n\nfn two() {\n    save();\n}\n";
        assert_eq!(edited("a.rs", source, "save();", "keep();"), [""; 0]);
        let more = "fn two() {\n    save();";
        assert_eq!(
            edited("a.rs", source, more, "fn two() {\n    keep();"),
            ["two"]
        );
    }

    #[test]
    fn a_function_ends_at_its_bracket() {
        let source = "\
class Pool {
  take({
    key,
  }) {
    return key;
  }

  /*
   * How long to wait.
   */
  timeout = 5000;

  get free() { return 1; } // of all

  /*
   * How many.
   */
  size = 1;

  put() {
    all();
  } // put

  /*
   * How old.
   */
  age = 1;
}

/*
 * The most there are.
 */
const LIMIT = 3;
";
        let typescript = |old: &str| edited("src/pool.ts", source, old, "x");
        assert_eq!(typescript("return key;"), ["Pool::take"]);
        assert_eq!(typescript("    key,"), ["Pool::take"]);
        assert_eq!(typescript("   * How long to wait."), ["Pool"]);
        assert_eq!(typescript("   * How many."), ["Pool"]);
        assert_eq!(typescript("   * How old."), ["Pool"]);
        assert_eq!(typescript("return 1;"), ["Pool::free"]);
        assert_eq!(typescript(" * The most there are."), [""; 0]);
    }

    #[test]
    fn a_declaration_over_several_lines() {
        let rust = "pub fn load<\n    T: Clone,\n>(path: &Path) {\n    read(path);\n}\n";
        assert_eq!(edited("a.rs", rust, "read(path);", "x"), ["load"]);
        let typescript =
            "class Pool {\n  async load<\n    T,\n  >(path: string) {\n    read(path);\n  }\n}\n";
        assert_eq!(
            edited("a.ts", typescript, "read(path);", "x"),
            ["Pool::load"]
        );
        // No method, however it looks.
        let java =
            "class Pool\n        extends Base {\n    static {\n        read(path);\n    }\n\n    \
            void load() {\n        go();\n    }\n}\n";
        assert_eq!(edited("a.java", java, "read(path);", "x"), ["Pool"]);
        assert_eq!(edited("a.java", java, "go();", "x"), ["Pool::load"]);
        let java = "class Pool\n{\n    void load()\n    {\n        go();\n    }\n}\n";
        assert_eq!(edited("a.java", java, "go();", "x"), ["Pool::load"]);
    }

    #[test]
    fn declarations_with_much_around_the_name() {
        let name = |text| method_name(Language::TypeScript, text).unwrap();
        assert_eq!(
            name("take<K extends Map<string, Set<T>>>(key: K) {"),
            "take"
        );
        assert_eq!(
            name("static Map<String, List<T>> take(String key) {"),
            "take"
        );
        assert_eq!(name("<T extends Comparable<T>> T take(T key) {"), "take");
        assert_eq!(name("async take<T = unknown>(key: string) {"), "take");
        assert_eq!(name("take<K extends 'a' | \"b\">(key: K) {"), "take");
        assert_eq!(method_name(Language::Java, "size = max(1);"), None);
        assert_eq!(method_name(Language::Java, "size = max<T>(1);"), None);
        assert_eq!(method_name(Language::Java, "a > b(c)"), Some("b"));
        assert_eq!(method_name(Language::Java, "> (c)"), None);
        assert_eq!(self_type("Store where"), "Store");
        assert_eq!(self_type("Store {"), "Store");
        assert_eq!(
            self_type("<'a, T: Fn(u8) -> u8> From<Map<K, V>> for a::Store<'a, T> where"),
            "Store"
        );
        assert_eq!(self_type("<T: Into<U>,"), "");
    }

    #[test]
    fn what_looks_like_something_else() {
        let python = "def save():\n    write()\n\n\n@app.route(\n    \"/items\",\n)\n\
            def items():\n    return []\n";
        assert_eq!(edited("a.py", python, "\"/items\"", "x"), [""; 0]);
        assert_eq!(edited("a.py", python, "return []", "x"), ["items"]);

        let go = "func Check(name string) Token {\n\treturn with(\n\t\tfunc(s *Session) Token {\n\
            \t\t\treturn find(name)\n\t\t},\n\t)\n}\n";
        assert_eq!(edited("a.go", go, "return find(name)", "x"), ["Check"]);

        let typescript =
            "export interface Store {\n  load(\n    path: string,\n  ): Promise<Item[]>;\n\n\
            \x20 /**\n   * The most.\n   */\n  most: Map<\n    string,\n    number\n  >;\n}\n";
        let edit = |old| edited("a.ts", typescript, old, "x");
        assert_eq!(edit("path: string"), ["Store::load"]);
        assert_eq!(edit("   * The most."), ["Store"]);
        assert_eq!(edit("    number"), ["Store"]);

        let java = r#"
public class Pool<T> {
    @Nullable private String token;
    @Deprecated public void close() { stop(); }
    @SuppressWarnings(
        "unchecked"
    )
    public Pool<
        T
    > copy(int size) {
        return new Pool<>(size);
    }
}
"#;
        let edit = |old| edited("Pool.java", java, old, "x");
        assert_eq!(edit("String token"), ["Pool"]);
        assert_eq!(edit("stop();"), ["Pool::close"]);
        assert_eq!(edit("\"unchecked\""), ["Pool"]);
        assert_eq!(edit("return new Pool<>(size);"), ["Pool"]);
    }

    #[test]
    fn odd_text_does_no_harm() {
        let source =
            "fn é() {\n\tß\n}\n}\n)\n\u{3000}ü\nimpl\nimpl<\npub(\nextern \"\nfunc (\n<>(\n>(\n";
        for path in ["a.rs", "a.py", "a.ts", "a.go", "a.java", "a.", "."] {
            for line in source.lines().chain(["", "\n", "\r\n", source]) {
                for new in ["", "ß", "\n", "\n\n    é\n", source] {
                    edited(path, source, line, new);
                    edited(path, &source.replace('\n', "\r\n"), line, new);
                    edited(path, line, line, new);
                }
            }
        }
        assert_eq!(edited("a.rs", source, "\tß", "x"), ["é"]);
    }

    #[test]
    fn other_files_have_no_symbols() {
        assert_eq!(
            edited("README.md", "fn a() {\n    b();\n}\n", "b();", "c();"),
            [""; 0]
        );
        assert_eq!(edited("Makefile", "a:\n\tb\n", "b", "c"), [""; 0]);
    }
}
