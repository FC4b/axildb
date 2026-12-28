//! HTML: the text a browser would show, with its headings and tables.
//!
//! Tolerant like a browser: a tag that never closes, or closes twice, costs
//! nothing but itself.

use super::{tidy, Cells, Collector, Grid, ReadError, Rows, Tall, CELL, COLUMNS};

/// Tags that begin a new line.
const BREAKS: &str =
    "address article aside blockquote body br caption dd details div dl dt fieldset \
    figcaption figure footer form h1 h2 h3 h4 h5 h6 header hr html legend li main menu \
    nav ol option p pre section summary table tbody td tfoot th thead title tr ul";

/// Tags that begin a new paragraph.
const PARAGRAPHS: &str =
    "article aside blockquote dl figure footer form header hr main nav ol p pre section \
    table ul";

/// Elements whose content is for the browser, not for the reader.
const UNSEEN: &[&str] = &[
    "script", "style", "template", "noscript", "svg", "math", "iframe",
];

fn is_one_of(name: &str, tags: &str) -> bool {
    tags.split(' ').any(|tag| tag == name)
}

/// Whether a file with another ending is in truth a web page.
pub(super) fn looks_like(text: &str) -> bool {
    let end = text
        .char_indices()
        .nth(2048)
        .map_or(text.len(), |(at, _)| at);
    let head = text[..end].to_ascii_lowercase();
    head.trim_start().starts_with('<')
        && ["<html", "<!doctype html", "<table", "<body"]
            .iter()
            .any(|t| head.contains(t))
}

/// `bytes` as text, by the encoding the page names if they don't tell.
pub(super) fn decode(bytes: &[u8]) -> Result<String, ReadError> {
    let head = String::from_utf8_lossy(&bytes[..bytes.len().min(2048)]).to_ascii_lowercase();
    let declared = head.find("charset=").and_then(|at| {
        let name = head[at + 8..].trim_start_matches(['"', '\'', ' ']);
        let end = name.find(|c: char| !c.is_ascii_alphanumeric() && !"-_:.".contains(c))?;
        encoding_rs::Encoding::for_label(&name.as_bytes()[..end])
    });
    super::text::decode_as(bytes, declared)
}

pub(super) fn read(html: &str, out: &mut Collector) -> Option<String> {
    let mut page = Page::default();
    let mut tags = Tags {
        html,
        last_end: html.rfind('>').unwrap_or(0),
        wasted: 0,
        never_closed: Vec::new(),
    };
    let mut at = 0;
    while let Some(next) = html[at..].find('<').filter(|_| !out.full()) {
        page.words(&html[at..at + next]);
        at += next;
        if html[at..].starts_with("<!--") {
            // From behind the `<!`: `<!-->` is a whole comment.
            at = html[at + 2..]
                .find("-->")
                .map_or(html.len(), |end| at + 2 + end + 3);
            continue;
        }
        let Some(tag) = tags.parse(at) else {
            // A lone `<`, as in `3 < 4`.
            page.words("<");
            at += 1;
            continue;
        };
        at += tag.length;
        if !tag.closes && UNSEEN.contains(&tag.name.as_str()) {
            if !tag.is_empty {
                at = tags.after_end_of(&tag.name, at);
            }
            continue;
        }
        page.tag(&tag, out);
    }
    if !out.full() {
        page.words(&html[at..]);
    }
    page.end_cell(out);
    page.end_table(out);
    page.end_text(out);
    page.title
}

struct Tag {
    /// In lower case; empty for `<!doctype>` and the like.
    name: String,
    closes: bool,
    /// Whether it ends itself: `<svg/>`.
    is_empty: bool,
    /// Columns and rows a cell covers.
    columns: u32,
    rows: u32,
    /// Bytes up to and with the `>`.
    length: usize,
}

/// Finds the tags of a page, in time that grows with its length also where a
/// page is broken: what was once looked for to the end in vain is not looked
/// for again.
struct Tags<'a> {
    html: &'a str,
    /// Where the last `>` is.
    last_end: usize,
    /// Bytes read for a quote that never closed.
    wasted: usize,
    /// Tags that have no end tag from here on.
    never_closed: Vec<String>,
}

