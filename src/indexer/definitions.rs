//! The symbols the code graph says each file defines, to find the one that a
//! symbol of the index stands for.
//!
//! The index names a method by its type too (`Store::open`, `Store.open`). In
//! the graph the id of a symbol says so: `… store/impl#[Store]open().`. Its
//! name there can't be used: tools leave it out, and what stands in for it is
//! a piece of the id.

use std::collections::{HashMap, HashSet};

use crate::indexer::parser::rust::impl_type;
use crate::indexer::scanner::Language;
use crate::{Axil, Record};

/// A symbol where the code graph says it is defined.
#[derive(Debug)]
pub(super) struct Definition {
    pub canonical_id: String,
    owner: Owner,
    /// A field or a variable. A function of the same name comes before it.
    is_value: bool,
    /// First and last line, with the comment above it if the tool that built
    /// the graph counts that in.
    lines: Option<(usize, usize)>,
}

/// What a symbol belongs to.
#[derive(Debug, PartialEq)]
enum Owner {
    Nothing,
    /// A type or an object.
    Named(String),
    /// A function. The index doesn't always name it.
    Function(String),
    /// An object that the id leaves out.
    Object,
    /// The `impl` for something without a name, such as a slice.
    Unnamed,
    /// The id doesn't say.
    Unknown,
}

/// How sure it is that a symbol of the graph is one of the index with the same
/// name, going by what they belong to.
#[derive(Debug, PartialEq)]
enum Fit {
    No,
    /// Only if they are at the same place too.
    AtOnePlace,
    Yes,
}

impl Definition {
    /// The last line, if the symbol is still where the graph saw it: at `line`.
    pub fn end_of(&self, line: usize) -> Option<usize> {
        self.lines.filter(|_| self.has(line)).map(|(_, last)| last)
    }

    fn has(&self, line: usize) -> bool {
        self.lines
            .is_some_and(|(first, last)| (first..=last).contains(&line))
    }

    fn length(&self) -> Option<usize> {
        self.lines.map(|(first, last)| last.saturating_sub(first))
    }

    fn fit(&self, owner: Option<&str>) -> Fit {
        match (&self.owner, owner) {
            (Owner::Unknown, _) | (Owner::Nothing, None) => Fit::Yes,
            (Owner::Named(name), Some(owner)) if name == owner => Fit::Yes,
            (Owner::Function(name), Some(owner)) if name == owner => Fit::AtOnePlace,
            (Owner::Function(_) | Owner::Unnamed, None) | (Owner::Object, _) => Fit::AtOnePlace,
            _ => Fit::No,
        }
    }

    /// Whether it is `name` with the number that tells apart what the objects
    /// of a file have: `sha2560` for a `sha256`.
    fn is_numbered(&self, name: &str) -> bool {
        let parts = parts(&self.canonical_id).unwrap_or_default();
        let number = parts.last().and_then(|(_, own)| own.strip_prefix(name));
        self.owner == Owner::Object
            && number.is_some_and(|n| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit()))
    }
}

/// Which symbol of the code graph a symbol of the index is.
#[derive(Debug)]
pub(super) enum Match<'a> {
    None,
    /// Several could be it, and nothing tells them apart.
    Ambiguous,
    One(&'a Definition),
}

/// The definitions of every file, by the file and the bare name.
#[derive(Debug, Default)]
pub(super) struct Definitions {
    by_name: HashMap<String, HashMap<String, Vec<Definition>>>,
}

impl Definitions {
    /// Those the graph gives a file. None if there is no graph.
    pub fn read(db: &Axil) -> crate::Result<Self> {
        let mut all = Self::default();
        for row in db.list("_entities")? {
            let name = text(&row, "name").or_else(|| text(&row, "symbol"));
            let path = text(&row, "def_path")
                .or_else(|| text(&row, "path"))
                .or_else(|| text(&row, "file"));
            let (Some(name), Some(path), Some(id)) = (name, path, text(&row, "canonical_id"))
            else {
                continue;
            };
            let line = |field| Some(row.data.get(field)?.as_u64()? as usize);
            let first = line("def_line_start");
            let lines = first.map(|first| (first, line("def_line_end").unwrap_or(first)));
            all.add(path, name, id, lines);
        }
        Ok(all)
    }

