//! `files` — reads documents: PDF, Word, Excel, PowerPoint, OpenDocument,
//! HTML, CSV, Markdown and plain text.
//!
//! [`read`] turns a file into a [`Document`]: headings, text and tables in
//! reading order, each with the [`Place`] it was found at, so that whatever is
//! said about a document can name its page, slide or row.
//!
//! A file is input nobody vouches for. It is read on a thread of its own, with
//! [`Limits`] on its size, on the text taken from it and on the time it may
//! take; a reader that panics, or finds a password or damage, gives a
//! [`ReadError`] in words a person can act on. What couldn't be read of an
//! otherwise good file is in [`Document::warnings`]: it is never dropped in
//! silence.

mod calculate;
mod cut;
mod html;
mod jobs;
mod library;
mod odf;
mod office;
mod pdf;
mod search;
mod table;
mod text;
mod values;
mod words;

use std::path::Path;
use std::time::Duration;

use serde::{Deserialize, Serialize};

pub use calculate::{
    calculate, describe, Calculated, Calculation, ColumnInfo, Description, Matching, Origin,
    Outcome,
};
pub use cut::Passage;
pub use jobs::{Job, Lot, Shown, Stored, Waiting, WaitingFile, TASK};
pub use library::{Entry, Failure, Library, Opener, Progress, Report};
pub use search::{Answers, Hit, Question};

/// What a file says, in reading order.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Document {
    pub kind: FileKind,
    /// The title the file gives itself, if any.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    pub blocks: Vec<Block>,
    /// What of the file could not be read, for the person who added it.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub warnings: Vec<String>,
}

impl Document {
    /// The document cut into pieces that can be found, and understood, alone.
    pub fn passages(&self) -> Vec<Passage> {
        cut::cut(self)
    }
}

/// One heading, text or table, and where it is.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Block {
    /// `None` where the kind of file knows no places, as Word and HTML: there
    /// the headings before a block tell where it is.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub place: Option<Place>,
    #[serde(flatten)]
    pub content: Content,
}

/// What a [`Block`] holds.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Content {
    Heading {
        /// 1 is the highest.
        level: u8,
        text: String,
    },
    /// A paragraph, a list, or a whole page of a PDF. Lines end with `\n`.
    Text(String),
    Table(Table),
}

/// Where in its file a [`Block`] is. Numbers begin at 1.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Place {
    /// The page as a viewer counts it, which can differ from the printed one.
    Page(u32),
    Slide(u32),
    /// A worksheet, by name. Its rows carry their numbers.
    Sheet(String),
    /// The line of a text file the block begins at.
    Line(u32),
}

/// Rows of cells. Empty rows are left out, so row numbers may jump.
#[derive(Debug, Clone, Default, PartialEq, Serialize)]
pub struct Table {
    /// Number of the first column that holds anything: 1 for A, 2 for B.
    pub first_column: u32,
    pub rows: Vec<Row>,
    /// The cells that cover others below them. In `rows`, those are empty.
    #[serde(skip)]
    pub tall: Vec<Tall>,
}

/// A cell over several rows.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub struct Tall {
    /// Its first column, with 1 for A.
    pub column: u32,
    /// The numbers of its first and last row.
    pub first: u32,
    pub last: u32,
}

/// One row of a [`Table`].
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Row {
    /// The row's number in the sheet, its line in a CSV file, or its place in
    /// the table.
    pub number: u32,
    /// Whether an empty row is above it.
    #[serde(skip)]
    pub is_apart: bool,
    /// The cells as they are shown, from the table's first column to the last
    /// one that holds anything.
    pub cells: Vec<String>,
    /// The numbers of cells that show them in another form or not in full, as
    /// `19.50` for 19.4975 or `01067` for 1067, each with its place in `cells`.
    /// Decimals can be written in more than one way, so numbers with some are
    /// always here.
    #[serde(skip)]
    pub exact: Vec<(u32, f64)>,
    /// The places of cells that look like a plain number and are a text in the
    /// sheet, which a sum made there leaves out.
    #[serde(skip)]
    pub texts: Vec<u32>,
    /// The places of cells that are empty in the file and have here what the
    /// one above them says. [`read`] leaves them empty.
    #[serde(skip)]
    pub copies: Vec<u32>,
}