impl Tags<'_> {
    /// The tag that begins with the `<` at `at`.
    fn parse(&mut self, at: usize) -> Option<Tag> {
        let text = &self.html[at..];
        let closes = text[1..].starts_with('/');
        let from = 1 + closes as usize;
        let first = text[from..].chars().next()?;
        if (!first.is_ascii_alphabetic() && !matches!(first, '!' | '?')) || at > self.last_end {
            return None;
        }
        let end = self.end_of_tag(text)?;
        let inside = &text[from.min(end)..end];
        let name_end = inside
            .find(|c: char| !c.is_ascii_alphanumeric())
            .unwrap_or(inside.len());
        let name = inside[..name_end].to_ascii_lowercase();
        let (mut columns, mut rows) = (1, 1);
        if matches!(name.as_str(), "td" | "th") && !closes {
            for (name, value) in attributes(&inside[name_end..]) {
                let digits = value.bytes().take_while(u8::is_ascii_digit).count();
                let count = value[..digits].parse().unwrap_or(1);
                if name.eq_ignore_ascii_case("colspan") {
                    columns = count.clamp(1, 1000);
                } else if name.eq_ignore_ascii_case("rowspan") {
                    rows = count.clamp(1, 65_534);
                }
            }
        }
        Some(Tag {
            name,
            closes,
            is_empty: inside.ends_with('/'),
            columns,
            rows,
            length: end + 1,
        })
    }

    /// Where the `>` is that ends the tag `text` begins with: not one in a
    /// quoted value, unless that quote never closes and would take the whole
    /// page with it.
    fn end_of_tag(&mut self, text: &str) -> Option<usize> {
        if self.wasted < 1 << 24 {
            let mut quote = None;
            for (at, b) in text.bytes().enumerate() {
                match (quote, b) {
                    (Some(q), _) if b == q => quote = None,
                    (None, b'"' | b'\'') => quote = Some(b),
                    (None, b'>') => return Some(at),
                    _ => {}
                }
            }
            self.wasted += text.len();
        }
        text.find('>')
    }

    /// Behind the next end tag of `name`; at `at` if there is none, as then
    /// what follows is more likely the page than a script.
    fn after_end_of(&mut self, name: &str, at: usize) -> usize {
        if self.never_closed.iter().any(|n| n == name) {
            return at;
        }
        let bytes = self.html.as_bytes();
        let mut from = at;
        while let Some(next) = self.html[from..].find("</") {
            let start = from + next;
            let end = start + 2 + name.len();
            let is_it = bytes
                .get(start + 2..end)
                .is_some_and(|n| n.eq_ignore_ascii_case(name.as_bytes()))
                && !bytes.get(end).is_some_and(u8::is_ascii_alphanumeric);
            if is_it {
                return self.html[end..]
                    .find('>')
                    .map_or(self.html.len(), |n| end + n + 1);
            }
            from = start + 2;
        }
        self.never_closed.push(name.to_owned());
        at
    }
}

/// The attributes of a tag with their values, empty where there is none.
fn attributes(mut text: &str) -> impl Iterator<Item = (&str, &str)> {
    std::iter::from_fn(move || {
        text = text.trim_start_matches(|c: char| c.is_whitespace() || c == '/');
        // A `=` in front belongs to the name, and there is always one.
        let first = text.chars().next()?.len_utf8();
        let end = text[first..]
            .find(|c: char| c.is_whitespace() || matches!(c, '=' | '/'))
            .map_or(text.len(), |n| first + n);
        let name = &text[..end];
        text = text[end..].trim_start();
        let Some(value) = text.strip_prefix('=').map(str::trim_start) else {
            return Some((name, ""));
        };
        let quote = value.chars().next().filter(|c| matches!(c, '"' | '\''));
        let (value, rest) = match quote {
            Some(quote) => value[1..].split_once(quote).unwrap_or((&value[1..], "")),
            None => value.split_at(value.find(char::is_whitespace).unwrap_or(value.len())),
        };
        text = rest;
        Some((name, value.trim()))
    })
}

/// What has been read of a page and isn't handed on yet.
#[derive(Default)]
struct Page {
    title: Option<String>,
    /// The paragraph, heading or cell being read.
    text: String,
    /// Whether blanks and line ends are kept as they are.
    pre: bool,
    /// The level of the heading being read.
    heading: Option<u8>,
    /// Rows of the innermost table being read, those with text in them.
    table: Option<Vec<(u32, Cells)>>,
    /// Bytes `table` will take.
    size: usize,
    grid: Grid,
    /// The column of the cell being read, and over how many rows it goes.
    cell: Option<(u32, u32)>,
    /// The cells of `table` that go over several.
    tall: Vec<Tall>,
}

