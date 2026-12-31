//! Language-specific source code parsers.
//!
//! Each parser extracts structured information from source files:
//! - Doc comments and module-level descriptions
//! - Public function/type signatures
//! - Import/export lists
//! - Pattern detection (error handling, HTTP routes, tests, etc.)

pub mod generic;
pub mod python;
pub mod rust;
pub mod typescript;

use crate::indexer::scanner::Language;

/// Information extracted from a source file by a language parser.
#[derive(Debug, Clone, Default)]
pub struct ParsedFile {
    /// 1-2 sentence summary of the file's purpose.
    pub summary: String,
    /// True when `summary` is a fallback (a line or symbol count, the first
    /// plain comment in the file, or "no summary available") rather than
    /// text drawn from doc comments, detected patterns, types or exports.
    /// It reads like a description but says little about what the file is
    /// for, so agent-facing summaries such as `axil boot` leave it out.
    pub summary_low_confidence: bool,
    /// Exported/public symbols.
    pub exports: Vec<String>,
    /// Import statements (module/crate names).
    pub imports: Vec<String>,
    /// Key types defined in this file (e.g. "Claims struct", "AuthError enum").
    pub key_types: Vec<String>,
    /// Extracted symbol information.
    pub symbols: Vec<ParsedSymbol>,
    /// Detected patterns (e.g. "error_handling", "http_handler", "tests").
    pub patterns: Vec<String>,
    /// Module-level doc comment, if any.
    pub module_doc: Option<String>,
}

/// A parsed public symbol (function, struct, enum, trait, etc.).
#[derive(Debug, Clone)]
pub struct ParsedSymbol {
    pub name: String,
    pub kind: SymbolKind,
    pub line: usize,
    pub signature: String,
    pub doc: Option<String>,
}

/// Kind of symbol.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SymbolKind {
    Function,
    Struct,
    Enum,
    Trait,
    Interface,
    Class,
    Type,
    Constant,
}

impl SymbolKind {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Function => "function",
            Self::Struct => "struct",
            Self::Enum => "enum",
            Self::Trait => "trait",
            Self::Interface => "interface",
            Self::Class => "class",
            Self::Type => "type",
            Self::Constant => "constant",
        }
    }
}

/// Find the 1-indexed line number for a byte offset in source text.
pub(super) fn find_line(source: &str, offset: usize) -> usize {
    source[..offset].lines().count() + 1
}

/// Return the text inside the first balanced `{ … }` block at or after `from`,
/// or `None` when no balanced block is found. Naive brace counting (ignores
/// braces inside strings/comments) — good enough to harvest a member-name
/// digest for proxy enrichment, where a little over- or under-capture only
/// nudges the embedded keyword set.
pub(super) fn brace_match_body(source: &str, from: usize) -> Option<&str> {
    let open = from + source[from..].find('{')?;
    let mut depth = 0i32;
    for (i, c) in source[open..].char_indices() {
        match c {
            '{' => depth += 1,
            '}' => {
                depth -= 1;
                if depth == 0 {
                    return Some(&source[open + 1..open + i]);
                }
            }
            _ => {}
        }
    }
    None
}

/// `source` with everything in comments and string literals turned to blanks,
/// so that code written there isn't taken for code of the file, and brackets
/// there don't count. Offsets, line breaks and the quotes themselves stay.
pub(super) fn blank_text(source: &str, language: Language) -> String {
    let is_rust = language == Language::Rust;
    // A backtick in the text of a page opens no template. One then seems to
    // go on to the end of the file, which is read without templates instead.
    blank_text_of(source, is_rust, !is_rust)
        .or_else(|| blank_text_of(source, is_rust, false))
        .unwrap_or_else(|| source.to_string())
}

