//! Cuts a document into passages: pieces large enough to be understood alone
//! and small enough to be found by one question.
//!
//! A passage is never of two pages, slides or sheets. It ends where the text
//! does, at a paragraph, a line or a sentence, and in a table between rows; a
//! table that goes on in the next passage begins there with its header again.

use serde::{Deserialize, Serialize};

use super::{Content, Document, FileKind, Place, Row, Table};

/// The most bytes of text in a passage, beside a repeated table header.
const SIZE: usize = 1500;

/// A heading begins a new passage once there is this much before it. Shorter
/// sections stay together: alone, a line or two would say too little.
const SECTION: usize = 400;

/// The longest table header that is repeated.
const HEADER: usize = 400;

/// Rows among which the header of a table is looked for.
const HEADER_ROWS: usize = 10;

/// A piece of a document.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Passage {
    /// The headings the passage stands under, the outermost first. Those
    /// within it are in its text.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub under: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub place: Option<Place>,
    /// The first and the last line of a text file, or row of a sheet.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lines: Option<(u32, u32)>,
    pub text: String,
}

pub(super) fn cut(document: &Document) -> Vec<Passage> {
    let mut cutter = Cutter {
        counts_rows: document.kind == FileKind::Csv,
        ..Cutter::default()
    };
    for block in &document.blocks {
        cutter.go_to(&block.place);
        let line = match block.place {
            Some(Place::Line(line)) => Some(line),
            _ => None,
        };
        match &block.content {
            Content::Heading { level, text } => cutter.heading(*level, text, line),
            Content::Text(text) => cutter.add(text, "\n\n", line),
            Content::Table(table) => cutter.table(table),
        }
    }
    cutter.flush();
    cutter.passages
}

#[derive(Default)]
struct Cutter {
    passages: Vec<Passage>,
    /// The headings above what comes next, with their levels.
    trail: Vec<(u8, String)>,
    /// Whether the rows of tables have numbers a person can look up.
    counts_rows: bool,

    /// The passage being gathered: where it is, what it stands under and its
    /// text, of which the first `header` bytes only repeat a table's header.
    place: Option<Place>,
    under: Vec<String>,
    text: String,
    header: usize,
    /// Where in `text` a line or row begins whose number is known.
    marks: Vec<(usize, u32)>,
    /// How far lines are counted. What follows, as a comment on a sheet, has
    /// no number.
    counted: usize,
}

impl Cutter {
    fn has_text(&self) -> bool {
        self.text.len() > self.header
    }

    /// A passage begins under the headings of now.
    fn begin(&mut self) {
        self.under = self.trail.iter().map(|(_, text)| text.clone()).collect();
    }

    /// Follow the document to `place`.
    fn go_to(&mut self, place: &Option<Place>) {
        // The lines of a text file are no borders.
        let border = |place: &Option<Place>| match place {
            Some(Place::Line(_)) => None,
            other => other.clone(),
        };
        let place = border(place);
        if place != self.place {
            self.flush();
            self.counts_rows |= matches!(place, Some(Place::Sheet(_)));
            // A slide or a sheet doesn't stand under the heading of the last.
            if self.place.is_some() || place.is_some() {
                self.trail.clear();
                self.under.clear();
            }
            self.place = place;
        }
    }

    fn heading(&mut self, level: u8, text: &str, line: Option<u32>) {
        self.trail.retain(|(above, _)| *above < level);
        let above: Vec<String> = self.trail.iter().map(|(_, text)| text.clone()).collect();
        // Shared by both sections, what the passage stands under stays true.
        let fits = self.text.len() < SECTION && above.starts_with(&self.under);
        if self.has_text() && !fits {
            self.flush();
        }
        self.add(text, "\n\n", line);
        self.trail.push((level, text.to_owned()));
    }

