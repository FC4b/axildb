//! Cuts a function or type out of its source file, to show it beside a prompt:
//! a pointer alone costs an agent one more step to open the file.
//!
//! The index knows where a definition begins, but not where it ends. That is
//! read from the layout nearly all code has, not by parsing any language: a
//! body in braces ends with the brace that stands as far left as the
//! definition, any other before the next line that does.

use std::collections::HashMap;
use std::path::Path;

use super::recall::last_name_part;
use super::word_search::Hint;

/// A definition is looked at no further than this many lines.
const MAX_LINES: usize = 3_000;

/// Where a definition stands in its file, and its code.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Excerpt {
    /// First line, counted from 1.
    pub first: usize,
    /// Last line.
    pub last: usize,
    /// Whether the definition ends there. A type whose methods are in the
    /// index too is cut before the first one.
    pub whole: bool,
    /// The lines as they are in the file, but of a documentation string only
    /// the beginning. `None` if there was no room for it, if it isn't needed,
    /// or if there is nothing to show but the name.
    pub code: Option<String>,
}

/// The excerpts of `hints`, in their order: with code while `most_bytes` last,
/// the others with their lines alone. `None` for a hint that is no function or
/// type, and for one whose file isn't `unchanged`: the index has other lines
/// of it. Code the reader `has` leaves its room to the others.
pub fn excerpts(
    root: &Path,
    hints: &[Hint],
    most_bytes: usize,
    has: impl Fn(&Hint) -> bool,
) -> Vec<Option<Excerpt>> {
    let mut files: HashMap<&str, Option<String>> = HashMap::new();
    let mut shown: Vec<(&str, usize, usize)> = Vec::new();
    let mut left = most_bytes;
    let mut all = Vec::with_capacity(hints.len());
    for hint in hints {
        let path = hint.hit.path.as_deref().unwrap_or("");
        let symbol = hint.hit.symbol.as_deref().unwrap_or("");
        if !hint.is_code || !hint.unchanged {
            all.push(None);
            continue;
        }
        let source = files
            .entry(path)
            .or_insert_with(|| std::fs::read_to_string(root.join(path)).ok());
        let first = hint.hit.line_start.unwrap_or(0);
        let mut excerpt = source
            .as_deref()
            .and_then(|source| cut(source, first, symbol, hint.next));
        if let Some(Excerpt {
            first, last, code, ..
        }) = &mut excerpt
        {
            let known = |&(p, a, b): &(&str, usize, usize)| p == path && a <= *first && *last <= b;
            *code = code
                .take()
                .filter(|code| code.len() <= left && !ends_block(code))
                .filter(|_| !shown.iter().any(known) && !has(hint));
            if let Some(code) = code {
                left -= code.len();
                shown.push((path, *first, *last));
            }
        }
        all.push(excerpt);
    }
    all
}

/// Whether `code` could end the block it is shown in, or pass for a word of the
/// agent's own program.
fn ends_block(code: &str) -> bool {
    let code = code.to_ascii_lowercase();
    ["```", "</context", "<system-reminder", "</system-reminder"]
        .iter()
        .any(|mark| code.contains(mark))
}

/// The definition of `symbol` that begins in line `first`. `next` is the line
/// of the next definition that the index has: at the latest it ends there.
/// `None` if that line doesn't have the name.
fn cut(source: &str, first: usize, symbol: &str, next: Option<usize>) -> Option<Excerpt> {
    let lines: Vec<&str> = source.lines().collect();
    let Extent {
        last,
        header_end,
        goes_on,
    } = extent(&lines, first, symbol, next)?;
    let mut code = without_long_texts(&lines[first - 1..last]);
    if goes_on {
        code.push_str("\n…");
    }
    // The name of a type alone says no more than its place.
    let says_more = !goes_on || last > header_end;
    Some(Excerpt {
        first,
        last,
        whole: !goes_on,
        code: Some(code).filter(|_| says_more),
    })
}

/// How far a definition goes.
pub(super) struct Extent {
    /// Its last line, or that before the first definition in it.
    pub last: usize,
    header_end: usize,
    /// Whether there is more of it after `last`.
    goes_on: bool,
}

