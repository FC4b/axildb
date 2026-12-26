//! Which symbol of the code graph a name in a memory stands for.
//!
//! A memory that says `restore_snapshot` is linked to an `_entities` row for
//! that name, made from its text when it was stored. The function itself has
//! another row, made by an ingest. [`link_names`] joins the two with a
//! [`names`](EDGE_NAMES) edge, so that what goes by the code finds the memory.
//!
//! The memory's own link stays as it is. The edges made here say nothing that
//! isn't in the rows already, and are worked out anew each time: one that is
//! wrong goes when the rule gets better, and a function that moves is found
//! again where it is then. What cleans up the graph pays them no attention,
//! so they keep no symbol alive.
//!
//! A wrong link shows a memory where it has no business, a missing one only
//! leaves things as they were. So [`SymbolNames::meant_by`] links a name only if
//! nothing else in the project goes by it. [`SymbolNames::matching`] is for a name
//! somebody asks about: it returns all there is, the likeliest first.

use std::cmp::Reverse;
use std::collections::{HashMap, HashSet};

use axil_core::code_symbols::{defined_in, DefinedIn};
use axil_core::{Axil, Direction, EdgeInfo, Record, RecordId, Result};
use serde::Serialize;
use serde_json::{json, Value};

use crate::nodes::{scip_symbol, symbol_parts};
use crate::{EDGE_CALLS, EDGE_REFERENCES, TABLE_ENTITIES};

/// From the row of a name to that of the symbol it stands for.
pub const EDGE_NAMES: &str = "names";

/// Marks an edge as made here. Anybody may use the type for links of their own.
const BY_NAME: &str = "matched_by_name";

/// A test helper is easily called what something else is called too, unless
/// its name has this many words.
const WORDS_OF_A_DISTINCT_NAME: usize = 3;

/// Whether [`link_names`] made this edge.
pub(crate) fn is_name_link(edge: &EdgeInfo) -> bool {
    edge.edge_type == EDGE_NAMES && edge.properties.get(BY_NAME) == Some(&Value::Bool(true))
}

/// What a symbol is, by the last descriptor of its SCIP string.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Kind {
    Module,
    Type,
    /// A field, constant or static.
    Value,
    Function,
    Macro,
    /// `[T]`. rust-analyzer writes `impl#[Type][Trait]method().`
    TypeParameter,
    Other,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct Descriptor<'s> {
    name: &'s str,
    kind: Kind,
}

/// `config/impl#[Config]load().` as its parts, outermost first. Empty if it
/// isn't written as SCIP has it.
fn descriptors(mut text: &str) -> Vec<Descriptor<'_>> {
    let mut parts = Vec::new();
    while !text.is_empty() {
        let bracket = text.chars().next().filter(|c| matches!(c, '[' | '('));
        if bracket.is_some() {
            text = &text[1..];
        }
        let (name, rest) = match text.strip_prefix('`') {
            // A backtick inside is doubled. No name we look for has one.
            Some(quoted) => match quoted.find('`') {
                Some(end) => (&quoted[..end], &quoted[end + 1..]),
                None => return Vec::new(),
            },
            None => {
                let is_plain = |c: char| c.is_alphanumeric() || matches!(c, '_' | '+' | '-' | '$');
                text.split_at(text.find(|c| !is_plain(c)).unwrap_or(text.len()))
            }
        };
        let (kind, taken) = match (bracket, rest.chars().next()) {
            (Some('['), Some(']')) => (Kind::TypeParameter, 1),
            (Some(_), Some(')')) => (Kind::Other, 1),
            (None, Some('/')) => (Kind::Module, 1),
            (None, Some('#')) => (Kind::Type, 1),
            (None, Some('.')) => (Kind::Value, 1),
            (None, Some('!')) => (Kind::Macro, 1),
            (None, Some(':')) => (Kind::Other, 1),
            // `(+1).` tells overloads apart.
            (None, Some('(')) => match rest.find(").") {
                Some(end) => (Kind::Function, end + 2),
                None => return Vec::new(),
            },
            _ => return Vec::new(),
        };
        parts.push(Descriptor { name, kind });
        text = &rest[taken..];
    }
    parts
}

/// `QueryBuilder` of `QueryBuilder<'a>`, `&mut foo::Bar` as `Bar`.
pub(crate) fn base_name(name: &str) -> &str {
    let name = name.split('<').next().unwrap_or(name);
    let name = name.rsplit("::").next().unwrap_or(name);
    name.rsplit([' ', '&']).next().unwrap_or(name)
}

