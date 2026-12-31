//! Rust source file parser.
//!
//! Extracts functions, structs, enums and traits (the private ones on request),
//! mod, use statements, doc comments (/// and //!), and detects patterns like
//! error types, trait impls, and derive macros.

use regex::Regex;
use std::sync::LazyLock;

use super::{ParsedFile, ParsedSymbol, SymbolKind};

static RE_MODULE_DOC: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?m)^//! (.+)$").unwrap());

/// A function up to its name (group 2); group 1 is its visibility, if any. What
/// follows the name nests, so [`read_params`] reads it.
static RE_FN: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r#"(?m)^[ \t]*(pub(?:\([^)]*\))?\s+)?(?:const\s+)?(?:async\s+)?(?:unsafe\s+)?(?:extern\s+(?:"[^"]*"\s+)?)?fn\s+(\w+)"#,
    )
    .unwrap()
});

static RE_STRUCT: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?m)^[ \t]*(pub(?:\([^)]*\))?\s+)?struct\s+(\w+)").unwrap());

static RE_ENUM: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?m)^[ \t]*(pub(?:\([^)]*\))?\s+)?enum\s+(\w+)").unwrap());

static RE_TRAIT: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?m)^[ \t]*(pub(?:\([^)]*\))?\s+)?(?:unsafe\s+)?trait\s+(\w+)").unwrap()
});

/// Where a block of methods begins: `impl`, or a trait with its name (group 1).
static RE_METHODS: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"(?m)^[ \t]*(?:unsafe\s+)?(?:impl\b|(?:pub(?:\([^)]*\))?\s+)?(?:unsafe\s+)?trait\s+(\w+))",
    )
    .unwrap()
});

/// The head of a module of unit tests; group 1 is its condition.
static RE_TEST_MOD: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"(?m)^[ \t]*#\[cfg\((test|all\([^\]]*\btest\b[^\]]*\))\)\]\s*(?:#\[[^\]]*\]\s*)*(?:pub(?:\([^)]*\))?\s+)?mod\s+\w+\s*\{",
    )
    .unwrap()
});

/// Methods that nearly every type gets from a standard trait. Nobody looks one
/// up by its name, and each would be an entry per type.
const STANDARD_METHODS: &[&str] = &[
    "fmt",
    "from",
    "try_from",
    "from_str",
    "into",
    "default",
    "drop",
    "next",
    "eq",
    "ne",
    "hash",
    "clone",
    "deref",
    "deref_mut",
    "cmp",
    "partial_cmp",
    "into_iter",
    "source",
    "as_ref",
    "as_mut",
    "borrow",
    "index",
    "index_mut",
    "serialize",
    "deserialize",
];

static RE_PUB_TYPE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?m)^[ \t]*pub\s+type\s+(\w+)").unwrap());

static RE_PUB_CONST: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?m)^[ \t]*pub\s+(?:const|static)\s+(\w+)").unwrap());

static RE_USE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?m)^use\s+([\w:]+)").unwrap());

static RE_IMPL_TRAIT: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?m)^impl(?:<[^>]*>)?\s+(\w+)\s+for\s+(\w+)").unwrap());

static RE_DERIVE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"#\[derive\(([^)]+)\)\]").unwrap());

/// Matches an `impl` header, capturing the Self type (group 1) — the type
/// after `for` for a trait impl, otherwise the inherent-impl type. Generics
/// and lifetimes on either side are skipped.
static RE_IMPL_HEADER: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?m)^impl(?:<[^>]*>)?\s+(?:[\w:]+(?:<[^>]*>)?\s+for\s+)?(\w+)").unwrap()
});

/// Matches a method/function name anywhere (used to harvest a digest from a
/// trait or impl body).
static RE_FN_NAME: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"\bfn\s+(\w+)").unwrap());