    /// Every file with the ids of what it defines.
    pub fn ids(&self) -> HashSet<(&str, &str)> {
        let files = self.by_name.iter();
        let ids = files.flat_map(|(path, names)| {
            let all = names.values().flatten();
            all.map(|definition| (path.as_str(), definition.canonical_id.as_str()))
        });
        ids.collect()
    }

    /// Add those the graph only gives a file, by the names it knows them by.
    pub fn add_aliases(&mut self, aliases: &[Record]) {
        for row in aliases {
            // The other scopes, a language or everything, say no file.
            let path = text(row, "scope").and_then(|scope| scope.strip_prefix("file:"));
            let (Some(path), Some(name), Some(id)) =
                (path, text(row, "alias"), text(row, "canonical_id"))
            else {
                continue;
            };
            self.add(path, name, id, None);
        }
    }

    /// `name` counts only if the id has none.
    fn add(&mut self, path: &str, name: &str, id: &str, lines: Option<(usize, usize)>) {
        // A parameter `f().(x)` and a type parameter `F#[T]` are no symbols of
        // the index, but can have the name of one.
        if id.starts_with("provisional:") || id.starts_with("local ") || id.ends_with([')', ']']) {
            return;
        }
        let parts = parts(id).unwrap_or_default();
        let (owner, name, is_value) = match parts.split_last() {
            None => (Owner::Unknown, name, false),
            // A module.
            Some((('/', _), _)) => return,
            Some(((sign @ ':', own), _)) => (Owner::Object, bare(*sign, own), true),
            Some(((sign, own), around)) => (owner(around), bare(*sign, own), *sign == '.'),
        };
        // Only a script keeps functions in variables and fields.
        let extension = path.rsplit('.').next().unwrap_or("");
        let is_script = matches!(
            Language::from_extension(extension),
            Language::TypeScript | Language::JavaScript
        );
        if is_value && !is_script {
            return;
        }
        let names = self.by_name.entry(path.to_string()).or_default();
        let named = names.entry(name.to_string()).or_default();
        // It can have several aliases, and more than one row.
        if let Some(known) = named.iter_mut().find(|known| known.canonical_id == id) {
            known.lines = known.lines.or(lines);
            return;
        }
        named.push(Definition {
            canonical_id: id.to_string(),
            owner,
            is_value,
            lines,
        });
    }

    /// What each of the `symbols` of a file, which the index found at these
    /// lines, stands for. No two stand for the same one, nor for one that is
    /// `taken`: from then on they would count as one symbol.
    pub fn find_all(
        &self,
        path: &str,
        symbols: &[(&str, Option<usize>)],
        taken: &HashSet<String>,
    ) -> Vec<Match<'_>> {
        let mut taken: HashSet<&str> = taken.iter().map(String::as_str).collect();
        let names = self.by_name.get(path);
        let candidates = symbols.iter().map(|(symbol, _)| {
            let (owner, name) = split_owner(symbol);
            let of_name = |name: &str| names.and_then(|names| names.get(name)).into_iter();
            // One of an object is there without the digits it ends with.
            let bare = Some(bare(':', name)).filter(|bare| *bare != name);
            let numbered = bare.into_iter().flat_map(of_name).flatten();
            let all = of_name(name).flatten();
            let all = all.chain(numbered.filter(|d| d.is_numbered(name)));
            let all = all.map(|d| (d.fit(owner), d));
            all.filter(|(fit, _)| *fit != Fit::No).collect()
        });
        let candidates: Vec<Vec<(Fit, &Definition)>> = candidates.collect();