impl Page {
    fn words(&mut self, raw: &str) {
        let text = unescape(raw);
        if self.pre {
            self.text.push_str(&text);
            return;
        }
        for (at, word) in text.split(char::is_whitespace).enumerate() {
            if at > 0 && !self.text.is_empty() && !self.text.ends_with([' ', '\n']) {
                self.text.push(' ');
            }
            self.text.push_str(word);
        }
    }

    fn new_line(&mut self) {
        self.text.truncate(self.text.trim_end_matches(' ').len());
        if !self.text.is_empty() && !self.text.ends_with('\n') {
            self.text.push('\n');
        }
    }

    fn tag(&mut self, tag: &Tag, out: &mut Collector) {
        let name = tag.name.as_str();
        // `<h1/>` has nothing in it: what follows stands outside.
        let opens = !tag.closes && !tag.is_empty;
        if let Some(level) = name.strip_prefix('h').and_then(|n| n.parse::<u8>().ok()) {
            if (1..=6).contains(&level) && self.cell.is_none() {
                self.end_text(out);
                self.heading = opens.then_some(level);
                return;
            }
        }
        match (name, tag.closes) {
            ("title", false) => self.end_text(out),
            ("title", true) => {
                let title = std::mem::take(&mut self.text);
                self.title.get_or_insert(title);
            }
            ("table", false) if opens => {
                // A table with a table in it is there for the layout: what
                // was read of it is text.
                self.end_cell(out);
                self.flatten_table(out);
                self.end_text(out);
                self.table = Some(Vec::new());
                self.grid = Grid::default();
            }
            ("table", true) => {
                self.end_cell(out);
                self.end_table(out);
                self.end_text(out);
            }
            ("tr", _) if self.table.is_some() => {
                self.end_cell(out);
                if !tag.closes {
                    self.grid.next_row();
                }
            }
            ("td" | "th", _) if self.table.is_some() => {
                self.end_cell(out);
                if !tag.closes {
                    // The caption, which stands in no cell.
                    self.end_text(out);
                    self.grid.row = self.grid.row.max(1);
                    let column = self.grid.place(tag.columns, tag.rows);
                    self.cell = opens.then_some((column, tag.rows));
                }
            }
            ("pre", _) => {
                self.break_text(out);
                self.pre = opens;
            }
            ("li", false) => {
                self.new_line();
                self.text.push_str("- ");
            }
            _ if self.cell.is_none() && is_one_of(name, PARAGRAPHS) => self.break_text(out),
            _ if is_one_of(name, BREAKS) => self.new_line(),
            _ => {}
        }
    }

    /// Begin a new paragraph, which in a cell is only a new line.
    fn break_text(&mut self, out: &mut Collector) {
        match self.cell {
            Some(_) => self.new_line(),
            None => self.end_text(out),
        }
    }

    fn end_text(&mut self, out: &mut Collector) {
        let text = std::mem::take(&mut self.text);
        match self.heading.take() {
            Some(level) => out.heading(None, level, &text),
            None => out.text(None, &text),
        }
    }

    fn end_cell(&mut self, out: &mut Collector) {
        let (Some((column, high)), Some(rows)) = (self.cell.take(), &mut self.table) else {
            return;
        };
        let text = tidy(&std::mem::take(&mut self.text));
        if text.is_empty() {
            return;
        }
        if column > COLUMNS {
            return out.note_far_cell();
        }
        self.size += text.len() + CELL;
        if high > 1 {
            let first = self.grid.row;
            let last = first.saturating_add(high - 1);
            self.tall.push(Tall {
                column,
                first,
                last,
            });
        }
        match rows.last_mut().filter(|(row, _)| *row == self.grid.row) {
            Some((_, cells)) => cells.push((column, text.into())),
            None => rows.push((self.grid.row, vec![(column, text.into())])),
        }
        if self.size > out.left {
            // Hand on what there is room for; for the last row there is none.
            self.end_table(out);
        }
    }

    fn end_table(&mut self, out: &mut Collector) {
        if let Some(rows) = self.table.take() {
            self.end_text(out);
            let mut kept = Rows::new();
            for (number, cells) in rows {
                if !out.row(&mut kept, number, cells) {
                    break;
                }
            }
            out.table(None, kept, std::mem::take(&mut self.tall));
        }
        self.tall.clear();
        self.size = 0;
    }

    fn flatten_table(&mut self, out: &mut Collector) {
        for (_, cells) in self.table.take().into_iter().flatten() {
            cells
                .iter()
                .for_each(|(_, cell)| out.text(None, &cell.text));
        }
        self.tall.clear();
        self.size = 0;
    }
}