pub fn parse(source: &str, include_private: bool) -> ParsedFile {
    let mut file = ParsedFile::default();
    let lines: Vec<&str> = source.lines().collect();

    // Module-level doc comments (//!)
    let mut module_docs = Vec::new();
    for cap in RE_MODULE_DOC.captures_iter(source) {
        module_docs.push(cap[1].to_string());
    }
    if !module_docs.is_empty() {
        file.module_doc = Some(module_docs.join(" "));
    }

    // Collect doc comments above each line for lookup
    let doc_map = build_doc_map(&lines);

    // Map each type → method names from its impl blocks, so a no-doc-comment
    // struct/enum embeds more than its breadcrumb. Method names (validate,
    // resolve, as_sql) are the concept terms conceptual queries actually use.
    let impl_methods = build_impl_method_map(source);

    // Items are looked for in the code alone; what they say is read from the
    // source at the same offsets.
    let code = &blank_text(source, Language::Rust);
    let tests = test_modules(code);
    let line_starts: Vec<usize> = std::iter::once(0)
        .chain(source.match_indices('\n').map(|(at, _)| at + 1))
        .collect();
    // Nothing of the unit tests counts, and a private item only when asked for.
    let wanted = |public: bool, at: usize| {
        (public || include_private) && !tests.iter().any(|range| range.contains(&at))
    };

    let owners = owners(code);
    // Of the functions around this place, where each body begins and ends.
    let mut around: Vec<std::ops::Range<usize>> = Vec::new();
    for cap in RE_FN.captures_iter(code) {
        let (start, name) = (cap.get(0).unwrap().start(), cap[2].to_string());
        let public = cap.get(1).is_some();
        let head = read_fn_head(source, code, cap.get(0).unwrap().end());
        around.retain(|body| body.contains(&start));
        // The innermost block: a function can have an `impl` in it.
        let owner = owners.iter().filter(|(range, _)| range.contains(&start));
        let owner = owner.min_by_key(|(range, _)| range.len());
        // One in a method is not of the type.
        let owner = owner.filter(|(range, _)| around.iter().all(|body| body.start < range.start));
        if let Some((_, _, open)) = head {
            let body = brace_match_body(code, open);
            around.push(open..body.map_or(open, |body| open + body.len()));
        }
        let is_method = code[start..].starts_with([' ', '\t']);
        let is_standard = is_method && !public && STANDARD_METHODS.contains(&name.as_str());
        if !wanted(public, start) || is_standard {
            continue;
        }
        let Some((params, ret, _)) = head else {
            continue;
        };
        let line = line_starts.partition_point(|&at| at <= start);
        if public {
            file.exports.push(name.clone());
        }
        file.symbols.push(ParsedSymbol {
            signature: format_fn_sig(&name, params, ret),
            name: owner.map_or(name.clone(), |(_, owner)| format!("{owner}::{name}")),
            kind: SymbolKind::Function,
            line,
            doc: doc_map.get(&line).cloned(),
        });
    }

    // Structs
    for cap in RE_STRUCT.captures_iter(code) {
        let public = cap.get(1).is_some();
        if !wanted(public, cap.get(0).unwrap().start()) {
            continue;
        }
        let name = cap[2].to_string();
        let line = find_line(source, cap.get(0).unwrap().start());
        let doc = doc_map.get(&line).cloned();
        let signature = type_signature("struct", &name, impl_methods.get(&name));
        if public {
            file.exports.push(name.clone());
            file.key_types.push(format!("{name} struct"));
        }
        file.symbols.push(ParsedSymbol {
            name,
            kind: SymbolKind::Struct,
            line,
            signature,
            doc,
        });
    }

    // Enums
    for cap in RE_ENUM.captures_iter(code) {
        let public = cap.get(1).is_some();
        if !wanted(public, cap.get(0).unwrap().start()) {
            continue;
        }
        let name = cap[2].to_string();
        let line = find_line(source, cap.get(0).unwrap().start());
        let doc = doc_map.get(&line).cloned();
        let signature = type_signature("enum", &name, impl_methods.get(&name));
        if public {
            file.exports.push(name.clone());
            file.key_types.push(format!("{name} enum"));
        }
        file.symbols.push(ParsedSymbol {
            name,
            kind: SymbolKind::Enum,
            line,
            signature,
            doc,
        });
    }

    // Traits — harvest the method digest from the trait body itself.
    for cap in RE_TRAIT.captures_iter(code) {
        let public = cap.get(1).is_some();
        if !wanted(public, cap.get(0).unwrap().start()) {
            continue;
        }
        let name = cap[2].to_string();
        let m0 = cap.get(0).unwrap();
        let line = find_line(source, m0.start());
        let doc = doc_map.get(&line).cloned();
        let trait_methods = brace_match_body(source, m0.start()).map(collect_fn_names);
        let signature = type_signature("trait", &name, trait_methods.as_ref());
        if public {
            file.exports.push(name.clone());
            file.key_types.push(format!("{name} trait"));
        }
        file.symbols.push(ParsedSymbol {
            name,
            kind: SymbolKind::Trait,
            line,
            signature,
            doc,
        });
    }

    // Type aliases
    for cap in RE_PUB_TYPE.captures_iter(code) {
        if !wanted(true, cap.get(0).unwrap().start()) {
            continue;
        }
        let name = cap[1].to_string();
        file.exports.push(name.clone());
        file.key_types.push(format!("{name} type"));
    }

    // Constants
    for cap in RE_PUB_CONST.captures_iter(code) {
        if !wanted(true, cap.get(0).unwrap().start()) {
            continue;
        }
        let name = cap[1].to_string();
        file.exports.push(name);
    }

    // Imports (use statements)
    for cap in RE_USE.captures_iter(source) {
        let path = cap[1].to_string();
        // Extract the crate name (first segment)
        if let Some(crate_name) = path.split("::").next() {
            if !["crate", "self", "super"].contains(&crate_name)
                && !file.imports.contains(&crate_name.to_string())
            {
                file.imports.push(crate_name.to_string());
            }
        }
    }

    // Pattern detection
    detect_patterns(source, &mut file);

    // Generate summary
    (file.summary, file.summary_low_confidence) = generate_summary(&file, &lines);

    file
}