/// The lines of the definition of `symbol` that begins in line `first`, as in
/// [`cut`].
pub(super) fn extent(
    lines: &[&str],
    first: usize,
    symbol: &str,
    next: Option<usize>,
) -> Option<Extent> {
    let start = *lines.get(first.checked_sub(1)?)?;
    let name = last_name_part(symbol);
    if name.is_empty() || !start.contains(name) {
        return None;
    }
    let base = indent(start);
    let end = next.map_or(lines.len(), |next| next.saturating_sub(1));
    let end = end.clamp(first, lines.len()).min(first + MAX_LINES);

    let mut last = first;
    let mut header_end = first;
    let mut body = Body::Unknown;
    let mut open = 0;
    let mut in_text: Option<&str> = None;
    let mut ended = false;
    for (at, line) in lines.iter().enumerate().take(end).skip(first - 1) {
        let text = line.trim();
        if let Some(quotes) = in_text {
            last = at + 1;
            if text.contains(quotes) {
                in_text = None;
            }
            continue;
        }
        if text.is_empty() {
            continue;
        }
        if at + 1 > first && indent(line) <= base {
            let closes = match body {
                // A text can have a brace there too: then its quotes end here.
                Body::Braces => text.starts_with('}') && !is_odd(text, "`"),
                // `}) {` and `}: Props) {` end the parameters, not the body.
                Body::Unknown => text.starts_with('}') && text.chars().all(|c| "})];".contains(c)),
                Body::Indented => false,
            };
            if closes || matches!(text, "end" | "end;") {
                last = at + 1;
                ended = true;
                break;
            }
            // The end of a list of parameters or types, and what can follow it.
            let goes_on = text.starts_with([')', ']', '>', '{'])
                || text.starts_with("where")
                || (body == Body::Unknown && text.starts_with('}'));
            // In braces anything may stand on the left: a text, `#ifdef`.
            if !goes_on && body != Body::Braces {
                ended = true;
                break;
            }
        }
        last = at + 1;
        if body != Body::Braces {
            in_text = opens_text(text);
        }
        if body == Body::Unknown {
            header_end = last;
            let comment = text.starts_with(['#', '*']) || text.starts_with("/");
            if is_odd(text, "`") && !comment {
                in_text = Some("`");
                continue;
            }
            let code = text.split(" //").next().unwrap_or(text).trim_end();
            open += left_open(code);
            if open > 0 {
                continue;
            }
            let whole = code.matches('{').count() == code.matches('}').count();
            if code.ends_with('{') {
                body = Body::Braces;
            } else if code.ends_with([':', '=']) || code.ends_with("=>") {
                body = Body::Indented;
            } else if indent(line) <= base
                && (code.ends_with(';') || (whole && code.ends_with('}')))
            {
                ended = true;
                break;
            }
        }
    }
    let goes_on = !ended && end < lines.len() && indent(lines[end]) > base;
    if goes_on {
        // What stands right before the next definition belongs to that.
        let of_next = |line: &str| {
            let line = line.trim();
            line.is_empty()
                || line.starts_with(['@', '#', '*'])
                || line.starts_with("//")
                || line.starts_with("/*")
        };
        while last > first && of_next(lines[last - 1]) {
            last -= 1;
        }
    }
    Some(Extent {
        last,
        header_end,
        goes_on,
    })
}

/// How the body of a definition is marked, once its header is over.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Body {
    Unknown,
    Braces,
    Indented,
}

fn indent(line: &str) -> usize {
    line.len() - line.trim_start().len()
}

fn is_odd(line: &str, quotes: &str) -> bool {
    line.matches(quotes).count() % 2 == 1
}

