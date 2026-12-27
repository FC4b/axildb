//! The tables in documents: which rows are theirs, what their columns are
//! called, and what number or date each cell stands for.
//!
//! A table made for people has more in it than its rows: a title above, a
//! total below, a remark at the side. What is taken for one of these is left
//! out of the rows, and noted.

use std::collections::HashMap;
use std::ops::Range;
use std::path::Path;
use std::rc::Rc;

use unicode_normalization::UnicodeNormalization;

use super::cut::widest_of;
use super::values::{date, is_money, number, order_of, shown, Decimals, Number, Order};
use super::{words, Content, Document, FileKind, Place, Row};

/// Rows below a header that are looked at to tell whether it is one.
const LOOKED_AT: usize = 20;

/// Rows a note names, before it only counts the rest.
pub(super) const NAMED: usize = 5;

/// Totals that are kept in mind as the beginning of a next one.
const MARKS: usize = 20;

/// What a cell holds.
#[derive(Debug, Clone, PartialEq)]
pub(super) enum Value {
    Empty,
    /// With the place of its unit among those of the column.
    Number(f64, usize),
    /// `2025-03-14`, as [`date`] writes it.
    Date(String),
    Text,
}

pub(super) struct Column {
    pub(super) name: String,
    letter: String,
    pub(super) decimals: Decimals,
    pub(super) order: Order,
    pub(super) units: Vec<String>,
    /// Whether it has more dates than numbers.
    pub(super) is_dates: bool,
    /// For each row of the table.
    pub(super) values: Vec<Value>,
    pub(super) notes: Vec<String>,
}

pub(super) struct Table {
    /// `sales.xlsx, sheet May`.
    pub(super) source: String,
    pub(super) path: String,
    /// `May`, `table 2` or `slide 5`: which table of the file it is. Nothing
    /// for a CSV file, which is one.
    pub(super) part: String,
    /// The number of the row with the names of the columns.
    pub(super) header: Option<u32>,
    pub(super) columns: Vec<Column>,
    all: Rc<Vec<Row>>,
    /// Which of `all` are its rows. A total or a remark is none.
    rows: Vec<usize>,
    pub(super) notes: Vec<String>,
}

/// The tables of the document at `path`, with the names of their columns in
/// the row `header` if that is given.
pub(super) fn tables_of(path: &Path, document: Document, header: Option<u32>) -> Vec<Table> {
    let name = path.file_name().unwrap_or_default().to_string_lossy();
    let mut found = Vec::new();
    let mut number = 0;
    for block in document.blocks {
        let Content::Table(table) = block.content else {
            continue;
        };
        number += 1;
        let (part, source) = match block.place {
            Some(Place::Sheet(sheet)) => {
                let source = format!("{name}, sheet {sheet}");
                (sheet, source)
            }
            _ if document.kind == FileKind::Csv => (String::new(), name.to_string()),
            place => {
                let part = match place {
                    Some(Place::Slide(n)) => format!("slide {n}"),
                    _ => format!("table {number}"),
                };
                let source = format!("{name}, {part}");
                (part, source)
            }
        };
        let (first_column, all) = (table.first_column, Rc::new(table.rows));
        for (names, rows) in parts_of(&all, header) {
            let mut table = Table {
                source: source.clone(),
                path: path.display().to_string(),
                part: part.clone(),
                header: names.map(|at| all[at].number),
                columns: Vec::new(),
                all: all.clone(),
                rows: rows.collect(),
                notes: Vec::new(),
            };
            table.leave_out_remarks(names);
            table.read_columns(names, first_column);
            table.leave_out_totals();
            found.push(table);
        }
    }
    found
}