/// How many words a name is made of: `run_insert_hooks` and `RunInsertHooks`
/// have three, `HNSW` one.
fn word_count(name: &str) -> usize {
    let mut words = 0;
    let mut before = '_';
    for c in name.chars() {
        let starts = c != '_' && (before == '_' || (c.is_uppercase() && before.is_lowercase()));
        words += usize::from(starts);
        before = c;
    }
    words
}

/// A symbol the project defines.
struct Symbol<'r> {
    row: &'r Record,
    package: String,
    path: Vec<Descriptor<'r>>,
    file: &'r str,
    is_test: bool,
}

impl<'r> Symbol<'r> {
    fn of(row: &'r Record) -> Option<Self> {
        let symbol = scip_symbol(row)?;
        // Without it the project defines it no more, or never did.
        let file = row.data.get("def_path")?.as_str()?;
        let parts = symbol_parts(symbol)?;
        let path = descriptors(parts.descriptors);
        path.last()?;
        let package = parts.package.rsplit(' ').next().unwrap_or_default();
        let is_test = is_test_file(file)
            || path[..path.len() - 1].iter().any(|part| {
                part.kind == Kind::Module
                    && part.name.split('_').any(|w| matches!(w, "test" | "tests"))
            });
        Some(Self {
            row,
            package: package.replace('-', "_"),
            path,
            file,
            is_test,
        })
    }

    fn last(&self) -> &Descriptor<'r> {
        self.path.last().expect("checked when made")
    }

    fn kind(&self) -> Kind {
        self.last().kind
    }

    fn around(&self) -> &[Descriptor<'r>] {
        &self.path[..self.path.len() - 1]
    }

    /// The type and the trait of the `impl` block it is in.
    fn implements(&self) -> impl Iterator<Item = &'r str> + '_ {
        let around = self.around().iter().rev();
        let block = around.take_while(|part| part.kind == Kind::TypeParameter);
        block.map(|part| base_name(part.name))
    }

    /// Whether `name` is what it is directly in: a type, or a module.
    fn is_directly_in(&self, name: &str) -> bool {
        let mut block = self.implements().peekable();
        if block.peek().is_some() {
            return block.any(|of| of == name);
        }
        match self.around().last() {
            Some(part) => part.name == name,
            None => self.package == name,
        }
    }

    fn is_somewhere_in(&self, name: &str) -> bool {
        self.package == name || self.around().iter().any(|p| base_name(p.name) == name)
    }

    /// `Busy` of `AxilError::Busy`.
    fn is_variant(&self) -> bool {
        self.kind() == Kind::Type && self.around().last().is_some_and(|p| p.kind == Kind::Type)
    }

    /// The trait, interface or class that declares this method.
    fn declared_by(&self) -> Option<&'r str> {
        let part = self.around().last()?;
        (self.kind() == Kind::Function && part.kind == Kind::Type).then_some(part.name)
    }

    /// What one writes about: "call this", "use that type".
    fn can_be_meant(&self) -> bool {
        matches!(self.kind(), Kind::Function | Kind::Type | Kind::Macro)
    }

    fn language(&self) -> Option<&'r str> {
        language_of(self.row)
    }
}

fn is_test_file(path: &str) -> bool {
    // Older versions stored paths as Windows has them.
    let mut parts = path.rsplit(['/', '\\']);
    let file = parts.next().unwrap_or(path);
    let stem = file.split('.').next().unwrap_or(file);
    let is_test_dir = |dir| matches!(dir, "tests" | "test" | "__tests__" | "benches" | "examples");
    parts.any(is_test_dir)
        || stem.starts_with("test_")
        || stem.ends_with("_test")
        || file.contains(".test.")
        || file.contains(".spec.")
}

fn language_of(row: &Record) -> Option<&str> {
    row.data
        .pointer("/entity_type/code_symbol/lang_hint")?
        .as_str()
}

/// A name as a memory, or a person, writes it: `Type::name`, `name()`,
/// `module.name`.
#[derive(Debug, PartialEq, Eq)]
struct Name<'n> {
    last: &'n str,
    /// What stands right before it, if that tells more than `self`.
    of: Option<&'n str>,
    /// It is in a declaration, `fn name(`, so a common word can be one too.
    is_declared: bool,
    language: Option<&'n str>,
}

impl<'n> Name<'n> {
    fn parse(text: &'n str) -> Option<Self> {
        let text = text.trim();
        let text = text.strip_suffix("()").unwrap_or(text);
        let text = text.strip_suffix('!').unwrap_or(text);
        let mut parts = text.rsplit("::").flat_map(|part| part.rsplit('.'));
        let last = parts.next().filter(|name| !name.is_empty())?;
        let is_path_only = |part: &&str| matches!(*part, "" | "crate" | "self" | "super" | "Self");
        Some(Self {
            last,
            of: parts.find(|part| !is_path_only(part)),
            is_declared: false,
            language: None,
        })
    }