    /// Add `text`, set apart from what is there by `gap`.
    fn add(&mut self, text: &str, gap: &str, line: Option<u32>) {
        if self.has_text() {
            self.text.push_str(gap);
        } else if self.text.is_empty() {
            self.begin();
        }
        if let Some(line) = line {
            self.marks.push((self.text.len(), line));
        }
        self.text.push_str(text);
        if line.is_some() {
            self.counted = self.text.len();
        }
        while self.text.len() - self.header > SIZE {
            let end = self.header + end_of_piece(&self.text[self.header..], SIZE);
            let blank = &self.text[end..];
            let next = end + blank.len() - blank.trim_start().len();
            let line = self.line_at(next);
            let (counted, rest) = (self.counted, self.text[next..].to_owned());
            self.text.truncate(end);
            let later = self.marks.partition_point(|(at, _)| *at <= next);
            let later = self.marks.split_off(later);
            self.marks.retain(|(at, _)| *at < end);
            self.flush();
            self.begin();
            self.text = rest;
            self.counted = counted.saturating_sub(next);
            self.marks.extend(line.map(|line| (0, line)));
            let moved = |(at, line)| (at - next, line);
            self.marks.extend(later.into_iter().map(moved));
        }
    }

    /// The number of the line at `at`, if it has one.
    fn line_at(&self, at: usize) -> Option<u32> {
        let (from, line) = *self.marks.iter().rev().find(|(from, _)| *from <= at)?;
        let lines = self.text[from..at].matches('\n').count();
        (at < self.counted).then_some(line + lines as u32)
    }

    fn table(&mut self, table: &Table) {
        let mut header = String::new();
        let mut rest = &table.rows[..];
        let mut is_first = true;
        while !rest.is_empty() {
            // An empty row parts a sheet into tables.
            let gap = rest
                .windows(2)
                .position(|two| two[1].number > two[0].number + 1)
                .map_or(rest.len(), |at| at + 1);
            let (part, others) = rest.split_at(gap);
            rest = others;
            if let Some(own) = header_of(part, is_first) {
                header = own;
            }
            let has_room = self.text.len() < SECTION;
            if !is_first && !has_room {
                self.flush();
            }
            for (at, row) in part.iter().enumerate() {
                let line = line_of(row);
                let is_full = self.text.len() - self.header + line.len() + 2 > SIZE;
                if self.has_text() && is_full {
                    self.flush();
                }
                let begins = !self.has_text() && self.text.is_empty();
                // The header itself needs no header in front.
                if begins && !header.is_empty() && !header.starts_with(line.as_str()) {
                    self.begin();
                    self.text.push_str(&header);
                    self.text.push('\n');
                    self.header = self.text.len();
                }
                let gap = if at == 0 { "\n\n" } else { "\n" };
                self.add(&line, gap, self.counts_rows.then_some(row.number));
            }
            is_first = false;
        }
        // What follows a table is not of it.
        if !self.has_text() {
            self.text.clear();
            self.header = 0;
        }
    }

    /// End the passage.
    fn flush(&mut self) {
        let text = std::mem::take(&mut self.text);
        let marks = std::mem::take(&mut self.marks);
        let header = std::mem::take(&mut self.header);
        let counted = std::mem::take(&mut self.counted);
        let is_empty = !text[header..].contains(char::is_alphanumeric);
        if is_empty {
            return;
        }
        let text = text.trim_end();
        let lines = marks.first().zip(marks.last()).map(|(first, last)| {
            let end = counted.min(text.len());
            let ends = text[last.0.min(end)..end].matches('\n').count();
            (first.1, last.1 + ends as u32)
        });
        self.passages.push(Passage {
            under: self.under.clone(),
            place: self.place.clone(),
            lines,
            text: text.to_owned(),
        });
    }
}

/// Where to end the first piece of a longer `text`: in the last half of `most`
/// bytes, at the best place there is.
fn end_of_piece(text: &str, most: usize) -> usize {
    let mut most = most;
    while !text.is_char_boundary(most) {
        most -= 1;
    }
    let mut half = most / 2;
    while !text.is_char_boundary(half) {
        half -= 1;
    }
    let late = &text[half..most];
    let after = |at: usize, sign: &str| half + at + sign.len();
    for end in ["\n\n", "\n"] {
        if let Some(at) = late.rfind(end) {
            return after(at, end);
        }
    }
    // A sentence ends with its sign and a blank; in scripts without blanks the
    // sign is enough.
    let sentence = late.char_indices().rev().find(|(at, c)| match c {
        '.' | '!' | '?' | ';' | ':' | '…' | '؟' | '۔' | '।' => {
            late[at + c.len_utf8()..].starts_with(char::is_whitespace)
        }
        '。' | '！' | '？' | '；' => true,
        _ => false,
    });
    if let Some((at, c)) = sentence {
        return half + at + c.len_utf8();
    }
    match late.rfind(char::is_whitespace) {
        Some(at) => half + at,
        None => most,
    }
}