/// `None` if a template literal never ends.
fn blank_text_of(source: &str, is_rust: bool, has_templates: bool) -> Option<String> {
    let mut out = source.as_bytes().to_vec();
    let bytes = source.as_bytes();
    let mut blank = |from: usize, to: usize| {
        for byte in &mut out[from..to] {
            if *byte != b'\n' {
                *byte = b' ';
            }
        }
    };
    let mut at = 0;
    // The last byte of code, and the word it ends, tell a regular expression
    // from a division.
    let mut last_code = 0;
    // The braces open in each `${…}` around this place. All in them is text of
    // the outermost template.
    let mut expressions: Vec<usize> = Vec::new();
    while at < bytes.len() {
        let rest = &bytes[at..];
        let was_in_text = !expressions.is_empty();
        let to_template_text = match (rest[0], expressions.last_mut()) {
            (b'`', _) => has_templates,
            (b'}', Some(0)) => {
                expressions.pop();
                true
            }
            (b'}', Some(open)) => {
                *open -= 1;
                false
            }
            (b'{', Some(open)) => {
                *open += 1;
                false
            }
            _ => false,
        };
        if to_template_text {
            let (end, opens_expression) = end_of_template_text(bytes, at + 1)?;
            if opens_expression {
                expressions.push(0);
            }
            let from = if was_in_text { at } else { at + 1 };
            let is_in_text = !expressions.is_empty();
            blank(from, if is_in_text { end } else { end - 1 });
            at = end;
            last_code = at;
            continue;
        }
        let end = match rest[0] {
            b'/' if rest.starts_with(b"//") => {
                let end = at + rest.iter().position(|b| *b == b'\n').unwrap_or(rest.len());
                blank(at, end);
                at = end;
                continue;
            }
            b'/' if rest.starts_with(b"/*") => {
                let end = end_of_block_comment(bytes, at, is_rust);
                blank(at, end);
                at = end;
                continue;
            }
            b'"' if is_rust => match raw_string_hashes(bytes, at) {
                Some(hashes) => end_of_raw_string(bytes, at, hashes),
                None => end_of_quoted(bytes, at, true),
            },
            b'\'' if is_rust => end_of_char(source, at),
            b'"' | b'\'' if !is_rust => end_of_quoted(bytes, at, false),
            // `/>` ends a tag.
            b'/' if !is_rust
                && !rest.starts_with(b"/>")
                && regex_may_start(&source[..last_code]) =>
            {
                end_of_regex(bytes, at)
            }
            _ => at + 1,
        };
        if was_in_text {
            blank(at, end);
        } else if end > at + 1 {
            // One that the end of the file cuts off has none.
            let has_quote = bytes[end - 1] == rest[0];
            blank(at + 1, if has_quote { end - 1 } else { end });
        }
        at = end;
        if !rest[0].is_ascii_whitespace() {
            last_code = at;
        }
    }
    // Whole characters were replaced, byte by byte.
    let is_whole = expressions.is_empty();
    is_whole.then(|| String::from_utf8(out).ok()).flatten()
}

/// Rust's block comments nest.
fn end_of_block_comment(bytes: &[u8], from: usize, nests: bool) -> usize {
    let (mut at, mut depth) = (from + 2, 1);
    while at < bytes.len() {
        if bytes[at..].starts_with(b"*/") {
            at += 2;
            depth -= 1;
            if depth == 0 {
                return at;
            }
        } else if nests && bytes[at..].starts_with(b"/*") {
            at += 2;
            depth += 1;
        } else {
            at += 1;
        }
    }
    bytes.len()
}

/// The end of a string with escapes. One that may not span lines and doesn't
/// close on its line is no string, but for example an apostrophe in JSX: the
/// end is then that of the quote alone.
fn end_of_quoted(bytes: &[u8], from: usize, spans_lines: bool) -> usize {
    let mut at = from + 1;
    while at < bytes.len() {
        match bytes[at] {
            b'\\' if bytes[at + 1..].starts_with(b"\r\n") => at += 2,
            b'\\' => at += 1,
            b'\n' if !spans_lines => return from + 1,
            b if b == bytes[from] => return at + 1,
            _ => {}
        }
        at += 1;
    }
    if spans_lines {
        bytes.len()
    } else {
        from + 1
    }
}

/// For a quote that opens a raw string (`r"`, `br##"`): how many `#` it has.
fn raw_string_hashes(bytes: &[u8], quote: usize) -> Option<usize> {
    let hashes = bytes[..quote].iter().rev().take_while(|b| **b == b'#');
    let hashes = hashes.count();
    let prefix = &bytes[..quote - hashes];
    let prefix = prefix.strip_suffix(b"r")?;
    let prefix = prefix
        .strip_suffix(b"b")
        .or(prefix.strip_suffix(b"c"))
        .unwrap_or(prefix);
    let in_a_word = prefix
        .last()
        .is_some_and(|b| b.is_ascii_alphanumeric() || *b == b'_');
    (!in_a_word).then_some(hashes)
}

