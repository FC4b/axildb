//! OpenDocument, as LibreOffice writes it: `.odt`, `.ods` and `.odp`.
//!
//! The text of all three is in one XML file, with every cell also as it is
//! shown, so one pass over its tags reads them.

use std::fs::File;
use std::io::Read;
use std::path::Path;

use quick_xml::events::{BytesStart, Event};
use quick_xml::{Reader, XmlVersion};

use super::table::letter;
use super::values::time;
use super::{
    tidy, Cell, Cells, Collector, Content, Place, ReadError, Rows, Tall, BLOCK, CELL, COLUMNS,
};

/// Elements whose text is about the text: who changed it when, the number of a
/// note, and what was deleted. A date or a name in a sentence has other tags.
const UNSEEN: &[&str] = &[
    "dc:creator",
    "dc:date",
    "meta:date-string",
    "meta:creator-initials",
    "loext:sender-initials",
    "text:note-citation",
    "text:tracked-changes",
];

/// The most XML that is unpacked.
const XML: u64 = 1 << 30;

pub(super) fn read(path: &Path, out: &mut Collector) -> Result<Option<String>, ReadError> {
    let mut zip = zip::ZipArchive::new(File::open(path)?).map_err(damaged)?;
    let manifest = part(&mut zip, "META-INF/manifest.xml", 16 << 20).unwrap_or_default();
    if manifest.contains("encryption-data") {
        return Err(ReadError::Password);
    }
    let content = part(&mut zip, "content.xml", XML)?;
    let mut page = Page::default();
    let mut reader = Reader::from_str(&content);
    let (mut unseen, mut open) = (0usize, 0usize);
    let mut damage = None;
    while !out.full() {
        let event = match reader.read_event() {
            Ok(Event::Eof) => {
                damage = (open > 0).then(|| "it ends too early".to_string());
                break;
            }
            Ok(event) => event,
            Err(e) => {
                damage = Some(e.to_string());
                break;
            }
        };
        match &event {
            Event::Start(_) => open += 1,
            Event::End(_) => open = open.saturating_sub(1),
            _ => {}
        }
        match event {
            Event::Start(tag) if unseen > 0 || UNSEEN.contains(&tag.name().as_ref()) => unseen += 1,
            Event::End(_) if unseen > 0 => unseen -= 1,
            _ if unseen > 0 => {}
            Event::Start(tag) => page.start(&tag, out),
            Event::Empty(tag) => {
                page.start(&tag, out);
                page.end(tag.local_name().as_ref(), out);
            }
            Event::End(tag) => page.end(tag.local_name().as_ref(), out),
            Event::Text(text) => page.write(&text.xml10_content()),
            Event::CData(text) => page.write(&text.xml10_content()),
            Event::GeneralRef(name) => match name.resolve_char_ref() {
                Ok(Some(c)) => page.write(c.encode_utf8(&mut [0; 4])),
                _ => page.write(match name.xml10_content().as_ref() {
                    "amp" => "&",
                    "lt" => "<",
                    "gt" => ">",
                    "quot" => "\"",
                    "apos" => "'",
                    _ => "",
                }),
            },
            _ => {}
        }
    }
    page.finish(out);
    if let Some(why) = damage {
        out.warnings.push(format!(
            "only the part before a damaged place was read: {why}"
        ));
    }
    let meta = part(&mut zip, "meta.xml", 1 << 20).unwrap_or_default();
    Ok(title(&meta))
}

/// Whether the zip at `path` is an OpenDocument file.
pub(super) fn is_one(path: &Path) -> bool {
    let zip = File::open(path).ok().map(zip::ZipArchive::new);
    let Some(Ok(mut zip)) = zip else {
        return false;
    };
    match part(&mut zip, "mimetype", 200) {
        Ok(kind) => kind.trim_start().starts_with("application/vnd.oasis."),
        Err(_) => {
            zip.index_for_name("content.xml").is_some()
                && zip.index_for_name("[Content_Types].xml").is_none()
        }
    }
}

fn damaged(e: impl std::fmt::Display) -> ReadError {
    ReadError::Damaged(e.to_string())
}

/// One file of the package, of `most` bytes at most: a small zip can hold a
/// file without end.
fn part(zip: &mut zip::ZipArchive<File>, name: &str, most: u64) -> Result<String, ReadError> {
    let file = zip.by_name(name).map_err(damaged)?;
    let mut bytes = Vec::new();
    file.take(most + 1).read_to_end(&mut bytes)?;
    if bytes.len() as u64 > most {
        return Err(ReadError::Damaged(format!("{name} in it is too big")));
    }
    String::from_utf8(bytes).map_err(damaged)
}