/// `text` with its character references (`&amp;`, `&#3588;`) as characters.
fn unescape(text: &str) -> std::borrow::Cow<'_, str> {
    if !text.contains('&') {
        return text.into();
    }
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(at) = rest.find('&') {
        out.push_str(&rest[..at]);
        rest = &rest[at..];
        // The longest name has 31 letters.
        let end = rest.bytes().take(40).position(|b| b == b';');
        match end.and_then(|end| Some((end, htmlescape::decode_html(&rest[..=end]).ok()?))) {
            Some((end, decoded)) => {
                out.push_str(&decoded);
                rest = &rest[end + 1..];
            }
            None => {
                out.push('&');
                rest = &rest[1..];
            }
        }
    }
    out.push_str(rest);
    out.into()
}

#[cfg(test)]
mod tests {
    use super::super::{Content, Limits};
    use super::*;

    /// The page as lines: `# heading`, text, and `a | b` for a row.
    fn page(html: &str) -> (Option<String>, Vec<String>) {
        let mut out = Collector::new(&Limits::default());
        let title = read(html, &mut out);
        assert!(out.warnings.is_empty());
        let mut lines = Vec::new();
        for block in out.blocks {
            match block.content {
                Content::Heading { level, text } => {
                    lines.push(format!("{} {text}", "#".repeat(level.into())))
                }
                Content::Text(text) => lines.push(text),
                Content::Table(table) => {
                    lines.extend(table.rows.into_iter().map(|row| row.cells.join(" | ")))
                }
            }
        }
        (title, lines)
    }

    #[test]
    fn a_page_reads_as_a_browser_shows_it() {
        let (title, lines) = page(
            "<!DOCTYPE html><html><head><title>Ferry &amp; port</title>\
             <style>p > b { color: red }</style><script>if (a < b) { x('<p>no</p>') }</script>\
             </head><body><!-- <p>old</p> --><h1>Ferry\n <i>times</i></h1>\
             <p>First boat at&nbsp;6:40,<br>last at 22:10. 3 < 4 &eacute;&#3588;&bogus; R&D</p>\
             <ul><li>Bikes free<li>Dogs 2 &euro;</ul>\
             <pre>a\n  b</pre><H2 class='x>y'>Fees</H2></body></html>",
        );
        assert_eq!(title.as_deref(), Some("Ferry & port"));
        assert_eq!(
            lines,
            [
                "# Ferry times",
                "First boat at 6:40,\nlast at 22:10. 3 < 4 éค&bogus; R&D",
                "- Bikes free\n- Dogs 2 €",
                "a\n  b",
                "## Fees"
            ]
        );
    }

    #[test]
    fn tables_keep_their_columns() {
        let (_, lines) = page(
            "before<table><caption>Fees 2026</caption><thead><tr><th>Berth<th colspan=\"2\">Fee\
             </thead><tr><td>B1</td><td></td><td><p>1,250</p><p>net</p></td></tr>\
             <tr><td>B2<td>980</table>after",
        );
        assert_eq!(
            lines,
            [
                "before",
                "Fees 2026",
                "Berth | Fee",
                "B1 |  | 1,250 net",
                "B2 | 980",
                "after"
            ]
        );
    }

    #[test]
    fn a_table_for_the_layout_is_text() {
        let (_, lines) = page(
            "<table><tr><td>Menu</td><td>News<table><tr><td>a</td><td>b</td></tr></table>\
             tail</td></tr></table>end",
        );
        assert_eq!(lines, ["Menu", "News", "a | b", "tail", "end"]);
    }

    #[test]
    fn broken_pages_lose_nothing() {
        assert_eq!(page("<p>one<p title=\"x>two").1, ["one", "two"]);
        assert_eq!(page("<script>").1, Vec::<String>::new());
        assert_eq!(
            page("a <svg/> b <svg><title>c</title></svg> d").1,
            ["a b d"]
        );
        assert_eq!(
            page("a <script src='x'/> b <SCRIPT>c</Script > d").1,
            ["a b d"]
        );
        assert_eq!(page("a <!--> b <!-- c --> d").1, ["a b d"]);
        assert_eq!(page("<td>loose</td> cell").1, ["loose\ncell"]);
        assert_eq!(page("</table></tr><").1, ["<"]);
        assert_eq!(page("<h1/>a<pre/>  b  c").1, ["a", "b c"]);
        assert_eq!(page("<table/>a<td>b").1, ["a\nb"]);
        assert_eq!(
            page("<table><tr><td/><td>b</td></tr></table>").1,
            page("<table><tr><td></td><td>b</td></tr></table>").1
        );
    }