fn end_of_raw_string(bytes: &[u8], from: usize, hashes: usize) -> usize {
    let mut at = from + 1;
    while at < bytes.len() {
        let closing = bytes[at] == b'"'
            && bytes[at + 1..].iter().take_while(|b| **b == b'#').count() >= hashes;
        at += 1;
        if closing {
            return at;
        }
    }
    bytes.len()
}

/// The end of a character literal, or of the quote alone for a lifetime.
fn end_of_char(source: &str, from: usize) -> usize {
    let mut rest = source[from + 1..].char_indices();
    match rest.next() {
        Some((_, '\\')) => {
            // The escaped character may be a quote itself.
            rest.next();
            let close = rest
                .find(|(_, c)| *c == '\'')
                .map(|(i, _)| from + 1 + i + 1);
            close.unwrap_or(from + 1)
        }
        Some(_) => match rest.next() {
            Some((i, '\'')) => from + 1 + i + 1,
            _ => from + 1,
        },
        None => from + 1,
    }
}

/// The end of a template literal's text from `from`, and whether a `${` ends
/// it rather than the closing backtick. `None` if neither comes.
fn end_of_template_text(bytes: &[u8], from: usize) -> Option<(usize, bool)> {
    let mut at = from;
    while at < bytes.len() {
        match bytes[at] {
            b'\\' => at += 1,
            b'`' => return Some((at + 1, false)),
            b'$' if bytes.get(at + 1) == Some(&b'{') => return Some((at + 2, true)),
            _ => {}
        }
        at += 1;
    }
    None
}

/// Whether a slash after `code` opens a regular expression.
fn regex_may_start(code: &str) -> bool {
    if code.ends_with("=>") {
        return true;
    }
    if code.ends_with("++") || code.ends_with("--") {
        return false;
    }
    let word = code
        .rsplit(|c: char| !c.is_alphanumeric() && c != '_')
        .next()
        .unwrap_or("");
    let is_name = code[..code.len() - word.len()].ends_with(['.', '$']);
    match code.chars().next_back() {
        None => true,
        Some(c) if "(,=:[!&|?{};+-*%~^".contains(c) => true,
        Some(_) if is_name => false,
        Some(_) => matches!(
            word,
            "return"
                | "typeof"
                | "case"
                | "in"
                | "of"
                | "else"
                | "do"
                | "throw"
                | "await"
                | "yield"
                | "void"
                | "delete"
        ),
    }
}

/// The end of a regular expression, or of the slash alone if none closes on its
/// line.
fn end_of_regex(bytes: &[u8], from: usize) -> usize {
    let (mut at, mut in_class) = (from + 1, false);
    while at < bytes.len() {
        match bytes[at] {
            b'\\' => at += 1,
            b'\n' => break,
            b'[' => in_class = true,
            b']' => in_class = false,
            b'/' if !in_class && !is_in_tag(bytes, from, at) => return at + 1,
            _ => {}
        }
        at += 1;
    }
    from + 1
}

/// Whether the slash at `at` is the one of `<br />` or `</b>`: then what began
/// at `from` was no regular expression but a slash in the text of a page, or a
/// division.
fn is_in_tag(bytes: &[u8], from: usize, at: usize) -> bool {
    let rest = &bytes[at + 1..];
    let is_name = |byte: &&u8| byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'-' | b'_');
    let name = match at > from + 1 && bytes[at - 1] == b'<' {
        true => rest.iter().take_while(is_name).count(),
        false => 0,
    };
    rest.get(name) == Some(&b'>')
}