fn title(meta: &str) -> Option<String> {
    let start = meta.find("<dc:title>")? + "<dc:title>".len();
    let end = start + meta[start..].find("</dc:title>")?;
    quick_xml::escape::unescape(&meta[start..end])
        .ok()
        .map(|t| t.into_owned())
}

fn attribute(tag: &BytesStart, name: &str) -> Option<String> {
    let value = tag.try_get_attribute(name).ok()??;
    Some(
        value
            .normalized_value(XmlVersion::Implicit1_0)
            .ok()?
            .into_owned(),
    )
}

/// The hours of a time as the file has it: `PT26H30M00S`. A month or a year has
/// no certain number of them.
fn hours_of(time: &str) -> Option<f64> {
    let (sign, time) = match time.strip_prefix('-') {
        Some(time) => (-1.0, time),
        None => (1.0, time),
    };
    let time = time.strip_prefix('P')?;
    let (days, parts) = time.split_once('T').unwrap_or((time, ""));
    if time.is_empty() || time.ends_with('T') {
        return None;
    }
    let days = match days {
        "" => 0.0,
        days => days.strip_suffix('D')?.parse::<f64>().ok()?,
    };
    let mut hours = days * 24.0;
    let mut rest = parts;
    while let Some(end) = rest.find(|c: char| !matches!(c, '0'..='9' | '.' | ',')) {
        let number: f64 = rest[..end].replace(',', ".").parse().ok()?;
        hours += match rest.as_bytes()[end] {
            b'H' => number,
            b'M' => number / 60.0,
            b'S' => number / 3600.0,
            _ => return None,
        };
        rest = &rest[end + 1..];
    }
    rest.is_empty().then_some(sign * hours)
}

/// How often a cell or a row repeats.
fn times(tag: &BytesStart, name: &str) -> u32 {
    let n = attribute(tag, name).and_then(|n| n.parse().ok());
    n.unwrap_or(1).max(1)
}

#[derive(Default)]
struct Page {
    place: Option<Place>,
    is_sheets: bool,
    slides: u32,
    /// Paragraphs being read: a note or a text box stands inside another one.
    paragraphs: Vec<String>,
    level: u8,
    /// The lists being read, by whether their next line begins an item.
    lists: Vec<bool>,
    list: String,
    tables: Vec<Sheet>,
    /// Whether this is the frame with the title of a slide.
    is_title: bool,
    notes: Option<String>,
}

/// A table being read.
#[derive(Default)]
struct Sheet {
    rows: Rows,
    row: u32,
    row_times: u32,
    column: u32,
    cell_times: u32,
    cells: Cells,
    text: String,
    /// The number, date or hours the cell stands for.
    number: Option<f64>,
    date: Option<String>,
    hours: Option<f64>,
    /// The text of the cell, while a comment on it is read.
    commented: Option<String>,
    /// Over how many rows the cell goes, and which did over several.
    cell_rows: u32,
    tall: Vec<Tall>,
    /// Comments on cells, which come after the table, as those of Excel do.
    comments: Vec<String>,
    /// Bytes in `cells`.
    size: usize,
    /// Bytes `rows` took from the limit.
    paid: usize,
}

impl Page {
    fn write(&mut self, text: &str) {
        if let Some(paragraph) = self.paragraphs.last_mut() {
            paragraph.push_str(text);
        }
    }