/// Each table among `rows`: the place of the row with the names of its
/// columns, if it has one, and the rows below it. An empty row in a sheet
/// parts two tables, if the next one begins with names of its own.
fn parts_of(rows: &[Row], header: Option<u32>) -> Vec<(Option<usize>, Range<usize>)> {
    if let Some(header) = header {
        let at = rows.partition_point(|row| row.number < header);
        return match rows.get(at) {
            Some(names) if names.number == header => vec![(Some(at), at + 1..rows.len())],
            _ => vec![(None, at..rows.len())],
        };
    }
    let end_of = |at: usize| {
        let gap = rows[at + 1..].iter().position(|row| row.is_apart);
        gap.map_or(rows.len(), |gap| at + 1 + gap)
    };
    let is_title = |row: &Row| {
        let mut texts = row.cells.iter().filter(|cell| !cell.is_empty());
        texts.next().is_some_and(|text| kind(text) == Kind::Text) && texts.next().is_none()
    };
    let mut parts: Vec<(Option<usize>, Range<usize>)> = Vec::new();
    let mut at = 0;
    while at < rows.len() {
        let mut end = end_of(at);
        let mut names = names_at(&rows[at..end], at > 0);
        if names.is_none() && end < rows.len() {
            // The empty row can be right below the names.
            let next = end_of(end);
            let below = names_at(&rows[at..next], at > 0);
            names = below.filter(|names| at + names + 1 == end);
            end = names.map_or(end, |_| next);
        }
        let names = names.map(|names| at + names);
        let rows_of = names.map_or(at, |names| names + 1)..end;
        match parts.last_mut() {
            // Without names of its own, it goes on with the table before.
            Some(last) if names.is_none() => last.1.end = end,
            // What stood before was no table, but the title of this one.
            Some(last) if last.0.is_none() && rows[last.1.clone()].iter().all(is_title) => {
                *last = (names, rows_of);
            }
            _ => parts.push((names, rows_of)),
        }
        at = end;
    }
    parts
}

/// The place of the row with the names of the columns. After an empty row
/// that has to be sure: a total or a remark can stand there as well.
fn names_at(rows: &[Row], must_be_sure: bool) -> Option<usize> {
    let widest = widest_of(rows)?;
    // Names can be missing over a column or two. Then the first row of values
    // is the widest.
    let above = widest.checked_sub(1).filter(|at| filled(&rows[*at]) > 1);
    let mut places = [Some(widest), above].into_iter().flatten();
    places.find(|at| match are_names(&rows[*at], &rows[at + 1..]) {
        Some(is_sure) => is_sure || !must_be_sure,
        None => false,
    })
}

/// Whether `row` can have the names of the columns of the rows `below`, and
/// whether it surely has: there is a name above numbers or dates.
fn are_names(row: &Row, below: &[Row]) -> Option<bool> {
    let below = &below[..below.len().min(LOOKED_AT)];
    if below.is_empty() {
        return None;
    }
    let mut is_sure = false;
    let named = row.cells.iter().enumerate();
    for (at, name) in named.filter(|(_, name)| !name.is_empty()) {
        let cells = below.iter().filter_map(|row| row.cells.get(at));
        let kinds: Vec<Kind> = cells.filter(|c| !c.is_empty()).map(|c| kind(c)).collect();
        let is_most = |own: &Kind| kinds.iter().filter(|k| *k == own).count() * 2 > kinds.len();
        let Some(most) = [Kind::Number, Kind::Date].into_iter().find(is_most) else {
            continue;
        };
        // `2024` above amounts is a name.
        let is_year = matches!(name.parse(), Ok(1900..=2100));
        match kind(name) == most {
            true if !is_year => return None,
            is_same => is_sure |= !is_same,
        }
    }
    Some(is_sure)
}

#[derive(Debug, Clone, Copy, PartialEq)]
enum Kind {
    Number,
    Date,
    Text,
}

fn kind(text: &str) -> Kind {
    let is_date = |order| date(text, order).is_some();
    let is_number = |decimals| number(text, decimals).is_some();
    if is_date(Order::Day) || is_date(Order::Month) {
        Kind::Date
    } else if is_number(Decimals::Point) || is_number(Decimals::Comma) {
        Kind::Number
    } else {
        Kind::Text
    }
}

fn filled(row: &Row) -> usize {
    row.cells.iter().filter(|cell| !cell.is_empty()).count()
}