/// The parameter list that opens at or after `from`, and the offset just past
/// its closing parenthesis. Generic parameters before it are stepped over, and
/// parentheses inside it (`f: impl Fn(&str)`, `pairs: &[(A, B)]`) belong to it.
/// `None` when anything else comes first or the list never closes.
pub(super) fn read_params(source: &str, from: usize) -> Option<(&str, usize)> {
    let mut open = None;
    let (mut angles, mut parens) = (0usize, 0usize);
    // Of brackets among the generic parameters. What stands in them can have a
    // less-than sign: `T: Block<[u8; 1 << 4]>`.
    let mut inner = 0usize;
    let mut before = ' ';
    for (i, c) in source[from..].char_indices() {
        let at = from + i;
        match c {
            '{' | '[' if angles > 0 => inner += 1,
            '}' | ']' if angles > 0 => inner = inner.checked_sub(1)?,
            _ if inner > 0 => {}
            // It was a less-than sign, or a tag.
            ';' if angles > 0 => return None,
            '(' if angles == 0 => {
                if parens == 0 {
                    open = Some(at + 1);
                }
                parens += 1;
            }
            ')' if angles == 0 => {
                parens = parens.checked_sub(1)?;
                if parens == 0 {
                    return Some((&source[open?..at], at + 1));
                }
            }
            '<' if parens == 0 => angles += 1,
            // The arrow of `F: Fn(A) -> B` or `F extends () => B` closes nothing.
            '>' if parens == 0 && !matches!(before, '-' | '=') => angles = angles.checked_sub(1)?,
            _ if parens == 0 && angles == 0 && !c.is_whitespace() => return None,
            _ => {}
        }
        before = c;
    }
    None
}

/// Generate a summary from parsed file data with pattern-specific labels.
///
/// Shared logic across all language parsers. Each parser provides its own
/// `pattern_labels` mapping (e.g. `"http_handler"` → `"HTTP request handlers"`)
/// and a `last_resort` fallback string for when nothing else works. Returns
/// the summary and whether it is low-confidence, which is exactly when it
/// came from `last_resort`.
pub(super) fn generate_summary_common(
    file: &ParsedFile,
    pattern_labels: &[(&str, &str)],
    last_resort: impl Fn() -> String,
) -> (String, bool) {
    let confident = |s: String| (s, false);

    // Priority 1: Module-level doc comment
    if let Some(ref doc) = file.module_doc {
        let first = doc.split('.').next().unwrap_or(doc).trim();
        if !first.is_empty() {
            return confident(first.to_string());
        }
    }

    // Priority 2: Best symbol doc comment
    let best_doc = file
        .symbols
        .iter()
        .filter_map(|s| s.doc.as_deref())
        .filter(|d| d.len() > 10)
        .max_by_key(|d| d.len());

    if let Some(doc) = best_doc {
        let first = doc.split('.').next().unwrap_or(doc).trim();
        if first.len() > 15 {
            if !file.key_types.is_empty() {
                let types: Vec<&str> = file.key_types.iter().take(2).map(|s| s.as_str()).collect();
                return confident(format!("{first}. Defines {}", types.join(", ")));
            }
            return confident(first.to_string());
        }
    }

    // Priority 3: Pattern-based description
    let mut desc_parts = Vec::new();
    for pat in &file.patterns {
        for (key, label) in pattern_labels {
            if pat.as_str() == *key {
                desc_parts.push(label.to_string());
                break;
            }
        }
        // Also include trait impls directly
        if pat.starts_with("impl ") {
            desc_parts.push(pat.clone());
        }
    }

    // Priority 4: Key types
    if !file.key_types.is_empty() && desc_parts.is_empty() {
        let types: Vec<&str> = file.key_types.iter().take(3).map(|s| s.as_str()).collect();
        desc_parts.push(format!("defines {}", types.join(", ")));
    }

    // Priority 5: Exports
    if desc_parts.is_empty() && !file.exports.is_empty() {
        let top: Vec<&str> = file.exports.iter().take(3).map(|s| s.as_str()).collect();
        desc_parts.push(format!("provides {}", top.join(", ")));
    }

    if !desc_parts.is_empty() {
        confident(desc_parts.join("; "))
    } else {
        (last_resort(), true)
    }
}