    fn start(&mut self, tag: &BytesStart, out: &mut Collector) {
        match tag.local_name().as_ref() {
            "spreadsheet" => self.is_sheets = true,
            "page" => {
                self.slides += 1;
                self.place = Some(Place::Slide(self.slides));
            }
            "frame" => {
                let class = attribute(tag, "presentation:class");
                self.is_title = class.as_deref() == Some("title");
            }
            "notes" => self.notes = Some(String::new()),
            "p" => self.paragraphs.push(String::new()),
            "h" => {
                self.paragraphs.push(String::new());
                let level = attribute(tag, "text:outline-level");
                self.level = level.and_then(|l| l.parse().ok()).unwrap_or(1);
            }
            "s" => {
                let spaces = times(tag, "text:c").min(100);
                self.write(&" ".repeat(spaces as usize));
            }
            "tab" => self.write("\t"),
            "line-break" => self.write("\n"),
            "list" => self.lists.push(false),
            "list-item" => {
                if let Some(begins) = self.lists.last_mut() {
                    *begins = true;
                }
            }
            "table" => {
                self.end_list(out);
                if self.is_sheets && self.tables.is_empty() {
                    self.place = attribute(tag, "table:name").map(Place::Sheet);
                }
                self.tables.push(Sheet::default());
            }
            "table-row" => {
                if let Some(sheet) = self.tables.last_mut() {
                    sheet.row_times = times(tag, "table:number-rows-repeated");
                    sheet.column = 0;
                }
            }
            "annotation" if self.is_sheets => {
                if let [sheet] = &mut self.tables[..] {
                    sheet.commented = Some(std::mem::take(&mut sheet.text));
                }
            }
            "table-cell" | "covered-table-cell" => {
                if let Some(sheet) = self.tables.last_mut() {
                    sheet.commented = None;
                    sheet.cell_times = times(tag, "table:number-columns-repeated");
                    sheet.cell_rows = times(tag, "table:number-rows-spanned");
                    sheet.text.clear();
                    let number = attribute(tag, "office:value");
                    sheet.number = number.and_then(|n| n.parse().ok());
                    let date = attribute(tag, "office:date-value");
                    sheet.date = date.filter(|date| !date.is_empty());
                    let time = attribute(tag, "office:time-value");
                    sheet.hours = time.and_then(|time| hours_of(&time));
                }
            }
            _ => {}
        }
    }

    fn end(&mut self, name: &str, out: &mut Collector) {
        match name {
            "p" | "h" => {
                let text = self.paragraphs.pop().unwrap_or_default();
                self.paragraph(&text, name == "h", out);
            }
            "list" => {
                self.lists.pop();
                if self.lists.is_empty() {
                    self.end_list(out);
                }
            }
            "frame" => self.is_title = false,
            "notes" => {
                let notes = self.notes.take().unwrap_or_default();
                if !notes.trim().is_empty() {
                    out.text(
                        self.place.clone(),
                        &format!("Speaker notes: {}", notes.trim()),
                    );
                }
            }
            "annotation" => {
                if let Some(sheet) = self.tables.last_mut() {
                    sheet.end_comment(out);
                }
            }
            "table-cell" | "covered-table-cell" => {
                if let Some(sheet) = self.tables.last_mut() {
                    sheet.end_cell(out);
                }
            }
            "table-row" => {
                if let Some(sheet) = self.tables.last_mut() {
                    sheet.end_row(out);
                }
            }
            "table" => {
                let Some(sheet) = self.tables.pop() else {
                    return;
                };
                match self.tables.last_mut() {
                    None => {
                        out.table(self.place.clone(), sheet.rows, sheet.tall);
                        for comment in sheet.comments {
                            out.push(self.place.clone(), Content::Text(comment));
                        }
                    }
                    // A table in a cell is text of that cell.
                    Some(outer) => {
                        // It is paid for with that cell.
                        out.left += sheet.paid;
                        for (.., cells) in sheet.rows {
                            let cells = cells.into_iter().map(|(_, cell)| cell.text);
                            let cells: Vec<String> = cells.collect();
                            outer.text.push_str(&cells.join(" | "));
                            outer.text.push('\n');
                            if outer.size + outer.text.len() > out.left {
                                return out.cut();
                            }
                        }
                    }
                }
            }
            _ => {}
        }
    }

    fn paragraph(&mut self, text: &str, is_heading: bool, out: &mut Collector) {
        if text.trim().is_empty() {
            return;
        }
        if let Some(sheet) = self.tables.last_mut() {
            sheet.text.push_str(text);
            sheet.text.push('\n');
        } else if let Some(notes) = &mut self.notes {
            notes.push_str(text);
            notes.push('\n');
        } else if is_heading || self.is_title {
            self.end_list(out);
            let level = if self.is_title { 2 } else { self.level };
            out.heading(self.place.clone(), level, text);
        } else if let Some(begins) = self.lists.last_mut() {
            let mark = if std::mem::take(begins) { "- " } else { "  " };
            self.list
                .push_str(&"  ".repeat((self.lists.len() - 1).min(20)));
            self.list.push_str(mark);
            self.list.push_str(text.trim());
            self.list.push('\n');
        } else {
            out.text(self.place.clone(), text);
        }
    }