    /// The name of an `_entities` row that extraction made from the text of a
    /// memory. `None` for a file, a command, a product, and for a symbol.
    fn of_row(row: &'n Record) -> Option<Self> {
        let field = |name| row.data.get(name).and_then(Value::as_str);
        if scip_symbol(row).is_some() || row.data.get("_merged_into").is_some() {
            return None;
        }
        let kind = row.data.get("entity_type")?;
        let is_symbol = kind.get("code_symbol").is_some();
        if !is_symbol && kind.as_str() != Some("code") {
            return None;
        }
        let stored = field("name")?;
        // `GraphIndex` is stored as `graph_index`, which may be the name of
        // something else.
        let written = field("source_text").filter(|written| {
            let letters = |s: &str| s.replace('_', "").to_lowercase();
            letters(written) == letters(stored)
        });
        let mut name = Self::parse(written.unwrap_or(stored))?;
        let is_path = |s: &str| s.contains("::") || s.contains('.');
        name.is_declared = is_symbol && !is_path(stored);
        name.language = language_of(row);
        Some(name)
    }
}

/// The symbols a project defines, by name.
pub struct SymbolNames<'r> {
    by_name: HashMap<&'r str, Vec<Symbol<'r>>>,
    /// The files with that name, without what follows the first dot.
    files: HashMap<&'r str, HashSet<&'r str>>,
}

/// A symbol that goes by the name somebody asks about.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[non_exhaustive]
pub struct Match {
    /// Its `_entities` row.
    #[serde(skip)]
    pub id: RecordId,
    pub canonical_id: String,
    pub file: String,
    /// Nothing but how much it is used tells it from the best match.
    #[serde(skip)]
    pub is_as_likely: bool,
}

impl<'r> SymbolNames<'r> {
    /// From the rows of `_entities`.
    pub fn new(entities: &'r [Record]) -> Self {
        let mut symbols = Self {
            by_name: HashMap::new(),
            files: HashMap::new(),
        };
        for symbol in entities.iter().filter_map(Symbol::of) {
            let file = symbol
                .file
                .rsplit(['/', '\\'])
                .next()
                .unwrap_or(symbol.file);
            let stem = file.split('.').next().unwrap_or(file);
            symbols.files.entry(stem).or_default().insert(symbol.file);
            let named = symbols.by_name.entry(symbol.last().name).or_default();
            named.push(symbol);
        }
        symbols
    }