/// The kinds of files [`read`] knows.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FileKind {
    Pdf,
    /// Word and OpenDocument texts.
    Document,
    /// Excel and OpenDocument sheets.
    Spreadsheet,
    /// PowerPoint and OpenDocument presentations.
    Slides,
    Html,
    Csv,
    Markdown,
    Text,
}

/// Every file name extension [`read`] takes, in lower case.
pub const EXTENSIONS: &[(&str, FileKind)] = &[
    ("pdf", FileKind::Pdf),
    ("docx", FileKind::Document),
    ("docm", FileKind::Document),
    ("dotx", FileKind::Document),
    ("doc", FileKind::Document),
    ("odt", FileKind::Document),
    ("ott", FileKind::Document),
    ("xlsx", FileKind::Spreadsheet),
    ("xlsm", FileKind::Spreadsheet),
    ("xltx", FileKind::Spreadsheet),
    ("xlsb", FileKind::Spreadsheet),
    ("xls", FileKind::Spreadsheet),
    ("ods", FileKind::Spreadsheet),
    ("ots", FileKind::Spreadsheet),
    ("pptx", FileKind::Slides),
    ("pptm", FileKind::Slides),
    ("ppsx", FileKind::Slides),
    ("potx", FileKind::Slides),
    ("ppt", FileKind::Slides),
    ("pps", FileKind::Slides),
    ("odp", FileKind::Slides),
    ("otp", FileKind::Slides),
    ("html", FileKind::Html),
    ("htm", FileKind::Html),
    ("xhtml", FileKind::Html),
    ("csv", FileKind::Csv),
    ("tsv", FileKind::Csv),
    ("tab", FileKind::Csv),
    ("md", FileKind::Markdown),
    ("markdown", FileKind::Markdown),
    ("txt", FileKind::Text),
    ("text", FileKind::Text),
    ("log", FileKind::Text),
    ("rst", FileKind::Text),
    ("adoc", FileKind::Text),
    ("org", FileKind::Text),
];

impl FileKind {
    /// The kind a file's name promises.
    pub fn of(path: &Path) -> Option<Self> {
        let ext = path.extension()?.to_str()?.to_ascii_lowercase();
        EXTENSIONS
            .iter()
            .find(|(e, _)| *e == ext)
            .map(|(_, kind)| *kind)
    }
}

/// What reading one file may cost.
#[derive(Debug, Clone, Copy)]
pub struct Limits {
    /// The largest file that is opened at all.
    pub file_bytes: u64,
    /// The most text taken from a file, in bytes, with a little for each block
    /// and cell. The rest is left out, with a warning.
    pub text_bytes: usize,
    pub time: Duration,
}

impl Default for Limits {
    fn default() -> Self {
        Self {
            file_bytes: 512 << 20,
            text_bytes: 256 << 20,
            time: Duration::from_secs(300),
        }
    }
}