/// The blocks of methods in `code`, each with the type or trait they belong to.
fn owners(code: &str) -> Vec<(std::ops::Range<usize>, &str)> {
    let mut owners = Vec::new();
    for head in RE_METHODS.captures_iter(code) {
        let whole = head.get(0).unwrap();
        // `-> impl Iterator` on a line of its own.
        if code[..whole.start()]
            .trim_end()
            .ends_with(['>', ':', ',', '=', '&', '+', '<'])
        {
            continue;
        }
        let open = end_of_head(code, whole.end());
        let Some(open) = open.filter(|at| code[*at..].starts_with('{')) else {
            continue;
        };
        let owner = match head.get(1) {
            Some(name) => Some(name.as_str()),
            None => impl_type(&code[whole.end()..open]),
        };
        if let (Some(owner), Some(body)) = (owner, brace_match_body(code, open)) {
            owners.push((open..open + body.len() + 2, owner));
        }
    }
    owners
}

/// The brace or semicolon that ends the head of an item, which goes on from
/// `from`. Not one in brackets: `Key<{ N + 1 }>`, `[u8; 4]`.
fn end_of_head(code: &str, from: usize) -> Option<usize> {
    let (mut angles, mut others, mut before) = (0i32, 0i32, ' ');
    for (at, c) in code[from..].char_indices() {
        match c {
            '{' | ';' if angles <= 0 && others <= 0 => return Some(from + at),
            '{' | '[' | '(' => others += 1,
            '}' | ']' | ')' => others -= 1,
            // `[u8; 1 << 4]`
            _ if others > 0 => {}
            '<' => angles += 1,
            '>' if before != '-' => angles -= 1,
            _ => {}
        }
        before = c;
    }
    None
}