        // By the place first, which tells several with one name apart. If two
        // are where the graph has one, it is the one nearer to its first line.
        let at_place = symbols.iter().zip(&candidates).map(|((_, line), all)| {
            let line = (*line)?;
            let kind = |is_value| all.iter().filter(move |(_, d)| d.is_value == is_value);
            let of_kind = |is_value| tightest_around(kind(is_value).map(|(_, d)| *d), line);
            let one = of_kind(false).or_else(|| of_kind(true))?;
            let (first, _) = one.lines?;
            Some((line.abs_diff(first), one))
        });
        let at_place: Vec<Option<(usize, &Definition)>> = at_place.collect();
        let mut order: Vec<usize> = (0..symbols.len()).collect();
        order.sort_by_key(|at| at_place[*at].map(|(distance, _)| distance));
        let mut found: Vec<Match> = symbols.iter().map(|_| Match::None).collect();
        for at in order {
            let one = at_place[at].filter(|(_, one)| taken.insert(&one.canonical_id));
            if let Some((_, one)) = one {
                found[at] = Match::One(one);
            }
        }

        // The others by the name alone: the file has changed since the graph
        // was built, or that says no lines.
        let mut by_name: Vec<(usize, &Definition)> = Vec::new();
        let mut wanted: HashMap<&str, usize> = HashMap::new();
        for (at, all) in candidates.iter().enumerate() {
            if matches!(found[at], Match::One(_)) {
                continue;
            }
            let named = || all.iter().filter(|(fit, _)| *fit == Fit::Yes);
            let has_function = named().any(|(_, d)| !d.is_value);
            let mut named = named().filter(|(_, d)| !(has_function && d.is_value));
            match (named.next(), named.next()) {
                (None, _) => {}
                (Some(_), Some(_)) => found[at] = Match::Ambiguous,
                (Some((_, only)), None) => {
                    if !taken.contains(only.canonical_id.as_str()) {
                        *wanted.entry(&only.canonical_id).or_default() += 1;
                        by_name.push((at, only));
                    }
                }
            }
        }
        for (at, only) in by_name {
            found[at] = match wanted[only.canonical_id.as_str()] {
                1 => Match::One(only),
                _ => Match::Ambiguous,
            };
        }
        found
    }
}

/// The shortest one around the line. `None` if several are.
fn tightest_around<'a>(
    all: impl Iterator<Item = &'a Definition>,
    line: usize,
) -> Option<&'a Definition> {
    let around: Vec<_> = all.filter(|d| d.has(line)).collect();
    let tightest = around.iter().min_by_key(|d| d.length())?;
    let is_only = around.iter().filter(|d| d.length() == tightest.length());
    (is_only.count() == 1).then_some(*tightest)
}

fn text<'r>(row: &'r Record, field: &str) -> Option<&'r str> {
    row.data.get(field)?.as_str()
}

/// The names in the id of a symbol from the outside in, each with the sign that
/// says what it is: `/` a module, `#` a type, `(` a function, `.` a value, `:`
/// something else, `!` a macro, `]` a type parameter and `)` a parameter.
/// `None` if the id isn't one of [SCIP]'s.
///
/// [SCIP]: https://github.com/sourcegraph/scip/blob/main/scip.proto
fn parts(id: &str) -> Option<Vec<(char, &str)>> {
    let mut rest = id;
    // The tool, the package manager, the package and its version.
    for _ in 0..4 {
        rest = split_at_sign(rest, ' ')?.1;
    }
    let mut parts = Vec::new();
    while !rest.is_empty() {
        let bracket = rest.chars().next().filter(|c| matches!(c, '(' | '['));
        rest = &rest[usize::from(bracket.is_some())..];
        let (name, after) = match rest.strip_prefix('`') {
            Some(quoted) => split_at_sign(quoted, '`')?,
            None => rest.split_at(rest.find(|c| "/#.:!()[]".contains(c))?),
        };
        let sign = after.chars().next()?;
        rest = match (bracket, sign) {
            (Some('('), ')') | (Some('['), ']') | (None, '/' | '#' | '.' | ':' | '!') => {
                &after[1..]
            }
            // Between the brackets stands what tells overloads apart.
            (None, '(') => after.split_once(").")?.1,
            _ => return None,
        };
        parts.push((sign, name));
    }
    (!parts.is_empty()).then_some(parts)
}