/// Why a file could not be read.
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum ReadError {
    #[error("files of this kind can't be read: {0}")]
    UnknownKind(String),
    #[error("it needs a password")]
    Password,
    #[error("it is too big: {} MB, and the limit is {} MB", .bytes >> 20, .limit >> 20)]
    TooBig { bytes: u64, limit: u64 },
    #[error("reading it took longer than {} seconds", .0.as_secs())]
    TimedOut(Duration),
    #[error("it is damaged, or not what its name says: {0}")]
    Damaged(String),
    #[error(transparent)]
    Io(#[from] std::io::Error),
}

/// Read the file at `path`.
///
/// What the file holds decides how it is read, where that can be told: a web
/// page or a CSV file saved as `.xls`, as many programs export them, is read
/// as what it is.
///
/// On a timeout the reading thread can't be stopped: it goes on in the
/// background until it finishes or the program ends.
pub fn read(path: &Path, limits: &Limits) -> Result<Document, ReadError> {
    let (mut document, unread) = read_what_can_be(path, limits)?;
    document.warnings.extend(pdf::warnings(unread.iter()));
    Ok(document)
}

/// Read the file at `path`, and tell apart what of it has to be looked at.
fn read_what_can_be(
    path: &Path,
    limits: &Limits,
) -> Result<(Document, Vec<pdf::Unread>), ReadError> {
    let named = FileKind::of(path).ok_or_else(|| {
        let ext = path.extension().unwrap_or_default().to_string_lossy();
        ReadError::UnknownKind(match ext.is_empty() {
            true => "its name has no ending".into(),
            false => format!(".{ext}"),
        })
    })?;
    let meta = std::fs::metadata(path)?;
    if !meta.is_file() {
        return Err(ReadError::Damaged("it is not a file".into()));
    }
    if meta.len() > limits.file_bytes {
        return Err(ReadError::TooBig {
            bytes: meta.len(),
            limit: limits.file_bytes,
        });
    }
    if meta.len() == 0 {
        let empty = Document {
            kind: named,
            title: None,
            blocks: Vec::new(),
            warnings: vec!["the file is empty".into()],
        };
        return Ok((empty, Vec::new()));
    }

    let (path, own) = (path.to_owned(), *limits);
    guarded(limits.time, move || read_as(&path, named, &own))
}

/// Run `reader` on a thread of its own, so that a panic, a deep recursion or a
/// loop without end costs one file and not the program.
fn guarded<T: Send + 'static>(
    time: Duration,
    reader: impl FnOnce() -> Result<T, ReadError> + Send + 'static,
) -> Result<T, ReadError> {
    let (send, receive) = std::sync::mpsc::channel();
    let thread = std::thread::Builder::new()
        .name("axil-read-file".into())
        // Page trees and nested tables recurse; memory is only taken when used.
        .stack_size(64 << 20)
        .spawn(move || {
            let _ = send.send(reader());
        })?;
    match receive.recv_timeout(time) {
        Ok(result) => {
            let _ = thread.join();
            result
        }
        Err(std::sync::mpsc::RecvTimeoutError::Timeout) => Err(ReadError::TimedOut(time)),
        // The sender is gone without a word: the reader panicked.
        Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => {
            let why = thread.join().err().map(|panic| {
                let text = panic.downcast_ref::<String>().cloned();
                text.or_else(|| panic.downcast_ref::<&str>().map(|s| s.to_string()))
                    .unwrap_or_default()
            });
            Err(ReadError::Damaged(format!(
                "the reader failed on it ({})",
                why.unwrap_or_default()
            )))
        }
    }
}

fn read_as(
    path: &Path,
    named: FileKind,
    limits: &Limits,
) -> Result<(self::Document, Vec<pdf::Unread>), ReadError> {
    use FileKind::{Csv, Document, Html, Markdown, Pdf, Slides, Spreadsheet, Text};
    let mut out = Collector::new(limits);
    let holds = binary_kind(path, named)?;
    let kind = match named {
        Pdf | Document | Spreadsheet | Slides => match holds {
            Some(Binary::Pdf) => Pdf,
            Some(_) if named != Pdf => named,
            Some(_) => return Err(ReadError::Damaged("it is an Office file, not a PDF".into())),
            None if named == Pdf => {
                return Err(ReadError::Damaged("it has no PDF in it".into()));
            }
            None => {
                let text = text::decode(&std::fs::read(path)?)?;
                match html::looks_like(&text) {
                    true => Html,
                    false if text.trim_start().starts_with("<?xml") => {
                        return Err(ReadError::Damaged(
                            "it is an XML file; open it in Office and save it again".into(),
                        ));
                    }
                    false if named == Spreadsheet => Csv,
                    false => Text,
                }
            }
        },
        other => other,
    };
    let title = match kind {
        Pdf => pdf::read(path, &mut out)?,
        Document | Spreadsheet | Slides if holds == Some(Binary::OpenDocument) => {
            odf::read(path, &mut out)?
        }
        Document | Spreadsheet | Slides => office::read(path, &mut out)?,
        Html => html::read(&html::decode(&std::fs::read(path)?)?, &mut out),
        Csv | Markdown | Text => {
            let text = text::decode(&std::fs::read(path)?)?;
            match kind {
                Csv => text::csv(&text, &mut out),
                Markdown => text::markdown(&text, &mut out),
                _ => text::plain(&text, &mut out),
            }
            None
        }
    };
    if out.blocks.is_empty() && out.warnings.is_empty() && out.unread.is_empty() {
        out.warnings.push("there is no text in it".into());
    }
    let document = self::Document {
        kind,
        title: title.map(|t| tidy(&t)).filter(|t| !t.is_empty()),
        blocks: out.blocks,
        warnings: out.warnings,
    };
    Ok((document, out.unread))
}