/// `text` for comparing it: in small letters, and what is written in several
/// ways in one.
pub(super) fn fold(text: &str) -> String {
    let text: String = text.nfkc().flat_map(char::to_lowercase).collect();
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// The letter a sheet has for a column, counted from 1.
pub(super) fn letter(column: u32) -> String {
    let (mut rest, mut name) = (column, Vec::new());
    while rest > 0 {
        name.push(char::from(b'A' + ((rest - 1) % 26) as u8));
        rest = (rest - 1) / 26;
    }
    name.iter().rev().collect()
}

/// `row 7`, or `rows 7, 9 and 3 more`.
fn rows_named(numbers: &[u32]) -> String {
    let named: Vec<String> = numbers.iter().take(NAMED).map(u32::to_string).collect();
    let s = if numbers.len() == 1 { "" } else { "s" };
    let more = match numbers.len().saturating_sub(NAMED) {
        0 => String::new(),
        more => format!(" and {more} more"),
    };
    format!("row{s} {}{more}", named.join(", "))
}

/// What a row with a total is called, in the languages Axil's users are
/// likely to have files in. `Total 2025` and `Lyon Total` are meant too.
const TOTALS: &[&str] = &[
    "total",
    "totals",
    "subtotal",
    "sum", // English, Spanish, Portuguese
    "summe",
    "gesamt",
    "gesamtsumme",
    "insgesamt",
    "zwischensumme", // German
    "somme",
    "ensemble",
    "suma",
    "soma",
    "somma",
    "totale",
    "subtotale", // Romance languages
    "totaal",
    "subtotaal",
    "summa",
    "totalt",
    "yhteensä", // the north of Europe
    "razem",
    "ogółem",
    "celkem",
    "összesen",
    "ukupno",
    "σύνολο", // its middle and south
    "итого",
    "всего",
    "разом",
    "toplam",
    "المجموع",
    "الإجمالي",
    "סהכ", // and east
    "कुल",
    "योग",
    "รวม",
    "tổng",
    "tổng cộng",
    "jumlah", // south Asia
    "合计",
    "总计",
    "小计",
    "總計",
    "小計",
    "合計",
    "総計",
    "합계",
    "총계",
    "소계",
    "총합계",
];

/// What a row with an average is called.
const AVERAGES: &[&str] = &[
    "average",
    "avg",
    "mean",
    "durchschnitt",
    "mittelwert",
    "moyenne",
    "promedio",
    "media",
    "gemiddelde",
    "genomsnitt",
    "gennemsnit",
    "gjennomsnitt",
    "keskiarvo",
    "średnia",
    "průměr",
    "среднее",
    "середнє",
    "ortalama",
    "المتوسط",
    "ค่าเฉลี่ย",
    "rata-rata",
    "trung bình",
    "平均",
    "平均值",
    "평균",
];

/// What a row that isn't one of the table's own is, or is called.
#[derive(Debug, Clone, Copy, PartialEq)]
enum Sums {
    Total,
    Average,
}

/// What the words in a row say about it.
#[derive(Debug, Clone, Copy)]
struct Label {
    sums: Sums,
    /// Whether it is just the name for such a row.
    is_all: bool,
    /// The rows it needs above it, before its number can say that it is one.
    least: usize,
}

impl Table {
    pub(super) fn row(&self, at: usize) -> &Row {
        &self.all[self.rows[at]]
    }

    /// How many rows it has.
    pub(super) fn len(&self) -> usize {
        self.rows.len()
    }

    /// Leave out rows that only repeat the names, as on each page of a long
    /// list, and those with a single text: a remark, or a title for some rows.
    fn leave_out_remarks(&mut self, names: Option<usize>) {
        let all = &self.all;
        let names = names.map(|at| &all[at].cells);
        let widest = self.rows.iter().map(|at| filled(&all[*at])).max();
        let mut alone = Vec::new();
        self.rows.retain(|at| {
            let row = &all[*at];
            let mut texts = row.cells.iter().filter(|cell| !cell.is_empty());
            let first = texts.next().map_or(Kind::Text, |cell| kind(cell));
            let is_alone = widest > Some(2) && texts.next().is_none() && first == Kind::Text;
            if is_alone {
                alone.push(row.number);
            }
            !is_alone && names != Some(&row.cells)
        });
        if !alone.is_empty() {
            self.notes.push(format!(
                "{} left out: a single text and nothing else",
                rows_named(&alone)
            ));
        }
    }

    fn read_columns(&mut self, names: Option<usize>, first_column: u32) {
        let rows: Vec<&Row> = self.rows.iter().map(|at| &self.all[*at]).collect();
        let names: &[String] = names.map_or(&[], |at| &self.all[at].cells);
        let width = rows.iter().map(|row| row.cells.len()).max();
        let width = width.unwrap_or(0).max(names.len());
        // A column that doesn't say how its numbers are written is taken to
        // be as the others of the table.
        let votes: Vec<Votes> = (0..width).map(|at| Votes::of(&rows, at)).collect();
        // In a column of texts some can look like numbers.
        let of_numbers = votes.iter().filter(|own| own.numbers * 2 > own.filled);
        let all = of_numbers.fold(Votes::default(), Votes::and);
        let order = votes.iter().fold(Votes::default(), Votes::and).order();
        for (at, votes) in votes.into_iter().enumerate() {
            let letter = letter(first_column + at as u32);
            let name = names.get(at).filter(|name| !name.is_empty());
            let mut column = Column {
                name: name.unwrap_or(&letter).clone(),
                letter,
                decimals: votes
                    .decimals()
                    .or(all.decimals())
                    .or(votes.exact())
                    .or(all.exact())
                    .unwrap_or(Decimals::Point),
                order: votes.order().or(order).unwrap_or(Order::Day),
                units: Vec::new(),
                is_dates: false,
                values: Vec::new(),
                notes: Vec::new(),
            };
            let is_sure = (
                votes.decimals().or(all.decimals()).is_some(),
                votes.order().or(order).is_some(),
            );
            column.read(&rows, at, is_sure);
            self.columns.push(column);
        }
        // Two columns of the same name are told apart by their letters.
        let mut times: HashMap<String, usize> = HashMap::new();
        for column in &self.columns {
            *times.entry(fold(&column.name)).or_default() += 1;
        }
        for column in &mut self.columns {
            if times[&fold(&column.name)] > 1 {
                column.name = format!("{} ({})", column.name, column.letter);
            }
        }
    }

    /// Leave out the rows that sum up others. Added to those, they would
    /// count everything twice.
    fn leave_out_totals(&mut self) {
        let totals = self.totals();
        if totals.is_empty() {
            return;
        }
        for (what, why) in [
            ((Sums::Total, true), "a total of others"),
            ((Sums::Average, true), "an average of others"),
            (
                (Sums::Total, false),
                "called a total, but not the sum of the rows above",
            ),
            (
                (Sums::Average, false),
                "called an average, but not that of the rows above",
            ),
        ] {
            let rows = totals.iter().filter(|(_, own)| *own == what);
            let numbers: Vec<u32> = rows.map(|(at, _)| self.row(*at).number).collect();
            if !numbers.is_empty() {
                let rows = rows_named(&numbers);
                self.notes.push(format!("{rows} left out: {why}"));
            }
        }
        let kept = |at: usize| totals.binary_search_by_key(&at, |(at, _)| *at).is_err();
        let mut places = 0..self.rows.len();
        self.rows.retain(|_| places.next().is_some_and(kept));
        for column in &mut self.columns {
            let mut places = 0..column.values.len();
            column.values.retain(|_| places.next().is_some_and(kept));
        }
    }

    /// The places of the rows that sum up others, with what they are and
    /// whether they are right.
    ///
    /// Such a row has a name for it, or nothing but numbers and fewer cells
    /// than all before it. Its numbers are what the rows above come to: all of
    /// them, or those since another total.
    fn totals(&self) -> Vec<(usize, (Sums, bool))> {
        let names = Names::new();
        let columns = &self.columns;
        let is_share = |unit: usize, column: &Column| column.units[unit] == "%";
        let mut found = Vec::new();
        // The sum and the count of each column so far, and at each total.
        let mut so_far = vec![(0.0, 0usize); columns.len()];
        let mut marks = vec![so_far.clone()];
        let mut fewest = usize::MAX;
        for at in 0..self.rows.len() {
            let row = self.row(at);
            let numbers = columns.iter().enumerate().filter_map(|(i, column)| {
                let Value::Number(n, unit) = column.values[at] else {
                    return None;
                };
                Some((i, n, is_share(unit, column)))
            });
            let numbers: Vec<(usize, f64, bool)> = numbers.collect();
            let cells = filled(row);
            let label = self.label(at, &names).filter(|_| at > 0);
            let is_bare = at > 0 && cells < fewest && cells == numbers.len();
            if !numbers.is_empty() && (label.is_some() || is_bare) {
                let sums = label.map_or(Sums::Total, |label| label.sums);
                let least = label.map_or(2, |label| label.least);
                // Beside amounts, shares needn't add up: `growth` doesn't.
                let has_amounts = numbers.iter().any(|(.., is_share)| !is_share);
                let is_right = |mark: &Vec<(f64, usize)>| {
                    let (mut right, mut wrong) = (0, 0);
                    for (i, own, is_share) in &numbers {
                        if *is_share && has_amounts {
                            continue;
                        }
                        let count = so_far[*i].1 - mark[*i].1;
                        let sum = so_far[*i].0 - mark[*i].0;
                        let n = match sums {
                            Sums::Total => sum,
                            Sums::Average => sum / count.max(1) as f64,
                        };
                        let shown = row.cells.get(*i).map_or(0, |cell| places(cell, *own));
                        let near = 0.6 * 10f64.powi(-(shown as i32));
                        match count >= least && (n - own).abs() <= near.max(own.abs() * 1e-9) {
                            true => right += 1,
                            false => wrong += 1,
                        }
                    }
                    right > 0 && (label.is_some() || wrong == 0)
                };
                let is_right = marks.iter().any(is_right);
                let next = self.rows.get(at + 1);
                let is_last = next.is_none_or(|next| self.all[*next].is_apart);
                if is_right || (is_last && label.is_some_and(|label| label.is_all)) {
                    found.push((at, (sums, is_right)));
                    if sums == Sums::Total {
                        marks.push(so_far.clone());
                    }
                    // Totals of totals go back some, and to the beginning.
                    if marks.len() > MARKS {
                        marks.remove(1);
                    }
                    continue;
                }
            }
            for (i, own, _) in numbers {
                so_far[i] = (so_far[i].0 + own, so_far[i].1 + 1);
            }
            fewest = fewest.min(cells);
        }
        // The total can be the first row as well, above what it sums up.
        let is_on_top = self.len() > 2
            && self.row(0).cells.iter().any(|cell| {
                let name = names.find(cell, true);
                name == Some((Sums::Total, true))
            })
            && columns.iter().zip(&so_far).any(|(column, (sum, count))| {
                let Value::Number(own, _) = column.values[0] else {
                    return false;
                };
                *count > 2 && (sum - own - own).abs() <= own.abs() * 1e-9
            });
        if is_on_top {
            found.insert(0, (0, (Sums::Total, true)));
        }
        found
    }

    /// What the words in the row at `at` say it sums up, if they do.
    fn label(&self, at: usize, names: &Names) -> Option<Label> {
        let texts_of = |at: usize| {
            let cells = self.row(at).cells.iter().zip(&self.columns);
            cells.filter(move |(_, column)| match &column.values[at] {
                Value::Text => true,
                // `2024 total`
                Value::Number(_, unit) => !is_amount(&column.units[*unit]),
                _ => false,
            })
        };
        let mut texts = texts_of(at).map(|(cell, _)| cell);
        let first = texts.next()?;
        if let Some((sums, is_all)) = names.find(first, false) {
            // `Media` is an average in Rome, and a trade elsewhere.
            let is_media = sums == Sums::Average && fold(first) == "media";
            return Some(Label {
                sums,
                is_all: is_all && !is_media,
                least: match sums {
                    Sums::Total => 1,
                    Sums::Average => 2,
                },
            });
        }
        let place = texts
            .clone()
            .position(|cell| names.find(cell, true).is_some())?;
        let (sums, _) = names.find(texts.nth(place)?, true)?;
        // `North | Subtotal` below other rows of the north. Elsewhere it can
        // be a way to pay.
        let above = at.checked_sub(1)?;
        let begin = texts_of(at).map(|(cell, _)| cell).take(place + 1);
        let is_group = begin.eq(texts_of(above).map(|(cell, _)| cell).take(place + 1));
        Some(Label {
            sums,
            is_all: is_group,
            least: match (sums, is_group) {
                (Sums::Total, true) => 1,
                _ => 2,
            },
        })
    }

    /// The column called `name`, by its name or its letter.
    pub(super) fn find(&self, name: &str) -> Option<usize> {
        let wanted = fold(name);
        let is_named = |column: &Column| fold(&column.name) == wanted;
        let place = self.columns.iter().position(is_named);
        let place = place.or_else(|| self.columns.iter().position(|c| c.letter == name));
        // `unit_price` for `Unit price (€)`, if that can only be one.
        place.or_else(|| {
            let wanted = words::of(name);
            let names = self.columns.iter().map(|c| words::of(&c.name));
            let mut like_it = names.enumerate().filter(|(_, own)| *own == wanted);
            let first = like_it.next().filter(|_| !wanted.is_empty());
            first.filter(|_| like_it.next().is_none()).map(|(at, _)| at)
        })
    }
}

/// The names of [`TOTALS`] and [`AVERAGES`], as the word index has them.
struct Names {
    all: HashMap<String, Sums>,
    /// Words the longest has.
    longest: usize,
}

impl Names {
    fn new() -> Self {
        let totals = TOTALS.iter().map(|name| (words::of(name), Sums::Total));
        let averages = AVERAGES.iter().map(|name| (words::of(name), Sums::Average));
        let all: HashMap<String, Sums> = totals.chain(averages).collect();
        let longest = all.keys().map(|name| name.split(' ').count()).max();
        Self {
            longest: longest.unwrap_or(0),
            all,
        }
    }

    /// Which of them `cell` is, or begins or ends with unless it has to be
    /// `whole`; and whether it has nothing else.
    fn find(&self, cell: &str, whole: bool) -> Option<(Sums, bool)> {
        let text = words::of(cell);
        if let Some(sums) = self.all.get(&text) {
            return Some((*sums, true));
        }
        if whole {
            return None;
        }
        let ends = text.match_indices(' ').take(self.longest);
        let mut begins = ends.filter_map(|(at, _)| self.all.get(&text[..at]));
        let begin = begins.next().copied();
        let ends = || {
            let begins = text.rmatch_indices(' ').take(self.longest);
            let mut ends = begins.filter_map(|(at, _)| self.all.get(&text[at + 1..]));
            ends.next().copied()
        };
        begin.or_else(ends).map(|sums| (sums, false))
    }
}

/// How many cells of a column can be read in one way only, for each way.
#[derive(Debug, Default, Clone, Copy)]
struct Votes {
    point: usize,
    comma: usize,
    /// The same of cells whose number the file has. These are shown as the
    /// program does it, whatever a person has typed beside them.
    exact_point: usize,
    exact_comma: usize,
    day: usize,
    month: usize,
    filled: usize,
    numbers: usize,
}

impl Votes {
    fn of(rows: &[&Row], at: usize) -> Self {
        let mut votes = Self::default();
        for row in rows {
            let Some(cell) = row.cells.get(at).filter(|cell| !cell.is_empty()) else {
                continue;
            };
            votes.filled += 1;
            let exact = exact(row, at);
            if exact.is_none() && cell.bytes().all(|b| b.is_ascii_digit()) {
                votes.numbers += 1;
                continue;
            }
            let ways = [Decimals::Point, Decimals::Comma].map(|way| number(cell, way));
            votes.numbers += usize::from(exact.is_some() || ways.iter().any(Option::is_some));
            let only = match &ways {
                [Some(_), None] => Some(Decimals::Point),
                [None, Some(_)] => Some(Decimals::Comma),
                [Some(a), Some(b)] if a.value != b.value => {
                    exact.and_then(|n| Some(meant(cell, n)?.1))
                }
                _ => None,
            };
            match (only, exact) {
                (Some(Decimals::Point), None) => votes.point += 1,
                (Some(Decimals::Comma), None) => votes.comma += 1,
                (Some(Decimals::Point), Some(_)) => votes.exact_point += 1,
                (Some(Decimals::Comma), Some(_)) => votes.exact_comma += 1,
                (None, _) => match order_of(cell).filter(|_| exact.is_none()) {
                    Some(Order::Day) => votes.day += 1,
                    Some(Order::Month) => votes.month += 1,
                    None => {}
                },
            }
        }
        votes
    }

    fn and(self, other: &Self) -> Self {
        Self {
            point: self.point + other.point,
            comma: self.comma + other.comma,
            exact_point: self.exact_point + other.exact_point,
            exact_comma: self.exact_comma + other.exact_comma,
            day: self.day + other.day,
            month: self.month + other.month,
            filled: self.filled + other.filled,
            numbers: self.numbers + other.numbers,
        }
    }

    fn decimals(&self) -> Option<Decimals> {
        // As many of each: the point, as programs write it.
        more_of((self.point, Decimals::Point), (self.comma, Decimals::Comma))
    }

    fn exact(&self) -> Option<Decimals> {
        let point = (self.exact_point, Decimals::Point);
        more_of(point, (self.exact_comma, Decimals::Comma))
    }

    fn order(&self) -> Option<Order> {
        more_of((self.day, Order::Day), (self.month, Order::Month))
    }
}

/// What there is more of, the first between equals, or nothing if there is
/// none of both.
fn more_of<T>(first: (usize, T), second: (usize, T)) -> Option<T> {
    let (count, what) = if second.0 > first.0 { second } else { first };
    (count > 0).then_some(what)
}

/// The number the file has for a cell, whatever it shows.
fn exact(row: &Row, at: usize) -> Option<f64> {
    let place = row.exact.binary_search_by_key(&(at as u32), |(at, _)| *at);
    place.ok().map(|place| row.exact[place].1)
}

/// Whether there is nothing to find out about how `cell` is written.
fn is_exact(row: &Row, at: usize, cell: &str) -> bool {
    cell.bytes().all(|b| b.is_ascii_digit()) || exact(row, at).is_some()
}

/// What `cell` shows, and how, where the file has `n` for it: `12 %` for 0.12.
fn meant(cell: &str, n: f64) -> Option<(Number, Decimals)> {
    let found = shown(cell, n)?;
    match found.0.unit == "%" {
        true => shown(cell, n * 100.0),
        false => Some(found),
    }
}

/// How many decimals `cell` shows, where its number is `n`.
fn places(cell: &str, n: f64) -> usize {
    let sign = shown(cell, n).map(|(_, decimals)| decimals.sign());
    let after = sign.and_then(|sign| cell.rsplit_once(sign));
    let after = after.map_or("", |(_, after)| after);
    after.bytes().take_while(u8::is_ascii_digit).count()
}

impl Column {
    /// Read the cells at `at` of `rows`. Where `is_sure` says that nothing
    /// told how numbers and dates are written, and that matters, it is noted.
    fn read(&mut self, rows: &[&Row], at: usize, is_sure: (bool, bool)) {
        let none = String::new();
        let mut units = HashMap::new();
        for row in rows {
            let cell = row.cells.get(at).unwrap_or(&none);
            let value = self.value(row, at, cell, &mut units);
            self.values.push(value);
        }
        // `5 kg` and `7 kg` are numbers; `12 May` and `3 June` are not.
        let others = self.units.iter().filter(|unit| !is_amount(unit));
        if others.count() > 1 {
            let units = &self.units;
            for value in &mut self.values {
                if matches!(value, Value::Number(_, unit) if !is_amount(&units[*unit])) {
                    *value = Value::Text;
                }
            }
        }
        self.settle_dates(rows, at);
        let cells = rows.iter().filter_map(|row| {
            let cell = row.cells.get(at)?;
            (!is_exact(row, at, cell)).then_some(cell)
        });
        for cell in cells {
            if !is_sure.0 && self.notes.is_empty() {
                let both = number(cell, Decimals::Point).zip(number(cell, Decimals::Comma));
                if let Some((point, _)) = both.filter(|(a, b)| a.value != b.value) {
                    let read = point.value;
                    self.notes.push(format!(
                        "{}: nothing tells whether {cell} has decimals; it was read as {read}",
                        self.name
                    ));
                }
            }
            if !is_sure.1 && self.notes.is_empty() {
                let both = date(cell, Order::Day).zip(date(cell, Order::Month));
                if let Some((day, _)) = both.filter(|(a, b)| a != b) {
                    self.notes.push(format!(
                        "{}: nothing tells whether the day or the month is first in {cell}; it \
                         was read as {day}",
                        self.name
                    ));
                }
            }
        }
    }

    /// Tell the dates from what only looks like one, or doesn't.
    fn settle_dates(&mut self, rows: &[&Row], at: usize) {
        let count = |is_it: fn(&Value) -> bool| self.values.iter().filter(|v| is_it(v)).count();
        let filled = count(|value| *value != Value::Empty);
        let dates = count(|value| matches!(value, Value::Date(_)));
        let numbers = count(|value| matches!(value, Value::Number(..)));
        self.is_dates = dates > numbers;
        for (value, row) in self.values.iter_mut().zip(rows) {
            match value {
                // `Mart 2025` between other shops is one of them.
                Value::Date(date) if date.len() == 7 && dates * 2 <= filled => {
                    if row.cells[at].contains(char::is_alphabetic) {
                        *value = Value::Text;
                    }
                }
                // `2025` between days is a year.
                Value::Number(n, _) if self.is_dates => {
                    let cell = &row.cells[at];
                    if cell.len() == 4 && (1000.0..3000.0).contains(n) {
                        *value = Value::Date(cell.clone());
                    }
                }
                _ => {}
            }
        }
    }

    fn value(
        &mut self,
        row: &Row,
        at: usize,
        cell: &str,
        units: &mut HashMap<String, usize>,
    ) -> Value {
        if cell.is_empty() {
            return Value::Empty;
        }
        let exact = exact(row, at);
        // Most numbers are plain ones.
        let is_plain = cell.len() < 16 && cell.bytes().all(|b| b.is_ascii_digit());
        if let Some(n) = (is_plain && exact.is_none())
            .then(|| cell.parse().ok())
            .flatten()
        {
            return Value::Number(n, self.unit("", units));
        }
        if let Some(date) = date(cell, self.order) {
            return Value::Date(date);
        }
        let shown = match exact {
            Some(n) => meant(cell, n).map(|(shown, _)| shown),
            None => number(cell, self.decimals),
        };
        let unit = shown.as_ref().map_or("", |shown| &shown.unit);
        match (exact, &shown) {
            (Some(n), _) if unit == "%" => Value::Number(n * 100.0, self.unit(unit, units)),
            (Some(n), _) => Value::Number(n, self.unit(unit, units)),
            (None, Some(shown)) => Value::Number(shown.value, self.unit(unit, units)),
            (None, None) => Value::Text,
        }
    }

    /// The place of `unit`, which is added if it is new.
    fn unit(&mut self, unit: &str, places: &mut HashMap<String, usize>) -> usize {
        if let Some(place) = places.get(unit) {
            return *place;
        }
        self.units.push(unit.to_owned());
        places.insert(unit.to_owned(), self.units.len() - 1);
        self.units.len() - 1
    }
}

/// Whether two of these can't be added, while `kg` beside `m` means that the
/// column has no numbers at all.
pub(super) fn is_amount(unit: &str) -> bool {
    unit.is_empty() || unit == "%" || is_money(unit)
}

#[cfg(test)]
mod tests {
    use super::super::{Block, Table as Rows};
    use super::*;

    fn table(rows: Vec<Row>) -> Table {
        let blocks = vec![Block {
            place: Some(Place::Sheet("S".into())),
            content: Content::Table(Rows {
                first_column: 2,
                rows,
            }),
        }];
        let document = Document {
            kind: FileKind::Spreadsheet,
            title: None,
            blocks,
            warnings: Vec::new(),
        };
        tables_of(Path::new("a.xlsx"), document, None).remove(0)
    }

    fn row(number: u32, cells: &[&str], exact: &[(u32, f64)]) -> Row {
        Row {
            number,
            is_apart: false,
            cells: cells.iter().map(|cell| cell.to_string()).collect(),
            exact: exact.to_vec(),
        }
    }

    #[test]
    fn the_exact_number_counts_and_not_the_one_that_is_shown() {
        let table = table(vec![
            row(1, &["City", "Sum", "Part", "Day"], &[]),
            row(
                2,
                &["Kiel", "962", "13%", "2026-05-04"],
                &[(1, 961.56), (2, 0.125), (3, 46146.0)],
            ),
            row(
                3,
                &["Lund", "1.2E+03", "7%", "2026-05-05"],
                &[(1, 1234.0), (2, 0.07), (3, 46147.0)],
            ),
        ]);
        let values = |at: usize| &table.columns[at].values[..];
        assert_eq!(
            values(1),
            [Value::Number(961.56, 0), Value::Number(1234.0, 0)]
        );
        let [Value::Number(a, unit), Value::Number(b, _)] = values(2) else {
            panic!("{:?}", values(2));
        };
        assert_eq!((*a, table.columns[2].units[*unit].as_str()), (12.5, "%"));
        assert!((b - 7.0).abs() < 1e-9);
        assert_eq!(values(3)[0], Value::Date("2026-05-04".into()));
        assert_eq!(
            (table.header, table.columns[0].letter.as_str()),
            (Some(1), "B")
        );
    }

    #[test]
    fn a_sheet_shows_its_numbers_as_its_country_does() {
        let table = table(vec![
            row(1, &["Ort", "Umsatz", "Anteil", "Preis"], &[]),
            row(
                2,
                &["Kiel", "1.234,57", "12,5 %", "1.234,50 €"],
                &[(1, 1234.567), (2, 0.125), (3, 1234.5)],
            ),
            row(
                3,
                &["Bonn", "2.000", "1.200 %", "500,50 $"],
                &[(1, 2000.0), (2, 12.0), (3, 500.5)],
            ),
            // Typed as a text, beside numbers the file knows.
            row(4, &["Jena", "3,5", "7,5 %", "10.5"], &[(3, 10.5)]),
        ]);
        let read = |at: usize| {
            let column = &table.columns[at];
            let value = |value: &Value| match value {
                Value::Number(n, unit) => (*n, column.units[*unit].clone()),
                other => panic!("{other:?}"),
            };
            column.values.iter().map(value).collect::<Vec<_>>()
        };
        let of = |unit: &str, numbers: [f64; 3]| numbers.map(|n| (n, unit.to_string())).to_vec();
        assert_eq!(read(1), of("", [1234.567, 2000.0, 3.5]));
        assert_eq!(read(2), of("%", [12.5, 1200.0, 7.5]));
        let prices = [(1234.5, "€"), (500.5, "$"), (10.5, "")];
        assert_eq!(read(3), prices.map(|(n, unit)| (n, unit.to_string())));
        assert_eq!(table.columns[1].decimals, Decimals::Comma);
    }

    #[test]
    fn letters_go_on_after_z() {
        let named = [1, 26, 27, 52, 703, 16384].map(letter);
        assert_eq!(named, ["A", "Z", "AA", "AZ", "AAA", "XFD"]);
    }
}