    #[test]
    fn a_cell_over_several_rows_keeps_the_columns() {
        let (_, lines) = page(
            "<table><tr><td rowspan=2>North<td>Q1<td>100<tr><td>Q2<td>200\
             <tr><td>South<td>Q1<td>90</table>",
        );
        assert_eq!(
            lines,
            ["North | Q1 | 100", " | Q2 | 200", "South | Q1 | 90"]
        );
    }

    #[test]
    fn only_the_spans_of_a_cell_move_the_next() {
        let columns = |cell: &str| {
            let html = format!("<table><tr>{cell}A</td><td>B<tr><td>C</table>");
            page(&html).1
        };
        for cell in [
            "<td>",
            "<td data-colspan=\"5\">",
            "<td title=\"see rowspan=4\" class='colspan=3'>",
            "<td =colspan=2>",
            "<td rowspan='x' colspan=\"\">",
        ] {
            assert_eq!(columns(cell), ["A | B", "C"], "{cell}");
        }
        for cell in [
            "<td class=\"colspan-3\" colspan=\"2\">",
            "<td COLSPAN = 2>",
            "<td nowrap colspan='2'>",
        ] {
            assert_eq!(columns(cell), ["A |  | B", "C"], "{cell}");
        }
    }

    #[test]
    fn hostile_pages_are_read_in_one_go() {
        let begun = std::time::Instant::now();
        let n = 200_000;
        for (start, part, end) in [
            ("<script>", "<a", ""),
            ("<script>", "<a", ">"),
            ("<script>", "<a '\">", ""),
            ("<script>", "<a \"'>x", "'"),
            ("<script>", "<script>", ""),
            ("<script>", "</a", ""),
            ("<script>", "<!--", ""),
            ("<table>", "<tr><td rowspan=65534 colspan=999>", ""),
            ("<table>", "<td rowspan=65534 colspan=999>", ""),
            ("", "<table><tr><td>", ""),
        ] {
            let html = format!("{start}{}{end}", part.repeat(n));
            read(&html, &mut Collector::new(&Limits::default()));
        }
        let wide = "<td rowspan=65534 colspan=1000>".repeat(17);
        let html = format!("<table><tr>{wide}{}", "<tr><td>x".repeat(n));
        read(&html, &mut Collector::new(&Limits::default()));
        let taken = begun.elapsed();
        assert!(taken.as_secs() < 30, "{taken:?}");
    }

    #[test]
    fn a_long_table_keeps_its_beginning() {
        let html = format!("<table>{}</table><p>end", "<tr><td>a<td>b".repeat(1000));
        let mut out = Collector::new(&Limits {
            text_bytes: 1000,
            ..Limits::default()
        });
        read(&html, &mut out);
        assert_eq!((out.blocks.len(), out.warnings.len()), (1, 1));
        let Content::Table(table) = &out.blocks[0].content else {
            panic!("{:?}", out.blocks);
        };
        assert_eq!(table.rows.len(), 1000 / (2 * CELL + 2));
    }

    #[test]
    fn a_table_costs_what_is_kept_of_it() {
        let read_within = |html: &str, text_bytes| {
            let mut out = Collector::new(&Limits {
                text_bytes,
                ..Limits::default()
            });
            read(html, &mut out);
            (out.blocks.len(), out.warnings)
        };
        let small = "<table><tr><td> a </td><td> b </td></tr></table>";
        assert_eq!(read_within(small, 2 * CELL + 2), (1, vec![]));
        assert_eq!(read_within(small, 2 * CELL + 1).1.len(), 1);
        let blanks = " ".repeat(5000);
        let wide = "<td colspan=1000></td>".repeat(17);
        let html = format!("<table><tr><td><pre>{blanks}a</pre><tr>{wide}<td>{blanks}far{small}");
        let (blocks, warnings) = read_within(&html, 1000);
        assert_eq!((blocks, warnings.len()), (2, 1), "{warnings:?}");
    }

    #[test]
    fn the_declared_encoding_counts() {
        let html = "<html><head><meta charset=\"windows-1251\"></head><p>Порт</p></html>";
        let (bytes, ..) = encoding_rs::WINDOWS_1251.encode(html);
        assert_eq!(decode(&bytes).unwrap(), html);
        assert!(looks_like("\n<!DOCTYPE HTML PUBLIC"));
        assert!(!looks_like("a;b\n<table>;1"));
    }
}