    /// Hand on what is still open when the file ends before it does.
    fn finish(&mut self, out: &mut Collector) {
        while let Some(text) = self.paragraphs.pop() {
            self.paragraph(&text, false, out);
        }
        while !self.tables.is_empty() {
            ["annotation", "table-cell", "table-row", "table"]
                .iter()
                .for_each(|tag| self.end(tag, out));
        }
        self.end_list(out);
        self.end("notes", out);
    }

    fn end_list(&mut self, out: &mut Collector) {
        out.text(self.place.clone(), &std::mem::take(&mut self.list));
    }
}

impl Sheet {
    /// Keep a comment apart from the cell it is on.
    fn end_comment(&mut self, out: &mut Collector) {
        let Some(text) = self.commented.take() else {
            return;
        };
        let comment = std::mem::replace(&mut self.text, text);
        let comment = comment.trim();
        if !comment.is_empty() && out.charge(comment.len() + BLOCK) {
            let cell = letter(self.column.saturating_add(1));
            let row = self.row.saturating_add(1);
            self.comments.push(format!("{cell}{row}: {comment}"));
        }
    }

    /// Take the cell as often as it repeats.
    fn end_cell(&mut self, out: &mut Collector) {
        let mut text = tidy(&std::mem::take(&mut self.text));
        let mut number = self.number.take();
        let (date, hours) = (self.date.take(), self.hours.take());
        if !text.is_empty() {
            // As those of Excel are read: a date may be shown without a year,
            // and 26 hours as `02:00`.
            if let Some(date) = date {
                text = date.replace('T', " ");
            } else if let Some(hours) = hours {
                text = time(hours);
                number = Some(hours / 24.0);
            }
        }
        if !text.is_empty() {
            for copy in 1..=self.cell_times {
                let column = self.column.saturating_add(copy);
                if column > COLUMNS {
                    out.note_far_cell();
                    break;
                }
                self.size += text.len() + CELL;
                if self.size > out.left {
                    return out.cut();
                }
                if self.cell_rows > 1 {
                    self.tall.push(Tall {
                        column,
                        first: self.row.saturating_add(1),
                        last: self.row.saturating_add(self.cell_rows),
                    });
                }
                let text = text.clone();
                self.cells.push((column, Cell { text, number }));
            }
        }
        self.column = self.column.saturating_add(self.cell_times);
    }

    /// Take the row as often as it repeats.
    fn end_row(&mut self, out: &mut Collector) {
        let cells = std::mem::take(&mut self.cells);
        self.size = 0;
        if !cells.is_empty() {
            for copy in 1..=self.row_times {
                let number = self.row.saturating_add(copy);
                let before = out.left;
                if !out.row(&mut self.rows, number, cells.iter().cloned()) {
                    break;
                }
                self.paid += before - out.left;
            }
        }
        self.row = self.row.saturating_add(self.row_times);
    }
}

#[cfg(test)]
mod tests {
    use super::super::{Content, Document, Limits, CELL};
    use std::io::Write;

    /// The document whose `content.xml` has this body.
    fn read(body: &str, limits: &Limits) -> Document {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("a.ods");
        let mut zip = zip::ZipWriter::new(std::fs::File::create(&path).unwrap());
        let plain = zip::write::SimpleFileOptions::default();
        let stored = plain.compression_method(zip::CompressionMethod::Stored);
        zip.start_file("mimetype", stored).unwrap();
        zip.write_all(b"application/vnd.oasis.opendocument.spreadsheet")
            .unwrap();
        zip.start_file("content.xml", plain).unwrap();
        zip.write_all(format!("<office:body>{body}").as_bytes())
            .unwrap();
        zip.finish().unwrap();
        super::super::read(&path, limits).unwrap()
    }

    fn rows(document: &Document) -> Vec<(u32, String)> {
        let tables = document.blocks.iter().filter_map(|b| match &b.content {
            Content::Table(table) => Some(&table.rows),
            _ => None,
        });
        tables
            .flatten()
            .map(|r| (r.number, r.cells.join("|")))
            .collect()
    }

    const CELL_A: &str = "<table:table-cell><text:p>a</text:p></table:table-cell>";

    #[test]
    fn what_was_read_before_the_damage_stays() {
        let table = format!(
            "<office:spreadsheet><table:table table:name=\"S\">\
             <table:table-row>{CELL_A}</table:table-row><table:table-row>{CELL_A}"
        );
        for end in [
            "",
            "</table:table-row>",
            "</text:p>",
            "<text:list><text:list-item><text:p>x",
        ] {
            let found = read(&format!("{table}{end}"), &Limits::default());
            assert_eq!(rows(&found)[0], (1, "a".into()), "{end}");
            assert_eq!(rows(&found).len(), 2, "{end}");
            assert!(found.warnings[0].contains("damaged place"), "{end}");
        }
    }