/// The type an `impl` is for, going by what stands between the word and the
/// brace: `<T: Into<String>> Store<T> for &'a mut session::Cart<T> where …`.
pub(in crate::indexer) fn impl_type(head: &str) -> Option<&str> {
    let is_word = |text: &str, word: &str| {
        let rest = text.strip_prefix(word);
        rest.is_some_and(|rest| rest.starts_with(char::is_whitespace))
    };
    let (mut angles, mut others, mut before) = (0i32, 0i32, ' ');
    let (mut from, mut to) = (0, head.len());
    let mut names_lifetimes = false;
    for (at, c) in head.char_indices() {
        match c {
            '(' | '[' | '{' => others += 1,
            ')' | ']' | '}' => others -= 1,
            _ if others > 0 => {}
            '<' => {
                if angles == 0 {
                    // `dyn for<'a> Service<'a>`
                    names_lifetimes = head[from..at].split_whitespace().last() == Some("for");
                }
                angles += 1;
            }
            '>' if before == '-' => {}
            '>' => {
                angles -= 1;
                // What stands right after `impl`.
                let is_first = || head[from..=at].trim_start().starts_with('<');
                if angles == 0 && (names_lifetimes || is_first()) {
                    from = at + 1;
                }
            }
            _ if angles > 0 || !before.is_whitespace() => {}
            _ if is_word(&head[at..], "for") => from = at + "for".len(),
            _ if is_word(&head[at..], "where") => {
                to = at;
                break;
            }
            _ => {}
        }
        before = c;
    }
    let of_type = head[from..to].split(['<', '(', '[', '+']).next()?.trim();
    let path = of_type.rsplit([' ', '\t', '\n', '\r', '&', '*']).next()?;
    let name = path.rsplit("::").next()?;
    // An array, a tuple and a function have no name.
    let has_name = name.starts_with(|c: char| c.is_alphabetic() || c == '_')
        && !matches!(
            name,
            "mut" | "const" | "dyn" | "fn" | "for" | "extern" | "unsafe"
        );
    has_name.then_some(name)
}

/// The byte ranges of the unit tests in `code`, which has no comments and
/// strings. A module that never closes goes on to the end of the file.
fn test_modules(code: &str) -> Vec<std::ops::Range<usize>> {
    RE_TEST_MOD
        .captures_iter(code)
        .filter(|head| !head[1].contains("not(test"))
        .map(|head| {
            let head = head.get(0).unwrap();
            let open = head.end() - 1;
            let body = brace_match_body(code, open);
            head.start()..body.map_or(code.len(), |body| open + body.len() + 2)
        })
        .collect()
}

/// The parameters and the return type (with any `where` clause) of a function
/// whose name ends at `from`, and the brace that opens its body. `None` for a
/// declaration without a body. `code` is `source` without its comments and
/// strings.
fn read_fn_head<'a>(
    source: &'a str,
    code: &str,
    from: usize,
) -> Option<(&'a str, Option<&'a str>, usize)> {
    let (params, end) = read_params(code, from)?;
    let body = end_of_head(code, end).filter(|at| code[*at..].starts_with('{'))?;
    let ret = source[end..body].trim().strip_prefix("->").map(str::trim);
    let params = source[end - 1 - params.len()..end - 1].trim();
    Some((params, ret, body))
}

fn format_fn_sig(name: &str, params: &str, ret: Option<&str>) -> String {
    let params_clean = params
        .lines()
        .map(|l| l.trim())
        .collect::<Vec<_>>()
        .join(" ");
    match ret {
        Some(r) => format!("fn {name}({params_clean}) -> {r}"),
        None => format!("fn {name}({params_clean})"),
    }
}

/// Build a map of line number → accumulated doc comment above that line.
fn build_doc_map(lines: &[&str]) -> std::collections::HashMap<usize, String> {
    let mut map = std::collections::HashMap::new();
    let mut doc_lines: Vec<String> = Vec::new();

    for (i, line) in lines.iter().enumerate() {
        let trimmed = line.trim();
        if let Some(doc) = trimmed.strip_prefix("/// ") {
            doc_lines.push(doc.to_string());
        } else if trimmed == "///" {
            doc_lines.push(String::new());
        } else if !doc_lines.is_empty() {
            // Attach doc to this line (1-indexed)
            let doc = doc_lines.join(" ").trim().to_string();
            if !doc.is_empty() {
                map.insert(i + 1, doc);
            }
            doc_lines.clear();
        }
    }
    map
}