#[derive(PartialEq)]
enum Binary {
    Pdf,
    /// A zip or an OLE container, as Office writes them.
    Office,
    /// A zip that says so.
    OpenDocument,
}

/// What a file is by its first bytes.
fn binary_kind(path: &Path, named: FileKind) -> std::io::Result<Option<Binary>> {
    use std::io::Read;
    let mut head = Vec::new();
    std::fs::File::open(path)?
        .take(1024)
        .read_to_end(&mut head)?;
    // A PDF may have something before its first line. Elsewhere that line can
    // be a part of the text.
    let is_pdf = match named {
        FileKind::Pdf => head.windows(5).any(|w| w == b"%PDF-"),
        _ => head.starts_with(b"%PDF-"),
    };
    // As a zip begins, or an empty one. `PK` alone can be the head of a column.
    let is_zip = head.starts_with(b"PK\x03\x04") || head.starts_with(b"PK\x05\x06");
    Ok(if is_zip {
        match odf::is_one(path) {
            true => Some(Binary::OpenDocument),
            false => Some(Binary::Office),
        }
    } else if head.starts_with(&[0xD0, 0xCF, 0x11, 0xE0]) {
        Some(Binary::Office)
    } else {
        is_pdf.then_some(Binary::Pdf)
    })
}

/// A cell as it is shown, and its number if the file says so.
#[derive(Debug, Clone, Default, PartialEq)]
struct Cell {
    text: String,
    number: Option<f64>,
}

impl<T: Into<String>> From<T> for Cell {
    fn from(text: T) -> Self {
        Self {
            text: text.into(),
            number: None,
        }
    }
}

/// The cells of a row that hold something, each with its column, from 1.
type Cells = Vec<(u32, Cell)>;

/// The rows of a table with their numbers, from 1, and whether an empty row is
/// above them.
type Rows = Vec<(u32, bool, Cells)>;

/// Columns a table can have: as many as Excel's.
const COLUMNS: u32 = 16_384;

/// Bytes a block, and a cell, cost beside their text. Without them a small
/// file could ask for millions of empty ones.
const BLOCK: usize = 100;
const CELL: usize = std::mem::size_of::<Cell>();

/// Collects the blocks of a document, up to the text limit.
struct Collector {
    blocks: Vec<Block>,
    warnings: Vec<String>,
    /// What only an eye can read.
    unread: Vec<pdf::Unread>,
    /// Bytes of text that may still be taken.
    left: usize,
    limit: usize,
    full: bool,
}

impl Collector {
    fn new(limits: &Limits) -> Self {
        Self {
            blocks: Vec::new(),
            warnings: Vec::new(),
            unread: Vec::new(),
            left: limits.text_bytes,
            limit: limits.text_bytes,
            full: false,
        }
    }

    /// Whether something was left out: a reader with more to read may stop.
    fn full(&self) -> bool {
        self.full
    }

    /// Take nothing more, and say so.
    fn cut(&mut self) {
        if !self.full {
            self.full = true;
            self.warnings.push(format!(
                "it is too long: only its beginning was read, up to the limit of {}",
                match self.limit >> 20 {
                    0 => format!("{} bytes", self.limit),
                    mb => format!("{mb} MB"),
                }
            ));
        }
    }

    /// Take `bytes` from what is left. `false` when that is more than there
    /// is: the caller leaves the piece out, and all that follow are.
    fn charge(&mut self, bytes: usize) -> bool {
        if bytes > self.left {
            self.cut();
        }
        if !self.full {
            self.left -= bytes;
        }
        !self.full
    }

    fn push(&mut self, place: Option<Place>, content: Content) {
        self.blocks.push(Block { place, content });
    }

    fn heading(&mut self, place: Option<Place>, level: u8, text: &str) {
        let text = tidy(text);
        if !text.is_empty() && self.charge(text.len() + BLOCK) {
            let level = level.max(1);
            self.push(place, Content::Heading { level, text });
        }
    }

    fn text(&mut self, place: Option<Place>, text: &str) {
        let text = text.trim_end().trim_start_matches(['\n', '\r']);
        if !text.trim().is_empty() && self.charge(text.len() + BLOCK) {
            self.push(place, Content::Text(text.to_owned()));
        }
    }