fn line_of(row: &Row) -> String {
    row.cells.join(" | ")
}

fn filled(row: &Row) -> impl Iterator<Item = &String> {
    row.cells.iter().filter(|cell| !cell.is_empty())
}

/// What says what the columns of a table are, with the title above it: the
/// lines up to the first of its widest rows. A later table of a sheet can go
/// on with the columns of the one before, so its first row must look the part.
fn header_of(rows: &[Row], is_first: bool) -> Option<String> {
    let at = widest_of(rows)?;
    let widest = filled(&rows[at]).count();
    let has_number = filled(&rows[at])
        .any(|cell| cell.contains(|c: char| c.is_numeric()) && !cell.contains(char::is_alphabetic));
    if widest < 2 || rows.len() < at + 2 || (!is_first && has_number) {
        return None;
    }
    let lines: Vec<String> = rows[..=at].iter().map(line_of).collect();
    let all = lines.join("\n");
    match all.len() <= HEADER {
        true => Some(all),
        false => lines.into_iter().last().filter(|l| l.len() <= HEADER),
    }
}

/// The place of the first among the widest of the first rows of a table.
pub(super) fn widest_of(rows: &[Row]) -> Option<usize> {
    let first = &rows[..rows.len().min(HEADER_ROWS)];
    let widest = first.iter().map(|row| filled(row).count()).max()?;
    first.iter().position(|row| filled(row).count() == widest)
}

#[cfg(test)]
mod tests {
    use super::super::Block;
    use super::*;

    fn document(kind: FileKind, blocks: Vec<(Option<Place>, Content)>) -> Document {
        let block = |(place, content)| Block { place, content };
        Document {
            kind,
            title: None,
            blocks: blocks.into_iter().map(block).collect(),
            warnings: Vec::new(),
        }
    }

    fn heading(level: u8, text: &str) -> (Option<Place>, Content) {
        let text = text.into();
        (None, Content::Heading { level, text })
    }

    fn text(text: impl Into<String>) -> (Option<Place>, Content) {
        (None, Content::Text(text.into()))
    }

    fn rows(rows: &[(u32, &[&str])]) -> Content {
        let row = |(number, cells): &(u32, &[&str])| Row {
            number: *number,
            is_apart: false,
            cells: cells.iter().map(|c| c.to_string()).collect(),
            exact: Vec::new(),
            texts: Vec::new(),
            copies: Vec::new(),
        };
        Content::Table(Table {
            first_column: 1,
            rows: rows.iter().map(row).collect(),
            tall: Vec::new(),
        })
    }

    /// `n` sentences of 50 bytes.
    fn prose(n: usize) -> String {
        let all: Vec<_> = (0..n)
            .map(|i| format!("Sentence {i:04} says that the quay is open today."))
            .collect();
        all.join(" ")
    }

    #[test]
    fn a_page_is_a_passage_and_a_long_one_is_cut_between_sentences() {
        let pages = vec![
            (Some(Place::Page(1)), Content::Text("Cover".into())),
            (Some(Place::Page(2)), Content::Text(prose(70))),
        ];
        let found = cut(&document(FileKind::Pdf, pages));
        assert_eq!(found[0].text, "Cover");
        assert_eq!(found[1].place, Some(Place::Page(2)));
        assert_eq!(found.len(), 4);
        for part in &found[1..] {
            assert!(part.text.len() <= SIZE);
            assert!(part.text.starts_with("Sentence") && part.text.ends_with("today."));
        }
        let whole: Vec<&str> = found[1..].iter().map(|p| p.text.as_str()).collect();
        assert_eq!(whole.join(" "), prose(70));
    }