/// `text` before and after the first `sign`, which written twice is a part of
/// the text.
fn split_at_sign(text: &str, sign: char) -> Option<(&str, &str)> {
    let mut from = 0;
    loop {
        let at = from + text[from..].find(sign)?;
        let after = &text[at + sign.len_utf8()..];
        if !after.starts_with(sign) {
            return Some((&text[..at], after));
        }
        from = at + 2 * sign.len_utf8();
    }
}

/// What a symbol with these [`parts`] before its own belongs to.
fn owner(around: &[(char, &str)]) -> Owner {
    let in_brackets = around.iter().rev().take_while(|(sign, _)| *sign == ']');
    let (around, in_brackets) = around.split_at(around.len() - in_brackets.count());
    match (around.last(), in_brackets.first()) {
        // `impl#[Type]`, `impl#[Type][Trait]`
        (Some(('#', "impl")), Some((_, of_type))) => match impl_type(of_type) {
            Some(name) => Owner::Named(name.to_string()),
            None => Owner::Unnamed,
        },
        (None | Some(('/', _)), _) => Owner::Nothing,
        (Some(('(', name)), _) => Owner::Function(name.to_string()),
        (Some((sign @ ('#' | '.' | ':'), name)), None) => {
            Owner::Named(bare(*sign, name).to_string())
        }
        _ => Owner::Unnamed,
    }
}

/// A name of an id without what the tools for TypeScript add: `<get>` to a
/// property that a function computes, a number to one of an object.
fn bare(sign: char, name: &str) -> &str {
    if sign == ':' {
        return name.trim_end_matches(|c: char| c.is_ascii_digit());
    }
    let accessor = name.strip_prefix("<get>").or(name.strip_prefix("<set>"));
    match name {
        "<constructor>" => "constructor",
        name => accessor.unwrap_or(name),
    }
}