    /// Say that there is a cell beyond the last column.
    fn note_far_cell(&mut self) {
        let beyond = format!("cells after column {COLUMNS} were left out");
        if !self.warnings.contains(&beyond) {
            self.warnings.push(beyond);
        }
    }

    /// Add a row to the table being read, if it holds text. `false` when the
    /// limit is reached.
    fn row<T: Into<Cell>>(
        &mut self,
        rows: &mut Rows,
        number: u32,
        cells: impl IntoIterator<Item = (u32, T)>,
    ) -> bool {
        let mut kept = Cells::new();
        let (mut width, mut bytes) = (0, 0);
        for (column, cell) in cells {
            let Cell { text, number } = cell.into();
            let text = tidy(&text);
            if text.is_empty() {
                continue;
            }
            if column > COLUMNS {
                self.note_far_cell();
                continue;
            }
            // The gaps are paid for too: one cell at the far right of a row
            // makes thousands of empty ones.
            width = width.max(column as usize);
            bytes += text.len();
            if bytes + width * CELL > self.left {
                self.cut();
                return false;
            }
            kept.push((column, Cell { text, number }));
        }
        if !kept.is_empty() && self.charge(bytes + width * CELL) {
            let above = rows.last().map(|(above, ..)| above.saturating_add(1));
            rows.push((number, above.is_some_and(|next| number > next), kept));
        }
        !self.full
    }

    /// Add the table of `rows`, without the columns before the first used one.
    fn table(&mut self, place: Option<Place>, rows: Rows, tall: Vec<Tall>) {
        let columns = rows
            .iter()
            .flat_map(|(.., cells)| cells.iter().map(|c| c.0));
        let Some(first_column) = columns.min() else {
            return;
        };
        let is_sheet = matches!(place, Some(Place::Sheet(_)));
        let rows = rows
            .into_iter()
            .map(|(number, is_apart, cells)| {
                let last = cells.iter().map(|(c, _)| *c).max().unwrap_or(first_column);
                let mut row = vec![String::new(); (last - first_column) as usize + 1];
                let (mut exact, mut texts) = (Vec::new(), Vec::new());
                for (column, cell) in cells {
                    let at = column - first_column;
                    if is_sheet && cell.number.is_none() && cell.text.parse::<f64>().is_ok() {
                        texts.push(at);
                    }
                    if let Some(value) = cell.number.filter(|n| n.is_finite()) {
                        let is_other = cell.text.parse() != Ok(value);
                        if is_other || cell.text.contains('.') || values::is_code(&cell.text) {
                            exact.push((at, value));
                        }
                    }
                    row[at as usize] = cell.text;
                }
                exact.sort_unstable_by_key(|(at, _)| *at);
                texts.sort_unstable();
                Row {
                    number,
                    is_apart,
                    cells: row,
                    exact,
                    texts,
                    copies: Vec::new(),
                }
            })
            .collect();
        let table = Table {
            first_column,
            rows,
            tall,
        };
        self.push(place, Content::Table(table));
    }
}

/// Gives the cells of a table their columns, where a cell that covers several
/// columns or rows moves those after it.
#[derive(Default)]
struct Grid {
    row: u32,
    column: u32,
    /// For each column, the first row it is free in.
    free_from: Vec<u32>,
    cells: usize,
    /// Columns passed or marked for all cells so far.
    steps: usize,
}

impl Grid {
    fn next_row(&mut self) {
        self.row = self.row.saturating_add(1);
        self.column = 0;
    }

    /// The column, from 1, of the next cell of this row. More columns than a
    /// table can have are not told apart.
    fn place(&mut self, columns: u32, rows: u32) -> u32 {
        // A few cells over all columns and rows would make each later one
        // cost thousands of steps. No real table needs as many as this; one
        // that does has its cells as if none covered a row below.
        self.cells += 1;
        let most = (1 << 20) + 64 * self.cells - self.steps;
        let row = self.row;
        let taken = self.free_from.iter().skip(self.column as usize);
        let taken = taken.take(most).take_while(|free| **free > row).count();
        self.steps += taken;
        let here = self.column + taken as u32;
        self.column = here.saturating_add(columns.max(1)).min(COLUMNS + 1);
        let end = self.column.min(COLUMNS) as usize;
        let width = end.saturating_sub(here as usize);
        if rows > 1 && width > 0 && width <= most - taken {
            self.steps += width;
            if self.free_from.len() < end {
                self.free_from.resize(end, 0);
            }
            self.free_from[here as usize..end].fill(row.saturating_add(rows));
        }
        here + 1
    }
}