    /// The one symbol that a name in a memory stands for, or `None` if that
    /// is not certain enough: see the module's documentation.
    fn meant_by(&self, name: &Name) -> Option<&'r Record> {
        let all = self.by_name.get(name.last)?;
        let speaks = |symbol: &&Symbol| {
            let theirs = symbol.language();
            name.language.is_none() || theirs.is_none() || name.language == theirs
        };
        let mut fits: Vec<&Symbol> = all
            .iter()
            .filter(|symbol| symbol.can_be_meant())
            .filter(speaks)
            .collect();
        match name.of {
            Some(of) => fits = in_what_it_says(fits, of),
            None => {
                // A variant goes by its enum's name, but alone it can be
                // meant where a type is called the same.
                fits.retain(|symbol| !symbol.is_variant());
                // `release`, `link` and `String` are words first.
                if !name.is_declared && word_count(name.last) < 2 {
                    return None;
                }
                if fits.is_empty() || self.is_also_something_else(name.last, all, &fits) {
                    return None;
                }
            }
        }
        if fits.iter().any(|symbol| !symbol.is_test) {
            fits.retain(|symbol| !symbol.is_test);
        } else if name.of.is_none() && word_count(name.last) < WORDS_OF_A_DISTINCT_NAME {
            return None;
        }
        leave_out_implementations(&mut fits);
        match fits[..] {
            [only] => Some(only.row),
            _ => None,
        }
    }

    /// Whether a field, constant or variant of something other than `fits`
    /// has this name, or a file they are not in.
    fn is_also_something_else(&self, name: &str, all: &[Symbol], fits: &[&Symbol]) -> bool {
        let is_theirs = |of: &Symbol| {
            let around = of.around().last();
            around.is_none_or(|part| fits.iter().any(|fit| fit.is_somewhere_in(part.name)))
        };
        let a_part = all.iter().any(|symbol| {
            let is_part = symbol.kind() == Kind::Value || symbol.is_variant();
            is_part && !symbol.is_test && !is_theirs(symbol)
        });
        let a_file = self.files.get(name).is_some_and(|files| {
            files
                .iter()
                .any(|file| fits.iter().all(|fit| fit.file != *file))
        });
        a_part || a_file
    }

    /// Every symbol that goes by `name`, the likeliest first: what one can
    /// call or use before fields and modules, the project's code before its
    /// tests, a declaration before what implements it. Of those that are equal
    /// in all this, the one used most.
    pub fn matching(&self, db: &Axil, name: &str) -> Vec<Match> {
        let Some(name) = Name::parse(name) else {
            return Vec::new();
        };
        let mut fits: Vec<&Symbol> = self.by_name.get(name.last).into_iter().flatten().collect();
        if let Some(of) = name.of {
            fits = in_what_it_says(fits, of);
        }
        let declared: HashSet<&str> = fits.iter().filter_map(|s| s.declared_by()).collect();
        let rank = |symbol: &Symbol| {
            let kind = match symbol.kind() {
                Kind::Function | Kind::Macro => 0,
                Kind::Type if !symbol.is_variant() => 0,
                Kind::Type | Kind::Value => 1,
                Kind::Module => 2,
                _ => 3,
            };
            (symbol.is_test, kind, is_implementation(symbol, &declared))
        };
        let uses = |symbol: &Symbol| {
            let count = |edge_type| {
                let graph = db.graph_index_ref();
                let ids = graph
                    .map(|g| g.neighbors(symbol.row.id.clone(), Some(edge_type), Direction::In));
                ids.and_then(Result::ok).map_or(0, |ids| ids.len())
            };
            count(EDGE_CALLS) + count(EDGE_REFERENCES)
        };
        let mut ranked: Vec<_> = fits
            .into_iter()
            .map(|symbol| (rank(symbol), Reverse(uses(symbol)), symbol))
            .collect();
        ranked.sort_by(|a, b| (a.0, a.1, &a.2.row.id).cmp(&(b.0, b.1, &b.2.row.id)));
        let best = ranked.first().map(|first| first.0);
        ranked
            .into_iter()
            .map(|(rank, _, symbol)| Match {
                id: symbol.row.id.clone(),
                canonical_id: scip_symbol(symbol.row).unwrap_or_default().to_string(),
                file: symbol.file.to_string(),
                is_as_likely: Some(rank) == best,
            })
            .collect()
    }
}

/// Those of `fits` that are in `of`: directly if there are any, else also
/// those further down. `axil_core::restore_snapshot` leaves out the module.
fn in_what_it_says<'s, 'r>(fits: Vec<&'s Symbol<'r>>, of: &str) -> Vec<&'s Symbol<'r>> {
    let directly: Vec<_> = fits
        .iter()
        .copied()
        .filter(|symbol| symbol.is_directly_in(of))
        .collect();
    if !directly.is_empty() {
        return directly;
    }
    let mut further = fits;
    further.retain(|symbol| symbol.is_somewhere_in(of));
    further
}

/// Whether it implements a method of a trait in `declared`.
fn is_implementation(symbol: &Symbol, declared: &HashSet<&str>) -> bool {
    // The trait is the last of the two, so the first from behind.
    let mut block = symbol.implements();
    let of_trait = block.next().filter(|_| block.next().is_some());
    of_trait.is_some_and(|name| declared.contains(name))
}

/// A trait's method and what implements it are one thing to write about: keep
/// the declaration.
fn leave_out_implementations(fits: &mut Vec<&Symbol>) {
    let declared: HashSet<&str> = fits.iter().filter_map(|s| s.declared_by()).collect();
    fits.retain(|symbol| !is_implementation(symbol, &declared));
}

/// What [`link_names`] did.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize)]
#[non_exhaustive]
pub struct NameLinks {
    /// Names that are linked to a symbol now.
    pub linked: usize,
    pub added: usize,
    pub removed: usize,
}