/// The type or object a symbol of the index belongs to, and its bare name:
/// `Store` and `open` for `Store::open`.
pub(super) fn split_owner(symbol: &str) -> (Option<&str>, &str) {
    let (owner, name) = match symbol.rsplit_once("::") {
        Some(parts) => parts,
        None => match symbol.rsplit_once('.') {
            Some(parts) => parts,
            None => return (None, symbol),
        },
    };
    if owner.is_empty() || name.is_empty() {
        return (None, symbol);
    }
    // Of `Outer.Inner`, the nearest.
    let nearest = owner.rsplit(['.', ':']).next().unwrap_or(owner);
    (Some(nearest), name)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The definitions of `a.rs` and `a.ts`: the id after the package, and the
    /// lines if known. The name is what the graph has for an id without one.
    fn definitions(of: &[(&str, Option<(usize, usize)>)]) -> Definitions {
        let mut all = Definitions::default();
        for (id, lines) in of {
            let id = format!("tool manager package 1.0 {id}");
            for path in ["a.rs", "a.ts"] {
                all.add(path, "impl#[Piece]of_an_id", &id, *lines);
            }
        }
        all
    }

    /// What `symbols` of `a.rs` are found to be, by the id after the package.
    fn found(all: &Definitions, symbols: &[(&str, usize)]) -> Vec<String> {
        found_in("a.rs", all, symbols)
    }

    fn found_in(path: &str, all: &Definitions, symbols: &[(&str, usize)]) -> Vec<String> {
        let symbols: Vec<_> = symbols.iter().map(|(s, line)| (*s, Some(*line))).collect();
        let found = all.find_all(path, &symbols, &HashSet::new());
        let ids = found.iter().map(|found| match found {
            Match::None => "none".to_string(),
            Match::Ambiguous => "ambiguous".to_string(),
            Match::One(one) => one.canonical_id.rsplit_once("1.0 ").unwrap().1.to_string(),
        });
        ids.collect()
    }

    #[test]
    fn a_method_is_found_by_its_type() {
        let reader = "a/impl#[Reader]new().";
        let writer = "a/impl#[`Writer<'a, T>`][Default]new().";
        let slice = "a/impl#[`&'a [T]`][Reader]new().";
        let job = "`a.rs`/Outer#Job#run().";
        let all = definitions(&[
            (reader, Some((10, 14))),
            (writer, Some((30, 34))),
            (slice, Some((50, 54))),
            (job, None),
            ("a/new().", Some((70, 74))),
        ]);
        // Wherever it has moved to since the graph was built.
        for line in [12, 32, 99] {
            assert_eq!(found(&all, &[("Reader::new", line)]), [reader]);
            assert_eq!(found(&all, &[("Writer::new", line)]), [writer]);
            assert_eq!(found(&all, &[("Outer.Job.run", line)]), [job]);
            assert_eq!(found(&all, &[("new", line)]), ["a/new()."]);
        }
        // Not by the trait, the file, the type around it or a part of a name,
        // even at the place of another one.
        for other in ["Default::new", "a::new", "Outer.run", "Read::new", "T::new"] {
            assert_eq!(found(&all, &[(other, 32)]), ["none"], "{other}");
        }
        assert_eq!(found(&all, &[("Reader::old", 12)]), ["none"]);
        assert_eq!(found(&all, &[("run", 12)]), ["none"]);
        // The slice has no name in the index either.
        assert_eq!(found(&all, &[("new", 50)]), [slice]);
    }

    #[test]
    fn of_two_with_one_name_the_line_tells() {
        let (a, b) = (
            "a/impl#[`Walk<A>`][Iterator]next().",
            "a/impl#[`Walk<B>`][Iterator]next().",
        );
        let (outer, inner) = ("a/parse().", "a/parse().parse().");
        let all = definitions(&[
            (a, Some((10, 20))),
            (b, Some((30, 40))),
            (outer, Some((50, 90))),
            (inner, Some((60, 70))),
            ("a/impl#[One]made().", Some((5, 5))),
            ("a/impl#[`One<u8>`]made().", Some((5, 5))),
        ]);
        assert_eq!(
            found(&all, &[("Walk::next", 11), ("Walk::next", 31)]),
            [a, b]
        );
        assert_eq!(found(&all, &[("Walk::next", 25)]), ["ambiguous"]);
        // What a macro makes is all at one place.
        assert_eq!(found(&all, &[("One::made", 5)]), ["ambiguous"]);
        for (first, second) in [((50, outer), (61, inner)), ((61, inner), (50, outer))] {
            let ids = found(&all, &[("parse", first.0), ("parse", second.0)]);
            assert_eq!(ids, [first.1, second.1]);
        }
        assert_eq!(found(&all, &[("parse.parse", 61)]), [inner]);
        assert_eq!(found(&all, &[("Json::parse", 61)]), ["none"]);
    }

    #[test]
    fn no_two_get_the_same() {
        let open = "a/impl#[Store]open().";
        let all = definitions(&[(open, Some((10, 20)))]);
        // One for each system, of which the graph has that of its own.
        let both = |first, second| found(&all, &[("Store::open", first), ("Store::open", second)]);
        assert_eq!(both(4, 12), ["none", open]);
        assert_eq!(both(12, 24), [open, "none"]);
        assert_eq!(both(30, 40), ["ambiguous", "ambiguous"]);
        assert_eq!(both(18, 11), ["none", open]);
        let job = definitions(&[("`a.ts`/B#Job#run().", None)]);
        let ids = found_in("a.ts", &job, &[("A.Job.run", 10), ("B.Job.run", 30)]);
        assert_eq!(ids, ["ambiguous", "ambiguous"]);
        let taken = HashSet::from([format!("tool manager package 1.0 {open}")]);
        let found = all.find_all("a.rs", &[("Store::open", Some(12))], &taken);
        assert!(matches!(found[0], Match::None));
    }

    #[test]
    fn a_function_comes_before_a_field() {
        let all = definitions(&[
            ("a/Store#size.", Some((3, 3))),
            ("a/impl#[Store]size().", Some((10, 20))),
            ("a/Store#onClose.", None),
        ]);
        for line in [12, 99] {
            let ids = found_in("a.ts", &all, &[("Store.size", line)]);
            assert_eq!(ids, ["a/impl#[Store]size()."]);
        }
        let on_close = [("Store.onClose", 9)];
        assert_eq!(found_in("a.ts", &all, &on_close), ["a/Store#onClose."]);
        // In Rust it can only be a method that the graph doesn't know yet.
        assert_eq!(found(&all, &on_close), ["none"]);
    }

    #[test]
    fn a_type_and_a_function_of_one_name_are_told_apart() {
        let all = definitions(&[
            ("`a.ts`/Config#", Some((1, 3))),
            ("`a.ts`/Config.", Some((5, 8))),
            ("`a.ts`/remove().", Some((10, 12))),
            ("`a.ts`/remove0:", Some((14, 16))),
        ]);
        let symbols = [("Config", 5), ("Config", 1), ("remove", 14), ("remove", 10)];
        let expected = [
            "`a.ts`/Config.",
            "`a.ts`/Config#",
            "`a.ts`/remove0:",
            "`a.ts`/remove().",
        ];
        assert_eq!(found_in("a.ts", &all, &symbols), expected);
    }

    #[test]
    fn what_typescript_names_differently_is_found() {
        let all = definitions(&[
            ("src/`a.rs`/Store#`<get>size`().", Some((3, 5))),
            ("src/`a.rs`/Store#`<constructor>`().", None),
            ("src/`a.rs`/routes.get().", None),
            ("src/`a.rs`/remove12:", Some((20, 20))),
            ("src/`a.rs`/sha2563:", Some((22, 22))),
        ]);
        let symbols = [
            ("Store.size", 3),
            ("Store.constructor", 1),
            ("routes.get", 1),
            ("routes.remove", 20),
            ("hash.sha256", 22),
        ];
        let ids = found_in("a.ts", &all, &symbols);
        assert!(ids.iter().all(|id| id.contains("a.rs")), "{ids:?}");
        // Of which object it is only the place says.
        for other in [
            ("routes.remove", 21),
            ("hash.sha25", 1),
            ("hash.sha512", 22),
        ] {
            assert_eq!(found_in("a.ts", &all, &[other]), ["none"]);
        }
    }

    #[test]
    fn parameters_modules_and_guesses_are_not_symbols() {
        let mut all = definitions(&[
            ("a/open().", Some((10, 20))),
            ("a/open().(open)", Some((10, 10))),
            ("a/open().[open]", Some((10, 10))),
            ("a/open/", Some((1, 99))),
        ]);
        all.add("a.rs", "open", "provisional:open", None);
        all.add("a.rs", "open", "local 3", Some((10, 10)));
        for line in [10, 99] {
            assert_eq!(found(&all, &[("open", line)]), ["a/open()."]);
        }
    }

    #[test]
    fn an_id_of_another_kind_goes_by_its_name() {
        let mut all = Definitions::default();
        all.add("a.rs", "open", "by-place", None);
        let found = all.find_all("a.rs", &[("open", Some(3))], &HashSet::new());
        assert!(matches!(found[0], Match::One(_)));
        for odd in ["", "a b c d", "a b c d ", "a b c d `x", "a b c d x(", "é"] {
            assert_eq!(parts(odd), None, "{odd}");
        }
        let id = "a  b c d e é/`x``y z`#m(+1).(p)";
        let expected = vec![('/', "é"), ('#', "x``y z"), ('(', "m"), (')', "p")];
        assert_eq!(parts(id), Some(expected));
    }

    #[test]
    fn owners_are_split_off() {
        assert_eq!(split_owner("Store::open"), (Some("Store"), "open"));
        assert_eq!(split_owner("Outer.Inner.open"), (Some("Inner"), "open"));
        assert_eq!(split_owner("a::B::open"), (Some("B"), "open"));
        for bare in ["open", "", ".env", "::x", "x."] {
            assert_eq!(split_owner(bare), (None, bare));
        }
    }
}