/// `text` on one line, its runs of blanks as one space.
fn tidy(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for word in text.split_whitespace() {
        if !out.is_empty() {
            out.push(' ');
        }
        out.push_str(word);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn collector(text_bytes: usize) -> Collector {
        Collector::new(&Limits {
            text_bytes,
            ..Limits::default()
        })
    }

    #[test]
    fn a_reader_that_panics_or_hangs_costs_one_file() {
        let long = Duration::from_secs(60);
        let panicked = guarded::<()>(long, || panic!("bad table"));
        assert!(panicked.unwrap_err().to_string().contains("bad table"));

        let short = Duration::from_millis(20);
        let hung = guarded(short, move || {
            std::thread::sleep(Duration::from_secs(5));
            Ok(())
        });
        assert!(matches!(hung, Err(ReadError::TimedOut(_))));
        assert_eq!(guarded(long, || Ok(7)).unwrap(), 7);
    }

    #[test]
    fn the_text_limit_stops_with_one_warning() {
        let mut out = collector(2 * BLOCK + 10);
        out.text(None, "12345");
        out.text(None, "123456");
        out.text(None, "1");
        assert_eq!(out.blocks.len(), 1);
        assert!(out.full());
        assert_eq!(out.warnings.len(), 1);
        assert!(out.warnings[0].contains("210 bytes"));

        // Exactly the limit is not too much.
        let mut out = collector(BLOCK + 5);
        out.text(None, "12345");
        assert!(!out.full() && out.warnings.is_empty());
    }

    fn cell(column: u32, text: &str) -> (u32, Cell) {
        (column, text.into())
    }

    #[test]
    fn a_table_begins_at_its_first_used_column() {
        let mut out = collector(1000);
        let mut rows = Rows::new();
        assert!(out.row(
            &mut rows,
            2,
            vec![cell(1, " "), cell(3, "Name"), cell(4, "Room")]
        ));
        assert!(out.row(&mut rows, 3, Cells::new()));
        assert!(out.row(&mut rows, 5, vec![cell(4, "2\n04")]));
        out.table(None, rows, Vec::new());
        let row = |number, cells: &[&str]| Row {
            number,
            is_apart: number > 2,
            cells: cells.iter().map(|c| c.to_string()).collect(),
            exact: Vec::new(),
            texts: Vec::new(),
            copies: Vec::new(),
        };
        assert_eq!(
            out.blocks[0].content,
            Content::Table(Table {
                first_column: 3,
                rows: vec![row(2, &["Name", "Room"]), row(5, &["", "2 04"])],
                tall: Vec::new(),
            })
        );
    }

    #[test]
    fn a_cell_far_to_the_right_is_paid_for() {
        let mut out = collector(COLUMNS as usize * CELL * 2);
        let mut rows = Rows::new();
        assert!(out.row(&mut rows, 1, vec![cell(COLUMNS, "x")]));
        assert!(!out.row(&mut rows, 2, vec![cell(COLUMNS, "x")]));
        assert_eq!((rows.len(), out.warnings.len()), (1, 1));

        let mut out = collector(1000);
        let mut rows = Rows::new();
        assert!(out.row(&mut rows, 1, vec![cell(1, "a"), cell(COLUMNS + 1, "b")]));
        assert_eq!(rows, [(1, false, vec![cell(1, "a")])]);
        assert_eq!(out.warnings.len(), 1);
    }

    #[test]
    fn a_cell_over_several_rows_moves_those_below_it() {
        let mut grid = Grid::default();
        grid.next_row();
        assert_eq!(
            [grid.place(1, 3), grid.place(2, 2), grid.place(1, 1)],
            [1, 2, 4]
        );
        grid.next_row();
        assert_eq!([grid.place(1, 1), grid.place(1, 1)], [4, 5]);
        grid.next_row();
        assert_eq!([grid.place(1, 1), grid.place(1, 1)], [2, 3]);
        grid.next_row();
        assert_eq!(grid.place(1, 1), 1);
        for _ in 0..1000 {
            grid.place(1000, u32::MAX);
        }
        assert_eq!(grid.place(1, 1), COLUMNS + 2);
    }
}