/// Link every name in a memory to the symbol it stands for, if there is one
/// that is meant beyond doubt, and take back the links that no longer hold.
///
/// Every ingest does this. A memory stored after it has new names, so it is
/// worth repeating now and then. That costs one reading of `_entities`, and a
/// lookup in the graph for each of its rows.
pub fn link_names(db: &Axil) -> Result<NameLinks> {
    let mut done = NameLinks::default();
    let Some(graph) = db.graph_index_ref() else {
        return Ok(done);
    };
    let entities = db.list(TABLE_ENTITIES)?;
    let symbols = SymbolNames::new(&entities);
    let mut missing = Vec::new();
    let mut outdated = Vec::new();
    let mut in_one_file: HashMap<RecordId, bool> = HashMap::new();
    for row in &entities {
        let mut meant = Name::of_row(row).and_then(|name| symbols.meant_by(&name));
        if let Some(symbol) = meant {
            // A symbol that several files define is another thing in each.
            let is_one = match in_one_file.get(&symbol.id) {
                Some(known) => *known,
                None => {
                    let is_one = defined_in(db, &symbol.id)? == DefinedIn::OneFile;
                    in_one_file.insert(symbol.id.clone(), is_one);
                    is_one
                }
            };
            meant = meant.filter(|_| is_one);
        }
        done.linked += usize::from(meant.is_some());
        // Asked of every row: one that is a symbol now may have been a name.
        for edge in graph.edges(row.id.clone(), Some(EDGE_NAMES), Direction::Out)? {
            if !is_name_link(&edge) {
                continue;
            }
            match meant {
                Some(symbol) if symbol.id == edge.to => meant = None,
                _ => outdated.push(edge.id),
            }
        }
        if let Some(symbol) = meant {
            let props = json!({ BY_NAME: true });
            missing.push((row.id.clone(), EDGE_NAMES.into(), symbol.id.clone(), props));
        }
    }
    done.added = missing.len();
    done.removed = outdated.len();
    graph.unrelate_batch(&outdated)?;
    graph.relate_batch(missing)?;
    Ok(done)
}

/// Whether a provisional entity, a declaration found in a memory's text, can
/// be this symbol of the index. Its name fits already.
pub(crate) fn can_be_declared_as(symbol: &str) -> bool {
    let kind = symbol_parts(symbol).map(|parts| descriptors(parts.descriptors));
    let kind = kind.and_then(|path| path.last().map(|last| last.kind));
    matches!(kind, Some(Kind::Function | Kind::Type | Kind::Macro))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn path(symbol: &str) -> Vec<(&str, Kind)> {
        descriptors(symbol)
            .iter()
            .map(|part| (part.name, part.kind))
            .collect()
    }

    #[test]
    fn descriptors_as_the_indexers_write_them() {
        use Kind::*;
        assert_eq!(path("ingest_scip()."), [("ingest_scip", Function)]);
        assert_eq!(
            path("db/impl#[Axil][Drop]drop()."),
            [
                ("db", Module),
                ("impl", Type),
                ("Axil", TypeParameter),
                ("Drop", TypeParameter),
                ("drop", Function)
            ]
        );
        assert_eq!(
            path("query/impl#[`QueryBuilder<'a>`]scope()."),
            [
                ("query", Module),
                ("impl", Type),
                ("QueryBuilder<'a>", TypeParameter),
                ("scope", Function)
            ]
        );
        assert_eq!(
            path("`src/a.ts`/Pool#`get size`(+1)."),
            [("src/a.ts", Module), ("Pool", Type), ("get size", Function)]
        );
        assert_eq!(path("LIMIT."), [("LIMIT", Value)]);
        assert_eq!(path("json!"), [("json", Macro)]);
        for broken in ["`open", "name", "f(", "[T", "a b."] {
            assert_eq!(path(broken), [], "{broken}");
        }
    }

    #[test]
    fn names_as_people_write_them() {
        let parsed = |text| Name::parse(text).map(|name| (name.of, name.last));
        assert_eq!(parsed("restore_snapshot"), Some((None, "restore_snapshot")));
        assert_eq!(parsed("Axil::recall()"), Some((Some("Axil"), "recall")));
        assert_eq!(parsed("db.edges()"), Some((Some("db"), "edges")));
        assert_eq!(parsed("a::b::c"), Some((Some("b"), "c")));
        assert_eq!(parsed("crate::plugin"), Some((None, "plugin")));
        assert_eq!(parsed("json!"), Some((None, "json")));
        for nothing in ["", "()", "a::", " "] {
            assert_eq!(parsed(nothing), None, "{nothing:?}");
        }
    }

    #[test]
    fn words_in_a_name() {
        for (name, words) in [
            ("release", 1),
            ("HNSW", 1),
            ("Engine", 1),
            ("GraphIndex", 2),
            ("graph_index", 2),
            ("_scip_aliases", 2),
            ("run_insert_hooks", 3),
        ] {
            assert_eq!(word_count(name), words, "{name}");
        }
    }

    #[test]
    fn the_type_without_what_is_around_it() {
        for (written, name) in [
            ("QueryBuilder<'a>", "QueryBuilder"),
            ("&mut fmt::Formatter<'_>", "Formatter"),
            ("&Axil", "Axil"),
            ("Axil", "Axil"),
        ] {
            assert_eq!(base_name(written), name);
        }
    }
}