/// Whether `summary` has the shape of a parser or module fallback: empty or
/// punctuation only, "no summary available", "N lines of <Lang> code", or
/// comma-separated counts such as "2 functions, 1 types, 40 lines" or
/// "3 files".
///
/// For records indexed before `summary_low_confidence` existed. The
/// first-comment fallback cannot be told apart from a real summary by its
/// text, so this catches only the machine-shaped ones.
pub fn is_fallback_summary(summary: &str) -> bool {
    let s = summary.trim();
    if s.chars()
        .all(|c| c.is_ascii_punctuation() || c.is_whitespace())
    {
        return true;
    }
    if s == "no summary available" {
        return true;
    }
    let count_of = |part: &str, nouns: &[&str]| {
        let mut words = part.split_whitespace();
        matches!(
            (words.next(), words.next(), words.next()),
            (Some(n), Some(noun), None) if n.parse::<u64>().is_ok() && nouns.contains(&noun)
        )
    };
    let words: Vec<&str> = s.split_whitespace().collect();
    if let [n, "lines", "of", _, "code"] = words.as_slice() {
        if n.parse::<u64>().is_ok() {
            return true;
        }
    }
    s.split(", ")
        .all(|part| count_of(part, &["functions", "types", "lines", "files"]))
}

/// The summary of an indexed file or module record worth showing an agent,
/// or `None` when all it has is a fallback.
///
/// A record tagged `summary_low_confidence` has nothing to show. A module
/// whose files mix confident and fallback summaries carries
/// `confident_summary`, built from the confident ones only, and that is
/// preferred. Otherwise `summary` is used with any fallback-shaped parts
/// ([`is_fallback_summary`]) dropped, which also cleans module summaries
/// indexed before the tag existed.
pub fn confident_summary(data: &serde_json::Value) -> Option<String> {
    let text = |key: &str| data.get(key).and_then(serde_json::Value::as_str);
    if data
        .get("summary_low_confidence")
        .and_then(serde_json::Value::as_bool)
        == Some(true)
    {
        return None;
    }
    if let Some(c) = text("confident_summary").filter(|c| !c.trim().is_empty()) {
        return Some(c.to_string());
    }
    let parts: Vec<&str> = text("summary")?
        .split(". ")
        .map(str::trim)
        .filter(|p| !is_fallback_summary(p.trim_end_matches('.')))
        .collect();
    (!parts.is_empty()).then(|| parts.join(". "))
}

/// Parse a source file and extract structured information.
pub fn parse_file(source: &str, language: Language, include_private: bool) -> ParsedFile {
    match language {
        Language::Rust => rust::parse(source, include_private),
        Language::TypeScript | Language::JavaScript => typescript::parse(source, include_private),
        Language::Python => python::parse(source, include_private),
        _ => generic::parse(source),
    }
}