    #[test]
    fn a_small_file_can_not_ask_for_all_memory() {
        let many = "1048576";
        let gap = format!("<table:table-cell table:number-columns-repeated=\"{many}\"/>");
        let table = |inside: &str| {
            format!(
                "<office:spreadsheet><table:table table:name=\"S\">{inside}</table:table>\
                 </office:spreadsheet></office:body>"
            )
        };
        // A cell behind more columns than there are numbers.
        let far = format!(
            "<table:table-row>{CELL_A}{}{CELL_A}</table:table-row>",
            gap.repeat(5000)
        );
        let found = read(&table(&far), &Limits::default());
        assert_eq!(rows(&found), [(1, "a".into())]);
        assert_eq!(found.warnings, ["cells after column 16384 were left out"]);

        // A row, and a cell, repeated without end.
        let limits = Limits {
            text_bytes: 100_000,
            ..Limits::default()
        };
        let row = format!(
            "<table:table-row table:number-rows-repeated=\"{many}\">{CELL_A}</table:table-row>"
        );
        let cell = CELL_A.replace(
            "-cell>",
            &format!("-cell table:number-columns-repeated=\"{many}\">"),
        );
        let cell = cell.replacen(
            &format!("</table:table-cell table:number-columns-repeated=\"{many}\">"),
            "</table:table-cell>",
            1,
        );
        // The same row, with its cell where nothing is kept.
        let nothing = row
            .replace(CELL_A, &format!("{gap}{CELL_A}"))
            .replace(many, "4294967295");
        let found = read(&table(&nothing), &limits);
        assert_eq!(found.warnings, ["cells after column 16384 were left out"]);
        for endless in [
            row.repeat(40),
            format!("<table:table-row>{cell}</table:table-row>"),
        ] {
            let found = read(&table(&endless), &limits);
            assert!(rows(&found).len() < 100_000);
            assert!(
                found.warnings[0].contains("too long"),
                "{:?}",
                found.warnings
            );
        }
    }

    #[test]
    fn a_table_costs_what_is_kept_of_it() {
        let within = |inside: &str, text_bytes| {
            let limits = Limits {
                text_bytes,
                ..Limits::default()
            };
            let table = |inside: &str| {
                format!("<table:table><table:table-row>{inside}</table:table-row></table:table>")
            };
            let inside = inside.replace("TABLE", &table(CELL_A));
            let found = read(&format!("{}</office:body>", table(&inside)), &limits);
            (rows(&found), found.warnings)
        };
        let a = |text: &str| vec![(1, text.to_string())];
        assert_eq!(within(CELL_A, CELL + 1), (a("a"), vec![]));
        assert_eq!(within(CELL_A, CELL).1.len(), 1);
        // A table in a cell is a part of its text.
        let nested = "<table:table-cell>TABLE<text:p>b</text:p></table:table-cell>";
        assert_eq!(within(nested, CELL + 3), (a("a b"), vec![]));
        let far = "<table:table-cell table:number-columns-repeated=\"20000\"/>";
        let far = format!(
            "{CELL_A}{far}{}",
            CELL_A.replace(">a<", &">x<".replace('x', &"x".repeat(500)))
        );
        let (kept, warnings) = within(&far, 200);
        assert_eq!((kept, warnings.len()), (a("a"), 1));
        assert!(warnings[0].contains("column 16384"));
    }

    #[test]
    fn tables_in_one_cell_are_paid_for_together() {
        let limits = Limits {
            text_bytes: 100_000,
            ..Limits::default()
        };
        let row = "<table:table-row table:number-rows-repeated=\"1000\">";
        let one = format!("<table:table>{row}{CELL_A}</table:table-row></table:table>");
        let many = one.repeat(1000);
        let outer = format!(
            "<table:table><table:table-row><table:table-cell>{many}</table:table-cell>\
             </table:table-row></table:table></office:body>"
        );
        let found = read(&outer, &limits);
        assert_eq!(found.warnings.len(), 1, "{:?}", found.warnings);
        assert!(found.warnings[0].contains("too long"));
    }