use super::{blank_text, brace_match_body, find_line, read_params};
use crate::indexer::scanner::Language;

/// Build a type signature enriched with a method-name digest. When the type has
/// no associated methods the bare `kind name` head is used (still richer than
/// the old empty signature). Mirrors the Python parser's class digest.
fn type_signature(kind: &str, name: &str, methods: Option<&Vec<String>>) -> String {
    let head = format!("{kind} {name}");
    match methods {
        Some(m) if !m.is_empty() => {
            let top: Vec<&str> = m.iter().take(12).map(String::as_str).collect();
            format!("{head} — methods: {}", top.join(", "))
        }
        _ => head,
    }
}

/// Map each Self type to the method names declared across its `impl` blocks
/// (inherent + trait impls) in this file. Cross-file impls are not seen — a
/// per-file parser limitation that's fine for a keyword digest.
fn build_impl_method_map(source: &str) -> std::collections::HashMap<String, Vec<String>> {
    let mut map: std::collections::HashMap<String, Vec<String>> = std::collections::HashMap::new();
    for cap in RE_IMPL_HEADER.captures_iter(source) {
        let self_ty = cap[1].to_string();
        if let Some(body) = brace_match_body(source, cap.get(0).unwrap().start()) {
            let entry = map.entry(self_ty).or_default();
            for name in collect_fn_names(body) {
                if !entry.contains(&name) {
                    entry.push(name);
                }
            }
        }
    }
    map
}

/// Collect deduped function/method names from a trait or impl body, in source
/// order. Skips `__`-style and operator names are not a concern in Rust.
fn collect_fn_names(body: &str) -> Vec<String> {
    let mut names = Vec::new();
    let mut seen = std::collections::HashSet::new();
    for cap in RE_FN_NAME.captures_iter(body) {
        let name = cap[1].to_string();
        if seen.insert(name.clone()) {
            names.push(name);
        }
    }
    names
}

fn detect_patterns(source: &str, file: &mut ParsedFile) {
    // Error handling patterns
    if source.contains("thiserror") || source.contains("#[error(") {
        file.patterns.push("error_handling".to_string());
    }

    // HTTP handler patterns
    if source.contains("#[get(")
        || source.contains("#[post(")
        || source.contains("#[put(")
        || source.contains("#[delete(")
        || source.contains("HttpRequest")
        || source.contains("HttpResponse")
        || source.contains("axum::")
        || source.contains("actix_web")
    {
        file.patterns.push("http_handler".to_string());
    }

    // Database patterns
    if source.contains("sqlx::")
        || source.contains("diesel::")
        || source.contains("sea_orm")
        || source.contains("rusqlite")
    {
        file.patterns.push("database".to_string());
    }

    // Test patterns
    if source.contains("#[test]") || source.contains("#[tokio::test]") {
        file.patterns.push("tests".to_string());
    }

    // Trait impls
    for cap in RE_IMPL_TRAIT.captures_iter(source) {
        let trait_name = cap[1].to_string();
        let type_name = cap[2].to_string();
        file.patterns
            .push(format!("impl {trait_name} for {type_name}"));
    }

    // Derive macros
    for cap in RE_DERIVE.captures_iter(source) {
        let derives: Vec<&str> = cap[1].split(',').map(|s| s.trim()).collect();
        for d in derives {
            if ["Serialize", "Deserialize", "Clone", "Debug"].contains(&d) {
                continue; // Too common to track
            }
            file.patterns.push(format!("derive({d})"));
        }
    }
}

const RUST_PATTERN_LABELS: &[(&str, &str)] = &[
    ("error_handling", "error types"),
    ("http_handler", "HTTP request handlers"),
    ("database", "database queries"),
    ("tests", "tests"),
];