/// Whether other files can't use `symbol`, going by what its language says of
/// it: a leading underscore in Python, no `pub` or `export` elsewhere.
pub(crate) fn is_private(symbol: &ParsedSymbol, file: &ParsedFile, language: Language) -> bool {
    match language {
        Language::Python => symbol
            .name
            .split('.')
            .any(|part| part.starts_with('_') && !part.ends_with("__")),
        Language::TypeScript | Language::JavaScript => typescript::is_private(symbol, file),
        _ => {
            let name = symbol.name.rsplit("::").next().unwrap_or(&symbol.name);
            !file.exports.iter().any(|known| known == name)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn parsers_tag_fallback_summaries() {
        let rust = parse_file("fn a() {}\n", Language::Rust, false);
        assert_eq!(rust.summary, "1 lines of Rust code");
        assert!(rust.summary_low_confidence);

        let comment = parse_file(
            "// TODO: split this file\nfn a() {}\n",
            Language::Rust,
            false,
        );
        assert_eq!(comment.summary, "TODO: split this file");
        assert!(comment.summary_low_confidence, "a first comment is a guess");

        let documented = parse_file("//! Token cache.\nfn a() {}\n", Language::Rust, false);
        assert!(!documented.summary_low_confidence);

        let python = parse_file("x = 1\n", Language::Python, false);
        assert_eq!(python.summary, "no summary available");
        assert!(python.summary_low_confidence);

        let generic = generic::parse("package main\nfunc main() {}\n");
        assert!(generic.summary_low_confidence, "{}", generic.summary);
        let generic_doc = generic::parse("// Package auth checks tokens.\npackage auth\n");
        assert!(!generic_doc.summary_low_confidence);
    }

    #[test]
    fn comments_and_strings_become_blanks_at_the_same_offsets() {
        let blanked = |source: &str, language| {
            let code = blank_text(source, language);
            assert_eq!(code.len(), source.len());
            code.split_whitespace().collect::<Vec<_>>().join(" ")
        };
        for (source, code) in [
            ("a /* b /* c */ d */ e // f\ng", "a e g"),
            (
                r#"x("a \" b", 'c', '\'', '"', y)"#,
                r#"x(" ", ' ', ' ', ' ', y)"#,
            ),
            ("fn f<'a>(s: &'a str) -> 'a", "fn f<'a>(s: &'a str) -> 'a"),
            ("r#\"say \"hi\"\"# + r#type", "r#\" \"# + r#type"),
            ("let é = \"é}\"; '…'; z", "let é = \" \"; ' '; z"),
            ("/* a */ let s = \"café", "let s = \""),
        ] {
            assert_eq!(blanked(source, Language::Rust), code, "{source}");
        }
        for (source, code) in [
            ("a = `x ${b + `y ${c}`} z`; d", "a = ` `; d"),
            (
                "s.replace(/[/'\"`]/g, '') / 2 / n",
                "s.replace(/ /g, '') / 2 / n",
            ),
            ("<p>Don't</p>\nnext()", "<p>Don't</p>\nnext()"),
            ("/* x */ <p>It's café\n</p>", "<p>It's café\n</p>"),
            ("<A b={x} /><B c={y} />", "<A b={x} /><B c={y} />"),
            ("'a\\\r\nb' + c", "' ' + c"),
            ("a ` b /* c */ + 'd'", "a ` b + ' '"),
            ("`${x.replace(/'/g, \"\")}`; f(`y`)", "` `; f(` `)"),
            ("`${/* don't } */ x}`; y", "` `; y"),
            ("`${{ a: `}` }.a}`; y", "` `; y"),
            ("(s) => /[/*`]/.test(s); y", "(s) => / /.test(s); y"),
            (
                "if (a) b(); else /'/.exec(s); y",
                "if (a) b(); else / /.exec(s); y",
            ),
        ] {
            let code = code.replace('\n', " ");
            assert_eq!(blanked(source, Language::TypeScript), code, "{source}");
        }
    }

    #[test]
    fn private_symbols_are_told_apart() {
        let private = |source: &str, language| -> Vec<(String, bool)> {
            let file = parse_file(source, language, true);
            file.symbols
                .iter()
                .map(|s| (s.name.clone(), is_private(s, &file, language)))
                .collect()
        };
        let of = |name: &str, private| (name.to_string(), private);
        assert_eq!(
            private("fn a() {}\npub fn b() {}\n", Language::Rust),
            [of("a", true), of("b", false)]
        );
        let python = "def _a():\n    pass\n\n\nclass B:\n    def __init__(self):\n        pass\n\n    def _c(self):\n        pass\n";
        let mut found = private(python, Language::Python);
        found.sort();
        let expected = [
            of("B", false),
            of("B.__init__", false),
            of("B._c", true),
            of("_a", true),
        ];
        assert_eq!(found, expected);
    }

    #[test]
    fn fallback_shapes_are_recognized() {
        for s in [
            "",
            " . ",
            "no summary available",
            "242 lines of Rust code",
            "2 functions, 1 types, 40 lines",
            "0 lines",
            "3 files",
        ] {
            assert!(is_fallback_summary(s), "{s:?}");
        }
        for s in [
            "JWT auth middleware",
            "tests",
            "defines Claims struct",
            "3 files: a, b",
        ] {
            assert!(!is_fallback_summary(s), "{s:?}");
        }
    }

    #[test]
    fn confident_summary_skips_fallbacks() {
        assert_eq!(
            confident_summary(&json!({"summary": "3 files", "summary_low_confidence": true})),
            None
        );
        assert_eq!(
            confident_summary(
                &json!({"summary": "a. 2 lines of Rust code", "confident_summary": "a"})
            )
            .as_deref(),
            Some("a")
        );
        // A module indexed before the tag: fallback-shaped parts are dropped.
        assert_eq!(
            confident_summary(
                &json!({"summary": "242 lines of Rust code. . Encryption benchmark"})
            )
            .as_deref(),
            Some("Encryption benchmark")
        );
        assert_eq!(
            confident_summary(&json!({"summary": "12 lines of Rust code"})),
            None
        );
    }
}