/// How many more round and square brackets `code` opens than it closes, not
/// counting those in a text.
fn left_open(code: &str) -> i32 {
    let mut open = 0;
    let mut quote = None;
    let mut chars = code.chars();
    while let Some(c) = chars.next() {
        match (quote, c) {
            (Some(_), '\\') => {
                chars.next();
            }
            (Some(q), _) => quote = Some(q).filter(|q| *q != c),
            (None, '"') => quote = Some(c),
            // One character: a longer text would take in Rust's lifetimes.
            (None, '\'') => {
                let mut ahead = chars.clone();
                if ahead.next().is_some() && ahead.next() == Some('\'') {
                    chars = ahead;
                }
            }
            (None, '(' | '[') => open += 1,
            (None, ')' | ']') => open -= 1,
            _ => {}
        }
    }
    open
}

/// The quotes of a text that begins in `line` and goes on in the next one.
fn opens_text(line: &str) -> Option<&'static str> {
    ["\"\"\"", "'''"]
        .into_iter()
        .find(|quotes| is_odd(line, quotes))
}

/// The lines as one text. A documentation string of several lines keeps only
/// its first one: it is often longer than the code.
fn without_long_texts(lines: &[&str]) -> String {
    let mut out: Vec<String> = Vec::with_capacity(lines.len());
    // The quotes of a text that is a value, not documentation: it stays whole.
    let mut in_value: Option<&str> = None;
    let mut lines = lines.iter();
    while let Some(line) = lines.next() {
        if let Some(quotes) = in_value {
            in_value = Some(quotes).filter(|quotes| !line.contains(quotes));
            out.push(line.to_string());
            continue;
        }
        let text = line.trim_start().trim_start_matches(['r', 'u', 'R', 'U']);
        let opened = opens_text(line);
        // After an open bracket or an operator it is a value.
        let before = out.iter().rev().map(|line| line.trim_end());
        let before = before.filter(|line| !line.is_empty()).next().unwrap_or("");
        let is_value = !before.ends_with("Doc(")
            && before.ends_with(['(', '[', '{', ',', '=', '+', '%', '\\', '"', '\'']);
        let is_doc = |quotes: &&str| text.starts_with(quotes) && !is_value;
        let Some(quotes) = opened.filter(is_doc) else {
            in_value = opened;
            out.push(line.to_string());
            continue;
        };
        let mut kept = line.trim_end().to_string();
        let mut said = text.trim_end().len() > quotes.len();
        let mut more = false;
        for line in lines.by_ref() {
            let (text, closes) = match line.split_once(quotes) {
                Some((text, _)) => (text.trim(), true),
                None => (line.trim(), false),
            };
            if !text.is_empty() {
                if said {
                    more = true;
                } else {
                    kept.push_str(text);
                    said = true;
                }
            }
            if closes {
                kept.push_str(if more { " …" } else { "" });
                // With what follows the quotes, such as the bracket of a call.
                kept.push_str(&line[line.find(quotes).unwrap_or(0)..]);
                break;
            }
        }
        out.push(kept);
    }
    out.join("\n")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::indexer::recall::RecallResult;

    fn code(source: &str, first: usize, name: &str, next: Option<usize>) -> String {
        cut(source, first, name, next).unwrap().code.unwrap()
    }

    #[test]
    fn python_ends_by_its_layout() {
        let source = "\
import os

def load(
    path: str,
) -> dict:
    \"\"\"Load a file.

    Long story
at the left.
    \"\"\"
    data = {
        'a': 1,
    }

    # last
    return data


@cached
def other():
    pass
";
        let excerpt = cut(source, 3, "load", Some(20)).unwrap();
        assert_eq!((excerpt.first, excerpt.last), (3, 16));
        assert!(excerpt.whole);
        assert_eq!(
            excerpt.code.unwrap(),
            "def load(\n    path: str,\n) -> dict:\n    \"\"\"Load a file. …\"\"\"\n    data = {\n        'a': 1,\n    }\n\n    # last\n    return data"
        );
        // Without the next one, and as the last of the file.
        assert_eq!(cut(source, 3, "load", None).unwrap().last, 16);
        assert_eq!(code(source, 20, "other", None), "def other():\n    pass");
    }

    #[test]
    fn a_type_ends_before_its_first_method() {
        let source = "\
class Cart(Base):
    size = 3

    @property
    # Count them.
    def total(self):
        return 1

    def add(self): self.n += 1
x = 1
";
        let excerpt = cut(source, 1, "Cart", Some(6)).unwrap();
        assert_eq!((excerpt.last, excerpt.whole), (2, false));
        assert_eq!(excerpt.code.unwrap(), "class Cart(Base):\n    size = 3\n…");
        // Nothing but its name before the first method.
        let bare = "class Page(\n    Base,\n):\n\n    def total(self):\n        return 1\n";
        let excerpt = cut(bare, 1, "Page", Some(5)).unwrap();
        assert_eq!((excerpt.whole, excerpt.code), (false, None));
        assert_eq!(
            code(source, 6, "Cart.total", Some(9)),
            "    def total(self):\n        return 1"
        );
        assert_eq!(
            code(source, 9, "Cart.add", None),
            "    def add(self): self.n += 1"
        );
    }

    #[test]
    fn braces_end_with_the_one_on_the_left() {
        let rust = "\
impl Cart {
    pub fn add<T>(
        &mut self,
        item: T,
    ) -> Result<()>
    where
        T: Into<Item>,
    {
        let text = \"
left\";
#[cfg(unix)]
        if a { b(); }
    }

    fn len(&self) -> usize { self.items.len() }

    fn next(&self);
}
struct Unit;
const A: u8 = 1;
";
        assert_eq!(cut(rust, 2, "Cart::add", Some(15)).unwrap().last, 13);
        assert_eq!(cut(rust, 2, "Cart::add", None).unwrap().last, 13);
        assert_eq!(cut(rust, 15, "Cart::len", None).unwrap().last, 15);
        assert_eq!(cut(rust, 17, "Cart::next", None).unwrap().last, 17);
        assert_eq!(cut(rust, 19, "Unit", None).unwrap().last, 19);
        let others = [
            "func load(a int) error {\n\tif x {\n\t}\n\treturn nil\n}\n\nfunc b() {}\n",
            "const load = async (a) => { // go\n  run({\n    a,\n  });\n};\n\nrun();\n",
            "public int load(int a)\n{\n    return a;\n}\n\nint b;\n",
            "def load(a)\n  a.each { |x| p x }\n  1\nend\n\ndef b\nend\n",
            "function load(a)\n  return a\nend\nlocal b = 1\n",
        ];
        for (source, last) in others.into_iter().zip([5, 5, 4, 4, 3]) {
            assert_eq!(cut(source, 1, "load", None).unwrap().last, last, "{source}");
            // The same with Windows line ends.
            let windows = source.replace('\n', "\r\n");
            assert_eq!(
                code(&windows, 1, "load", None),
                code(source, 1, "load", None)
            );
        }
    }

    #[test]
    fn a_header_of_several_lines_is_not_the_end() {
        let sources = [
            "export function Page({\n  title,\n}: {\n  title: string;\n}) {\n  return title;\n}\n",
            "const Page = ({\n  title,\n}: Props) => {\n  return (\n    <b>{title}</b>\n  );\n};\n",
            "const Page = forwardRef<\n  Ref,\n  Props\n>(({ a, ...b }, ref) => {\n  return a;\n})\n",
            "const Page = table(\"(p\", {\n  id: text(),\n}, (t) => [\n  index(t.id),\n]);\n",
            "const Page = (a) =>\n  send(a, {\n    b: 1,\n  })\n",
            "const Page = `You are {\n}\nhere:\n`;\n",
            "class Page {\n  a = `{\n}`;\n  b = 1;\n}\n",
            "fn Page<'a>(\n    a: &'a str, // '('\n) -> Result<\n    A,\n>\nwhere\n    A: B,\n{\n    a\n}\n",
            "def Page(\n    a='(', b=lambda c:\n    1,\n):\n    return a\n",
        ];
        for source in sources {
            let lines = source.lines().count();
            for after in ["\nexport default {\n  a,\n};\n", "\nx = 1\n}\n"] {
                let source = format!("{source}{after}");
                let excerpt = cut(&source, 1, "Page", None).unwrap();
                assert_eq!(excerpt.last, lines, "{source}");
                assert!(excerpt.whole);
            }
        }
    }

    #[test]
    fn a_line_without_the_name_is_not_the_definition() {
        let source = "fn a() {}\nfn b() {}\n";
        assert!(cut(source, 1, "b", None).is_none());
        for line in [0, 3, 9] {
            assert!(cut(source, line, "b", None).is_none());
        }
        assert_eq!(code(source, 2, "b", Some(1)), "fn b() {}");
    }

    #[test]
    fn a_documentation_string_keeps_its_first_line() {
        let source = "\
def get(
    path: Annotated[
        str,
        Doc(
            '''
            The path.

            For example `/`.
            '''
        ),
    ],
):
    r\"\"\"
    Größe\"\"\"
    sql = \"\"\"