    #[test]
    fn a_cell_has_its_number_and_a_date_its_year() {
        let cell = |attributes: &str, text: &str| {
            format!("<table:table-cell {attributes}><text:p>{text}</text:p></table:table-cell>")
        };
        let cells = [
            cell(
                "office:value-type=\"float\" office:value=\"1234.567\"",
                "1.234,57",
            ),
            cell(
                "office:value-type=\"date\" office:date-value=\"2026-05-04T10:30:00\"",
                "4. Mai",
            ),
            cell("office:value-type=\"float\" office:value=\"7\"", "7"),
            cell("office:date-value=\"\"", "b"),
            "<table:table-cell office:date-value=\"2026-05-05\"><text:p>5. Mai</text:p>\
             <office:annotation><dc:creator>Jo</dc:creator><text:p>Late, by storm</text:p>\
             </office:annotation></table:table-cell>"
                .into(),
        ];
        let row = format!("<table:table-row>{}</table:table-row>", cells.concat());
        let found = read(
            &format!(
                "<office:spreadsheet><table:table>{row}</table:table></office:spreadsheet>\
                 </office:body>"
            ),
            &Limits::default(),
        );
        // A comment is not lost with the date as it was shown.
        assert_eq!(
            found.blocks[1].content,
            Content::Text("E1: Late, by storm".into())
        );
        let Content::Table(table) = &found.blocks[0].content else {
            panic!("{found:?}");
        };
        assert_eq!(
            table.rows[0].cells,
            ["1.234,57", "2026-05-04 10:30:00", "7", "b", "2026-05-05"]
        );
        assert_eq!(table.rows[0].exact, [(0, 1234.567)]);
    }

    #[test]
    fn a_time_has_all_its_hours() {
        for (time, hours) in [
            ("PT08H30M00S", Some(8.5)),
            ("PT26H00M00S", Some(26.0)),
            ("P1DT2H", Some(26.0)),
            ("P1D", Some(24.0)),
            ("-PT1H30M", Some(-1.5)),
            ("PT0H0M1.8S", Some(0.0005)),
            ("PT00H00M36,000S", Some(0.01)),
            ("P1M", None),
            ("P1MT2H", None),
            ("PT5", None),
            ("PT", None),
            ("P", None),
            ("PT5é", None),
            ("08:30", None),
            ("", None),
        ] {
            assert_eq!(super::hours_of(time), hours, "{time}");
        }
    }

    #[test]
    fn a_comment_cut_off_by_damage_is_not_the_cell() {
        let found = read(
            "<office:spreadsheet><table:table><table:table-row><table:table-cell>\
             <text:p>100</text:p><office:annotation><text:p>Check",
            &Limits::default(),
        );
        assert_eq!(rows(&found), [(1, "100".into())]);
    }

    #[test]
    fn a_package_made_by_any_zip_program_is_one() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("a.odt");
        let is_one = |files: &[(&str, &str)]| {
            let mut zip = zip::ZipWriter::new(std::fs::File::create(&path).unwrap());
            let packed = zip::write::SimpleFileOptions::default();
            for (name, text) in files {
                zip.start_file(*name, packed).unwrap();
                zip.write_all(text.as_bytes()).unwrap();
            }
            zip.finish().unwrap();
            super::is_one(&path)
        };
        let kind = ("mimetype", "application/vnd.oasis.opendocument.text");
        assert!(is_one(&[("content.xml", "<a/>"), kind]));
        assert!(is_one(&[("content.xml", "<a/>")]));
        assert!(!is_one(&[("[Content_Types].xml", ""), ("content.xml", "")]));
        assert!(!is_one(&[
            ("mimetype", "application/epub+zip"),
            ("content.xml", "")
        ]));
        std::fs::write(&path, b"PK\x03\x04 no zip").unwrap();
        assert!(!super::is_one(&path));
    }

    #[test]
    fn a_date_in_a_sentence_is_text() {
        let found = read(
            "<office:text><text:p>Signed on <text:date>2026-05-04</text:date> by \
             <text:creator>Mirela</text:creator>.<office:annotation><dc:creator>Jo</dc:creator>\
             <dc:date>2026-05-05</dc:date><text:p>Check!</text:p></office:annotation></text:p>\
             </office:text></office:body>",
            &Limits::default(),
        );
        let texts: Vec<_> = found.blocks.iter().map(|b| b.content.clone()).collect();
        let text = |t: &str| Content::Text(t.into());
        assert_eq!(
            texts,
            [text("Check!"), text("Signed on 2026-05-04 by Mirela.")]
        );
    }
}