    #[test]
    fn a_long_section_stands_under_its_headings() {
        let found = cut(&document(
            FileKind::Document,
            vec![
                heading(1, "Port"),
                text("Short."),
                heading(2, "Fees"),
                text(prose(40)),
                heading(2, "Rules"),
                text("No fires."),
                heading(1, "Town"),
                text("Old."),
            ],
        ));
        assert!(found[0]
            .text
            .starts_with("Port\n\nShort.\n\nFees\n\nSentence 0000"));
        assert_eq!(found[0].under, Vec::<String>::new());
        assert_eq!(found[1].under, ["Port", "Fees"]);
        // The rest of the fees was long enough to end there.
        assert_eq!(found[2].under, ["Port"]);
        assert_eq!(found[2].text, "Rules\n\nNo fires.");
        // The town is not under the port.
        assert_eq!(found[3].text, "Town\n\nOld.");
        assert_eq!(found.len(), 4);
    }

    #[test]
    fn short_sections_stay_together_and_no_heading_is_lost() {
        let mut parts = Vec::new();
        for n in 1..=3 {
            parts.push(heading(1, &format!("Rule {n}")));
        }
        parts.push(text("Be kind."));
        let found = cut(&document(FileKind::Markdown, parts));
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].text, "Rule 1\n\nRule 2\n\nRule 3\n\nBe kind.");
    }

    #[test]
    fn lines_are_known_also_where_a_paragraph_is_cut() {
        let long: Vec<String> = (10..70)
            .map(|n| format!("{n} {}", "x".repeat(47)))
            .collect();
        let found = cut(&document(
            FileKind::Text,
            vec![
                (Some(Place::Line(2)), Content::Text("a\nb".into())),
                (Some(Place::Line(10)), Content::Text(long.join("\n"))),
                (Some(Place::Line(80)), Content::Text("end".into())),
            ],
        ));
        assert_eq!(found[0].lines.unwrap().0, 2);
        assert_eq!(found.last().unwrap().lines.unwrap().1, 80);
        for part in &found {
            let (first, last) = part.lines.unwrap();
            for line in part.text.lines().filter(|l| l.contains("xx")) {
                let number: u32 = line[..2].parse().unwrap();
                assert!((first..=last).contains(&number), "{first} {number} {last}");
            }
        }
        // Where one ends, the next begins.
        let (first, second) = (found[0].lines.unwrap(), found[1].lines.unwrap());
        assert_eq!(first.1 + 1, second.0);
        assert!(found[1].text.starts_with(&second.0.to_string()));
    }

    #[test]
    fn empty_lines_between_paragraphs_are_of_neither() {
        // Where the first one ends beside the limit, before and after it.
        for size in [900, SIZE - 2, SIZE - 1, SIZE] {
            let found = cut(&document(
                FileKind::Text,
                vec![
                    (Some(Place::Line(1)), Content::Text("a".repeat(size))),
                    (Some(Place::Line(50)), Content::Text("b".repeat(700))),
                ],
            ));
            let lines: Vec<_> = found.iter().map(|part| part.lines.unwrap()).collect();
            assert_eq!(lines, [(1, 1), (50, 50)], "{size}");
        }
    }

    #[test]
    fn a_remark_on_a_sheet_is_in_no_row() {
        let sheet = Some(Place::Sheet("S".into()));
        let table = rows(&[(1, &["City", "Boats"]), (2, &["Lyon", "12"])]);
        for remark in ["A1: check\nit\nagain".to_string(), prose(60)] {
            let blocks = vec![
                (sheet.clone(), table.clone()),
                (sheet.clone(), Content::Text(remark)),
            ];
            let found = cut(&document(FileKind::Spreadsheet, blocks));
            assert_eq!(found[0].lines, Some((1, 2)));
            assert!(found[1..].iter().all(|part| part.lines.is_none()));
        }
    }

    #[test]
    fn a_long_table_is_cut_between_rows_and_keeps_its_header() {
        let mut all = vec![(1, vec!["Fees 2026".to_string()])];
        all.push((2, vec!["Quay".into(), "Fee".into()]));
        all.extend((3..203).map(|n| (n, vec![format!("Quay number {n}"), format!("{n},50")])));
        let cells: Vec<(u32, Vec<&str>)> = all
            .iter()
            .map(|(n, c)| (*n, c.iter().map(String::as_str).collect()))
            .collect();
        let cells: Vec<(u32, &[&str])> = cells.iter().map(|(n, c)| (*n, &c[..])).collect();
        let sheet = Some(Place::Sheet("Fees".into()));
        let found = cut(&document(
            FileKind::Spreadsheet,
            vec![(sheet, rows(&cells))],
        ));
        assert!(found.len() > 2);
        let mut next = 1;
        for part in &found {
            assert!(part.text.starts_with("Fees 2026\nQuay | Fee\nQuay number"));
            assert_eq!(part.text.matches("Quay | Fee").count(), 1);
            let (first, last) = part.lines.unwrap();
            assert_eq!(first, next);
            next = last + 1;
            assert!(part
                .text
                .ends_with(&format!("Quay number {last} | {last},50")));
        }
        assert_eq!(next, 203);
    }

    #[test]
    fn tables_of_one_sheet_have_headers_of_their_own() {
        let long = "x".repeat(300);
        let sheet = Some(Place::Sheet("S".into()));
        let table = rows(&[
            (1, &["City", "Boats"]),
            (2, &["Lyon", "12"]),
            (3, &[&long, "1"]),
            (4, &[&long, "2"]),
            (6, &["Nice", "7"]),
            (7, &["Metz", "3"]),
            (9, &["Name", "Role"]),
            (10, &[&long, "Pilot"]),
            (11, &[&long, "Cook"]),
            (12, &[&long, "Mate"]),
            (13, &[&long, "Guard"]),
            (14, &[&long, "Smith"]),
        ]);
        let found = cut(&document(FileKind::Spreadsheet, vec![(sheet, table)]));
        assert_eq!(found[0].lines, Some((1, 4)));
        // No header of its own: the columns are those above.
        assert!(found[1]
            .text
            .starts_with("City | Boats\nNice | 7\nMetz | 3\n\nName | Role\nxxx"));
        assert!(found[2].text.starts_with("Name | Role\nxxx"));
        assert_eq!(found.last().unwrap().lines.unwrap().1, 14);
    }

    #[test]
    fn a_table_stays_with_the_words_before_it() {
        let found = cut(&document(
            FileKind::Document,
            vec![
                heading(1, "Fees"),
                text("In francs:"),
                (None, rows(&[(1, &["Quay", "Fee"]), (2, &["Low", "3"])])),
                text("Paid at noon."),
            ],
        ));
        assert_eq!(found.len(), 1);
        assert_eq!(
            found[0].text,
            "Fees\n\nIn francs:\n\nQuay | Fee\nLow | 3\n\nPaid at noon."
        );
        assert_eq!(found[0].lines, None);
    }

    #[test]
    fn text_without_a_blank_is_cut_too() {
        let page = |text: String| {
            let blocks = vec![(Some(Place::Page(1)), Content::Text(text))];
            cut(&document(FileKind::Pdf, blocks))
        };
        let found = page("港は開く。".repeat(400));
        assert!(found.len() > 3);
        assert!(found
            .iter()
            .all(|p| p.text.len() <= SIZE && p.text.ends_with('。')));
        let found = page("ท่าเรือ".repeat(400));
        let whole: String = found.iter().map(|p| p.text.as_str()).collect();
        assert_eq!(whole, "ท่าเรือ".repeat(400));
        // A cell of its own longer than a passage.
        let long = prose(100);
        let table = rows(&[(1, &["A", "B"]), (2, &[&long, "b"])]);
        let found = cut(&document(FileKind::Csv, vec![(None, table)]));
        assert!(found.len() > 3);
        assert!(
            found[1..].iter().all(|p| p.lines == Some((2, 2))),
            "{found:?}"
        );
        let last = &found.last().unwrap().text;
        assert!(last.ends_with("today. | b"), "{last}");
    }

    #[test]
    fn nothing_is_made_of_nothing() {
        let found = cut(&document(FileKind::Text, vec![text("* * *"), text("---")]));
        assert_eq!(found, []);
    }
}