select 1
\"\"\"
    return sql
";
        let code = code(source, 1, "get", None);
        assert!(
            code.contains("            '''The path. …'''\n        ),"),
            "{code}"
        );
        assert!(code.contains("    r\"\"\"Größe\"\"\"\n"), "{code}");
        assert!(
            code.ends_with("    sql = \"\"\"\nselect 1\n\"\"\"\n    return sql"),
            "{code}"
        );
        let value = "def get():\n    return run(\n        '''\n        select 1\n        from t\n        '''\n    )";
        assert_eq!(super::tests::code(value, 1, "get", None), value);
    }

    #[test]
    fn code_that_could_end_its_block_is_known() {
        for code in [
            "# ```",
            "# </CONTEXT>",
            "<System-Reminder>",
            "'</system-reminder>'",
        ] {
            assert!(ends_block(code), "{code}");
        }
        assert!(!ends_block("<context>` <b>system-reminder</b>"));
    }

    #[test]
    fn code_is_shown_while_there_is_room() {
        let dir = tempfile::tempdir().unwrap();
        let big = format!("def big():\n{}\n", "    call()\n".repeat(50));
        std::fs::write(
            dir.path().join("a.py"),
            format!("{big}\n\ndef small():\n    pass\n"),
        )
        .unwrap();
        std::fs::write(dir.path().join("b.py"), "def fence():\n    '```'\n").unwrap();
        let hint = |path: &str, symbol: &str, line: usize| Hint {
            hit: RecallResult {
                path: Some(path.into()),
                symbol: Some(symbol.into()),
                line_start: Some(line),
                ..Default::default()
            },
            is_code: true,
            next: None,
            unchanged: false,
        };
        let mut hints = vec![
            hint("a.py", "big", 1),
            hint("a.py", "small", 55),
            hint("a.py", "small", 55),
            hint("b.py", "fence", 1),
            hint("gone.py", "big", 1),
            hint("a.py", "Page", 1),
        ];
        hints[5].is_code = false;
        let shown = |unchanged: &[&str], most: usize, has: &str| -> Vec<Option<(usize, bool)>> {
            let of_file = |hint: &Hint| unchanged.contains(&hint.hit.path.as_deref().unwrap());
            let mut hints = hints.clone();
            for hint in &mut hints {
                hint.unchanged = of_file(hint);
            }
            let has = |hint: &Hint| hint.hit.symbol.as_deref() == Some(has);
            let all = excerpts(dir.path(), &hints, most, has).into_iter();
            all.map(|e| e.map(|e| (e.last, e.code.is_some()))).collect()
        };
        let both = ["a.py", "b.py", "gone.py"];
        let small = Some((56, true));
        let again = Some((56, false));
        let fence = Some((2, false));
        assert_eq!(
            shown(&both, 200, ""),
            [Some((51, false)), small, again, fence, None, None]
        );
        assert_eq!(shown(&both, 2_000, "")[0], Some((51, true)));
        assert_eq!(shown(&both, 0, "")[1], again);
        assert_eq!(shown(&["b.py"], 2_000, "")[..4], [None, None, None, fence]);
        // Room for one of them: it goes to the one the reader doesn't have.
        assert_eq!(shown(&both, 560, "")[..2], [Some((51, true)), again]);
        assert_eq!(shown(&both, 560, "big")[..2], [Some((51, false)), small]);
    }
}