fn generate_summary(file: &ParsedFile, lines: &[&str]) -> (String, bool) {
    super::generate_summary_common(file, RUST_PATTERN_LABELS, || {
        // Rust-specific fallback: first comment, then line count. Both are
        // low-confidence: the first `// ` comment is as often a license
        // line or a TODO as a description.
        for line in lines.iter().take(20) {
            let trimmed = line.trim();
            if let Some(comment) = trimmed.strip_prefix("// ") {
                if !comment.is_empty() && !comment.starts_with("---") && !comment.starts_with("──")
                {
                    return comment.to_string();
                }
            }
        }
        format!("{} lines of Rust code", lines.len())
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_pub_fn() {
        let src = r#"
/// Validates a JWT token.
pub fn validate_token(token: &str, secret: &[u8]) -> Result<Claims, AuthError> {
    todo!()
}
"#;
        let result = parse(src, false);
        assert!(result.exports.contains(&"validate_token".to_string()));
        assert_eq!(result.symbols.len(), 1);
        assert_eq!(result.symbols[0].kind, SymbolKind::Function);
        assert!(result.symbols[0].doc.as_ref().unwrap().contains("JWT"));
    }

    fn names(src: &str, include_private: bool) -> Vec<String> {
        let symbols = parse(src, include_private).symbols;
        symbols.into_iter().map(|s| s.name).collect()
    }

    #[test]
    fn private_items_follow_the_flag_and_are_no_exports() {
        let src = "fn inner() {}\npub(super) fn shared() {}\nstruct State {\n    n: u8,\n}\npub fn outer() {}\n";
        assert_eq!(names(src, false), ["shared", "outer"]);
        let all = names(src, true);
        assert_eq!(all.len(), 4, "{all:?}");
        let file = parse(src, true);
        assert_eq!(file.exports, ["shared", "outer"]);
        assert!(file.key_types.is_empty());
        // Of a trait that nearly every type has, but not a function so named.
        let index = "impl Index<u8> for A {\n    fn index(&self, i: u8) -> &u8 {\n        &self.0\n    }\n}\n";
        assert!(names(index, true).is_empty());
        assert_eq!(names("fn index() {}\n", true), ["index"]);
    }

    #[test]
    fn a_method_has_the_name_of_its_type() {
        let src = "pub struct Store;\nimpl Store {\n    pub fn open() {}\n    fn close(&self) {}\n}\nimpl<'a, T: Fn(u8) -> bool> Iterator for Walk<'a, T>\nwhere\n    T: Clone,\n{\n    fn advance(&mut self) -> Option<u8> {\n        None\n    }\n}\nimpl Digest for Key<[u8; 4]> {\n    fn digest(&self) {}\n}\npub trait Engine {\n    fn name(&self) -> &str;\n    fn ready(&self) -> bool {\n        true\n    }\n}\nimpl crate::Engine for &mut a::Disk {\n    fn name(&self) -> &str {\n        \"disk\"\n    }\n}\nmod inner {\n    impl super::Store {\n        pub fn sync(&self) {}\n    }\n}\npub fn open() {}\n";
        let all = names(src, true);
        for name in [
            "Store::open",
            "Store::close",
            "Walk::advance",
            "Key::digest",
            "Engine::ready",
            "Disk::name",
            "Store::sync",
            "open",
        ] {
            assert!(all.contains(&name.to_string()), "{name} is not in {all:?}");
        }
        let file = parse(src, true);
        // Whether a name is public goes by the name alone.
        assert!(
            file.exports.contains(&"sync".to_string()),
            "{:?}",
            file.exports
        );
        assert!(!file.exports.iter().any(|name| name.contains("::")));
    }

    #[test]
    fn a_function_belongs_to_the_type_of_its_own_block() {
        for (src, expected) in [
            // A return type on its own line is no block of methods.
            (
                "pub fn iter(&self) ->\n    impl Iterator<Item = u8>\n{\n    fn step() {}\n}\n",
                vec!["iter", "step"],
            ),
            (
                "trait Feed {\n    fn items(&self) ->\n        impl Iterator<Item = u8>;\n}\nfn after() {}\n",
                vec!["after", "Feed"],
            ),
            // One in a method is not of the type, one in an `impl` there is.
            (
                "impl Store {\n    fn parse(&self) {\n        fn helper() {}\n        impl Inner {\n            fn deep() {}\n        }\n    }\n    fn last() {}\n}\n",
                vec!["Store::parse", "helper", "Inner::deep", "Store::last"],
            ),
            (
                "impl<const N: usize> Buf<{ N + 1 }> {\n    fn size() {}\n}\n",
                vec!["Buf::size"],
            ),
            (
                "impl<const N: usize> Buf<{ N > 0 }, { 1 << N }> {\n    fn grow() -> Buf<{ N + 2 }> {\n        fn helper() {}\n    }\n}\n",
                vec!["Buf::grow", "helper"],
            ),
            (
                "impl Read for Buf<[u8; 1 << 8]> {\n    fn fill<T: Block<[u8; 1 << 4]>>(t: T) {}\n}\n",
                vec!["Buf::fill"],
            ),
        ] {
            assert_eq!(names(src, true), expected, "{src}");
        }
        for (head, of_type) in [
            (
                "<T> LongTrait<T> for\n    a::LongType<T>\n",
                Some("LongType"),
            ),
            (" Trait for &mut\tStore ", Some("Store")),
            (" dyn Engine + Send + 'static ", Some("Engine")),
            (" where_clause::Builder ", Some("Builder")),
            (" Trait<[u8; 1 << 8]> for Buf ", Some("Buf")),
            (" dyn for<'a> Service<'a> + Send ", Some("Service")),
            (" Trait for for<'a> fn(&'a str) ", None),
            (" Trait for &'a mut [u8] ", None),
            (" Trait for *const [T] ", None),
            (" Trait for (A, B) ", None),
            (" Trait for fn(u8) -> u8 ", None),
            (" From<u8> for $ty ", None),
        ] {
            assert_eq!(impl_type(head), of_type, "{head}");
        }
    }

    #[test]
    fn only_the_unit_tests_of_a_file_are_left_out() {
        let tests_with_a_string = "#[cfg(test)]\nmod tests {\n    const SRC: &str = r#\"\npub fn in_text() {\n}\n\"#;\n    pub fn helper() {}\n}\nfn after() {}\n";
        let on_one_line = "#[cfg(test)]\nmod tests { fn smoke() {} }\n\nfn after() {}\n";
        let with_a_feature = "    #[cfg(all(test, feature = \"x\"))]\n    // Slow.\n    mod slow {\n        fn smoke() {}\n    }\nfn after() {}\n";
        for src in [tests_with_a_string, on_one_line, with_a_feature] {
            assert_eq!(names(src, true), ["after"], "{src}");
        }
        let other = "#[cfg(all(not(test), unix))]\nmod imp {\n    fn real() {}\n}\n";
        assert_eq!(names(other, true), ["real"]);
    }

    #[test]
    fn comments_and_strings_hold_no_items_and_hide_none() {
        let src = "/*\nfn old() {}\n*/\nconst HELP: &str = \"\nfn shown() {}\n\";\nfn real(\n    // 1) the first\n    a: u8,\n) -> u8\nwhere\n    // Needed; see below {\n    u8: Copy,\n{\n    a\n}\n";
        let file = parse(src, true);
        assert_eq!(names(src, true), ["real"]);
        assert!(file.symbols[0].signature.contains("a: u8"));
    }

    #[test]
    fn unit_tests_and_standard_methods_are_left_out() {
        let src = "impl Drop for Guard {\n    fn drop(&mut self) {}\n}\n\n#[cfg(test)]\nmod tests {\n    fn helper() {}\n\n    #[test]\n    fn works() {}\n}\n\nfn after() {}\n";
        assert_eq!(names(src, true), ["after"]);
    }

    #[test]
    fn parameters_may_hold_parentheses_and_generics() {
        let src = "pub fn each<F: Fn(u8) -> bool>(items: &[(u8, u8)], keep: F) -> [u8; 4]\nwhere\n    F: Send,\n{\n}\n";
        let file = parse(src, false);
        assert_eq!(file.symbols.len(), 1);
        let signature = &file.symbols[0].signature;
        assert!(signature.contains("items: &[(u8, u8)]"), "{signature}");
        assert!(signature.contains("[u8; 4]"), "{signature}");
        assert_eq!(file.symbols[0].line, 1);
    }

    #[test]
    fn parse_pub_struct_and_enum() {
        let src = r#"
/// User claims from JWT.
pub struct Claims {
    pub user_id: String,
}

pub enum AuthError {
    Expired,
    Invalid,
}
"#;
        let result = parse(src, false);
        assert!(result.exports.contains(&"Claims".to_string()));
        assert!(result.exports.contains(&"AuthError".to_string()));
        assert!(result.key_types.contains(&"Claims struct".to_string()));
        assert!(result.key_types.contains(&"AuthError enum".to_string()));
    }

    #[test]
    fn parse_module_doc() {
        let src = r#"//! JWT auth middleware — validates tokens and extracts claims.

pub fn validate() {}
"#;
        let result = parse(src, false);
        assert!(result.module_doc.is_some());
        assert!(result.summary.contains("JWT auth middleware"));
    }

    #[test]
    fn parse_imports() {
        let src = r#"
use std::path::Path;
use serde::Serialize;
use crate::db;
"#;
        let result = parse(src, false);
        assert!(result.imports.contains(&"std".to_string()));
        assert!(result.imports.contains(&"serde".to_string()));
        assert!(!result.imports.contains(&"crate".to_string()));
    }

    #[test]
    fn struct_signature_includes_impl_method_digest() {
        let src = r#"
pub struct SqlCompiler {
    dialect: String,
}

impl SqlCompiler {
    pub fn compile(&self, q: &Query) -> String { String::new() }
    fn as_sql(&self) -> String { String::new() }
}
"#;
        let result = parse(src, false);
        let s = result.symbols.iter().find(|s| s.name == "SqlCompiler").unwrap();
        assert!(s.signature.contains("methods:"), "got: {}", s.signature);
        assert!(s.signature.contains("compile"));
        assert!(s.signature.contains("as_sql"));
    }

    #[test]
    fn struct_signature_includes_trait_impl_methods() {
        let src = r#"
pub struct Foo;

impl std::fmt::Display for Foo {
    fn fmt(&self, f: &mut Formatter) -> Result { Ok(()) }
}
"#;
        let result = parse(src, false);
        let s = result.symbols.iter().find(|s| s.name == "Foo").unwrap();
        assert!(s.signature.contains("fmt"), "got: {}", s.signature);
    }

    #[test]
    fn trait_signature_includes_method_digest() {
        let src = r#"
pub trait Resolver {
    fn resolve(&self, url: &str) -> Match;
    fn reverse(&self, name: &str) -> String;
}
"#;
        let result = parse(src, false);
        let t = result.symbols.iter().find(|s| s.name == "Resolver").unwrap();
        assert!(t.signature.contains("resolve"), "got: {}", t.signature);
        assert!(t.signature.contains("reverse"));
    }

    #[test]
    fn type_without_methods_has_bare_signature() {
        let src = "pub struct Claims { pub user_id: String }";
        let result = parse(src, false);
        let s = result.symbols.iter().find(|s| s.name == "Claims").unwrap();
        assert_eq!(s.signature, "struct Claims");
    }

    #[test]
    fn detect_error_handling() {
        let src = r#"
use thiserror::Error;

#[derive(Error, Debug)]
pub enum MyError {
    #[error("not found")]
    NotFound,
}
"#;
        let result = parse(src, false);
        assert!(result.patterns.contains(&"error_handling".to_string()));
    }
}
