//! The tables in documents: which rows are theirs, what their columns are
//! called, and what number or date each cell stands for.
//!
//! A table made for people has more in it than its rows: a title above, a
//! total below, a remark at the side. What is taken for one of these is left
//! out of the rows, and noted.

use std::collections::{HashMap, HashSet};
use std::ops::Range;
use std::path::Path;
use std::rc::Rc;

use unicode_normalization::UnicodeNormalization;

use super::cut::widest_of;
use super::values::{date, is_money, number, order_of, shown, Decimals, Number, Order, TIME};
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
    /// How many numbers it has.
    numbers: usize,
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
    /// What the cells of each of them stand for, up to its last one.
    values: Vec<Vec<Value>>,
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
        for Part {
            names,
            rows,
            above,
            doubtful,
            ..
        } in parts_of(&all, header)
        {
            let mut table = Table {
                source: source.clone(),
                path: path.display().to_string(),
                part: part.clone(),
                header: names.map(|at| all[at].number),
                columns: Vec::new(),
                all: all.clone(),
                rows: rows.collect(),
                values: Vec::new(),
                notes: Vec::new(),
            };
            if !above.is_empty() {
                table.notes.push(format!(
                    "{} left out: above the names of the columns",
                    rows_named(&above)
                ));
            }
            if !doubtful.is_empty() {
                table.notes.push(format!(
                    "{} counted as one of the rows, but could be the names of another table",
                    rows_named(&doubtful)
                ));
            }
            table.leave_out_remarks(names);
            table.read_columns(names, first_column);
            table.leave_out_totals();
            found.push(table);
        }
    }
    found
}

/// One table among the rows of a sheet.
struct Part {
    /// The place of the row with the names of its columns.
    names: Option<usize>,
    rows: Range<usize>,
    /// Whether it has nothing but single texts.
    is_title: bool,
    /// The numbers of rows above the names that have more than such a text.
    above: Vec<u32>,
    /// The numbers of rows after an empty one that could be names as well.
    doubtful: Vec<u32>,
}

/// Each table among `rows`. An empty row in a sheet parts two tables, if the
/// next one begins with names of its own.
fn parts_of(rows: &[Row], header: Option<u32>) -> Vec<Part> {
    let part = |names, rows| Part {
        names,
        rows,
        is_title: false,
        above: Vec::new(),
        doubtful: Vec::new(),
    };
    if let Some(header) = header {
        let at = rows.partition_point(|row| row.number < header);
        return match rows.get(at) {
            Some(names) if names.number == header => vec![part(Some(at), at + 1..rows.len())],
            _ => vec![part(None, at..rows.len())],
        };
    }
    let end_of = |at: usize| {
        let gap = rows[at + 1..].iter().position(|row| row.is_apart);
        gap.map_or(rows.len(), |gap| at + 1 + gap)
    };
    let is_text_alone = |row: &Row| {
        let mut texts = row.cells.iter().filter(|cell| !cell.is_empty());
        texts.next().is_some_and(|text| kind(text) == Kind::Text) && texts.next().is_none()
    };
    let mut parts: Vec<Part> = Vec::new();
    let mut at = 0;
    while at < rows.len() {
        let mut end = end_of(at);
        let is_title = rows[at..end].iter().all(is_text_alone);
        let is_below_title = parts.last().is_none_or(|last| last.is_title);
        let mut names = match is_title && end < rows.len() {
            true => None,
            false => names_at(&rows[at..end], !is_below_title),
        };
        if names.is_none() && end < rows.len() {
            // The empty row can be right below the names. But between titles
            // there can be one as well.
            let next = end_of(end);
            let are_titles =
                is_title && next < rows.len() && rows[end..next].iter().all(is_text_alone);
            let below = match are_titles {
                true => None,
                false => names_at(&rows[at..next], !is_below_title),
            };
            names = below.filter(|names| at + names + 1 == end);
            end = names.map_or(end, |_| next);
        }
        let is_doubtful = names.is_none() && names_at(&rows[at..end], false) == Some(0);
        let names = names.map(|names| at + names);
        let rows_of = names.map_or(at, |names| names + 1)..end;
        let above = names.map_or(at..at, |names| at..names);
        let above = above.filter(|at| filled(&rows[*at]) > 1);
        let above: Vec<u32> = above.map(|at| rows[at].number).collect();
        match parts.last_mut() {
            // Without names of its own, it goes on with the table before.
            Some(last) if names.is_none() => {
                last.rows.end = end;
                last.is_title &= is_title;
                last.doubtful.extend(is_doubtful.then_some(rows[at].number));
            }
            // What stood before was no table, but the title of this one.
            Some(last) if last.is_title => {
                *last = Part {
                    above,
                    ..part(names, rows_of)
                }
            }
            _ => parts.push(Part {
                is_title: is_title && names.is_none(),
                above,
                ..part(names, rows_of)
            }),
        }
        at = end;
    }
    parts
}

/// The place of the row with the names of the columns. After an empty row
/// that has to be sure: a total or a remark can stand there as well.
fn names_at(rows: &[Row], must_be_sure: bool) -> Option<usize> {
    // Names can be missing over a column or two, and a remark beside a row of
    // values makes it the widest. So the names are there or above.
    let widest = widest_of(rows)?;
    let is_name = |at: usize| are_names(&rows[at], &rows[at + 1..]);
    if is_name(widest) == Some(true) {
        return Some(widest);
    }
    let mut above: Vec<usize> = (0..widest).filter(|at| filled(&rows[*at]) > 1).collect();
    above.sort_by_key(|at| std::cmp::Reverse(filled(&rows[*at])));
    let sure = above.iter().copied().find(|at| is_name(*at) == Some(true));
    if sure.is_some() || must_be_sure {
        return sure;
    }
    // Nothing but texts: the first row that isn't `Source: harbour`.
    let has_names = |row: &Row| {
        let mut cells = row.cells.iter();
        cells.all(|cell| kind(cell) == Kind::Text && !cell.ends_with(':'))
    };
    above.sort_unstable();
    above.push(widest);
    let named = above.iter().copied().filter(|at| has_names(&rows[*at]));
    let mut places = named.chain([widest]);
    places.find(|at| is_name(*at).is_some())
}

/// Whether `row` can have the names of the columns of the rows `below`, and
/// whether it surely has: there is a name above numbers or dates.
fn are_names(row: &Row, below: &[Row]) -> Option<bool> {
    let below = &below[..below.len().min(LOOKED_AT)];
    if below.is_empty() {
        return None;
    }
    let mut is_sure = false;
    let mut years: Vec<i32> = Vec::new();
    let named = row.cells.iter().enumerate();
    for (at, name) in named.filter(|(_, name)| !name.is_empty()) {
        let cells = below.iter().filter_map(|row| row.cells.get(at));
        let cells = cells.filter(|cell| !cell.is_empty());
        let kinds: Vec<Kind> = cells.clone().map(|cell| kind(cell)).collect();
        let is_most = |own: &Kind| kinds.iter().filter(|k| *k == own).count() * 2 > kinds.len();
        let Some(most) = [Kind::Number, Kind::Date].into_iter().find(is_most) else {
            continue;
        };
        // `2024` above amounts is a name.
        let year = |cell: &str| cell.parse().ok().filter(|n| (1900..=2100).contains(n));
        match (kind(name) == most, year(name)) {
            (false, _) => is_sure = true,
            (true, None) => return None,
            (true, Some(_)) if cells.clone().all(|cell| year(cell).is_some()) => {}
            (true, Some(year)) => years.push(year),
        }
    }
    // One can be a number as those below, `2023` beside `2024` is a name.
    let are_in_order = |step: i32| years.windows(2).all(|two| two[1] - two[0] == step);
    Some(is_sure || (years.len() > 1 && (are_in_order(1) || are_in_order(-1))))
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

/// The place of a row that sums up others, what it is, and whether it is right.
type Summed = (usize, (Sums, bool));

/// What the words in a row say about it.
#[derive(Debug, Clone, Copy)]
struct Label {
    sums: Sums,
    /// Whether it is just the name for such a row.
    is_all: bool,
    /// Whether it is what the row is called, and no word somewhere in it.
    is_name: bool,
    /// The rows it needs above it, before its number can say that it is one.
    least: usize,
}

impl Table {
    pub(super) fn row(&self, at: usize) -> &Row {
        &self.all[self.rows[at]]
    }

    /// What the cell of the row at `at` in `column` stands for.
    pub(super) fn value(&self, at: usize, column: usize) -> &Value {
        self.values[at].get(column).unwrap_or(&Value::Empty)
    }

    /// Whether a value of `column` is as `is_it` says.
    pub(super) fn has(&self, column: usize, is_it: fn(&Value) -> bool) -> bool {
        (0..self.len()).any(|at| is_it(self.value(at, column)))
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
        // Which rows have something in each column: a table can be as wide as
        // one of its rows, while the others have a cell or two.
        let mut filled: Vec<Vec<u32>> = vec![Vec::new(); width];
        for (at, row) in (0..).zip(&rows) {
            let cells = row.cells.iter().zip(&mut filled);
            let cells = cells.filter(|(cell, _)| !cell.is_empty());
            cells.for_each(|(_, filled)| filled.push(at));
        }
        let cells_of = |filled: &[u32], at: usize| -> Vec<(&Row, &str)> {
            let own = filled.iter().map(|row| rows[*row as usize]);
            own.map(|row| (row, row.cells[at].as_str())).collect()
        };
        let empty = rows.iter().map(|row| vec![Value::Empty; row.cells.len()]);
        let mut values: Vec<Vec<Value>> = empty.collect();
        // A column that doesn't say how its numbers are written is taken to
        // be as the others of the table.
        let votes = filled.iter().enumerate();
        let votes = votes.map(|(at, filled)| Votes::of(&cells_of(filled, at), at));
        let votes: Vec<Votes> = votes.collect();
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
                numbers: 0,
                notes: Vec::new(),
            };
            let is_sure = (
                votes.decimals().or(all.decimals()).is_some(),
                votes.order().or(order).is_some(),
            );
            let read = column.read(&cells_of(&filled[at], at), at, is_sure);
            for (row, value) in filled[at].iter().zip(read) {
                values[*row as usize][at] = value;
            }
            self.columns.push(column);
        }
        self.values = values;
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
        let (totals, counted) = self.totals();
        if !counted.is_empty() {
            let numbers: Vec<u32> = counted.iter().map(|at| self.row(*at).number).collect();
            self.notes.push(format!(
                "{} counted, though called a total: not the sum of other rows",
                rows_named(&numbers)
            ));
        }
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
        let mut places = 0..self.values.len();
        self.values.retain(|_| places.next().is_some_and(kept));
    }

    /// The places of the rows that sum up others, with what they are and
    /// whether they are right, and of rows that only have such a name.
    ///
    /// Such a row has a name for it, or nothing but numbers and fewer cells
    /// than all before it. Its numbers are what the rows above come to: all of
    /// them, or those since another total; or what the rows below it do.
    fn totals(&self) -> (Vec<Summed>, Vec<usize>) {
        let names = Names::new();
        let mut found = Vec::new();
        // Rows with the name of a total that isn't that of the rows above.
        let mut open: Vec<(usize, Label)> = Vec::new();
        // The sum and the count of each column so far, and at each total. Only
        // of those with two numbers: one alone sums up nothing.
        let several = self.columns.iter().enumerate();
        let several = several.filter(|(_, column)| column.numbers > 1);
        let places: HashMap<usize, usize> = several.map(|(i, _)| i).zip(0..).collect();
        let mut so_far = vec![(0.0, 0usize); places.len()];
        let mut marks = vec![so_far.clone()];
        let mut fewest = usize::MAX;
        for at in 0..self.rows.len() {
            let numbers = self.numbers(at);
            let cells = filled(self.row(at));
            let label = self.label(at, &names);
            let is_bare = cells < fewest && cells == numbers.len();
            if at > 0 && !numbers.is_empty() && (label.is_some() || is_bare) {
                let is_right = marks.iter().any(|mark| {
                    self.comes_to(at, label, |i| match places.get(&i) {
                        Some(i) => (so_far[*i].0 - mark[*i].0, so_far[*i].1 - mark[*i].1),
                        None => (0.0, 0),
                    })
                });
                let next = self.rows.get(at + 1);
                let is_last = next.is_none_or(|next| self.all[*next].is_apart);
                if is_right || (is_last && label.is_some_and(|label| label.is_all)) {
                    let sums = label.map_or(Sums::Total, |label| label.sums);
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
            if let Some(label) = label.filter(|label| label.is_name && !numbers.is_empty()) {
                open.push((at, label));
                if at == 0 {
                    // Below a total of all, the next ones begin anew.
                    marks.push(so_far.clone());
                    for (i, own, _) in &numbers {
                        if let Some(i) = places.get(i) {
                            marks[1][*i] = (*own, 1);
                        }
                    }
                }
            }
            for (i, own, _) in numbers {
                if let Some(i) = places.get(&i) {
                    so_far[*i] = (so_far[*i].0 + own, so_far[*i].1 + 1);
                }
            }
            fewest = fewest.min(cells);
        }
        let counted = self.totals_above(open, &mut found);
        (found, counted)
    }

    /// Find the totals that stand above the rows they sum up, among those that
    /// are `open`. Returns the rest.
    fn totals_above(&self, open: Vec<(usize, Label)>, found: &mut Vec<Summed>) -> Vec<usize> {
        let mut out: HashSet<usize> = found.iter().map(|(at, _)| *at).collect();
        let is_out: HashSet<usize> = open.iter().map(|(at, _)| *at).chain(out.clone()).collect();
        let sums_of = |rows: Range<usize>, out: &HashSet<usize>| {
            let mut sums: HashMap<usize, (f64, usize)> = HashMap::new();
            for at in rows.filter(|at| !out.contains(at)) {
                for (i, n, _) in self.numbers(at) {
                    let sum = sums.entry(i).or_default();
                    *sum = (sum.0 + n, sum.1 + 1);
                }
            }
            sums
        };
        let comes_to = |at: usize, label: Label, sums: HashMap<usize, (f64, usize)>| {
            self.comes_to(at, Some(label), |i| {
                sums.get(&i).copied().unwrap_or_default()
            })
        };
        let before = found.len();
        let mut rest = Vec::new();
        for (n, (at, label)) in open.iter().enumerate().rev() {
            let end = (at + 1..self.len()).find(|at| is_out.contains(at));
            let end = end.unwrap_or(self.len());
            let is_right = comes_to(*at, *label, sums_of(at + 1..end, &out))
                // The first can be that of all others.
                || (n == 0 && comes_to(*at, *label, sums_of(at + 1..self.len(), &out)));
            match is_right {
                true => {
                    out.insert(*at);
                    found.push((*at, (Sums::Total, true)));
                }
                false => rest.push(*at),
            }
        }
        if found.len() > before {
            // Without them, one below can be right after all.
            let wrong = found
                .iter_mut()
                .filter(|(_, own)| *own == (Sums::Total, false));
            for (at, own) in wrong.take(MARKS) {
                let label = Label {
                    sums: Sums::Total,
                    is_all: true,
                    is_name: true,
                    least: 1,
                };
                own.1 = comes_to(*at, label, sums_of(0..*at, &out));
            }
            found.sort_unstable_by_key(|(at, _)| *at);
        }
        rest.reverse();
        rest
    }

    /// The numbers of the row at `at`, with the places of their columns, and
    /// whether they are shares.
    fn numbers(&self, at: usize) -> Vec<(usize, f64, bool)> {
        let values = self.values[at].iter().enumerate();
        let numbers = values.filter_map(|(i, value)| match value {
            Value::Number(n, unit) => Some((i, *n, self.columns[i].units[*unit] == "%")),
            _ => None,
        });
        numbers.collect()
    }

    /// Whether the numbers of the row at `at` are what others come to, whose
    /// sum and count `sums` has for each column.
    fn comes_to(
        &self,
        at: usize,
        label: Option<Label>,
        sums: impl Fn(usize) -> (f64, usize),
    ) -> bool {
        let (what, least) = label.map_or((Sums::Total, 2), |label| (label.sums, label.least));
        let numbers = self.numbers(at);
        // Beside amounts, shares needn't add up: `growth` doesn't.
        let has_amounts = numbers.iter().any(|(.., is_share)| !is_share);
        let (mut right, mut weak, mut wrong, mut most) = (0, 0, 0, 0);
        for (i, own, _) in numbers
            .iter()
            .filter(|(.., is_share)| !(*is_share && has_amounts))
        {
            let (sum, count) = sums(*i);
            let n = match what {
                Sums::Total => sum,
                Sums::Average => sum / count.max(1) as f64,
            };
            let cell = self.row(at).cells.get(*i);
            let shown = cell.map_or(0, |cell| places(cell, *own));
            let near = (0.6 * 10f64.powi(-(shown as i32))).max(own.abs() * 1e-9);
            // `3` after 1 and 2 can be the number of the row.
            let count_of_all = count as f64;
            let is_running =
                *own == count_of_all + 1.0 && sum == count_of_all * (count_of_all + 1.0) / 2.0;
            if count < least || (n - own).abs() > near {
                wrong += 1;
            } else if *own == 0.0 || is_running {
                weak += 1;
            } else {
                right += 1;
                most = most.max(count);
            }
        }
        match (label, wrong) {
            (Some(_), 0) => right + weak > 0,
            // The price beside a sum is an average, if anything. But a single
            // row above has many a number again.
            (Some(_), _) => right > 0 && most > 1,
            (None, wrong) => right > 0 && wrong == 0,
        }
    }

    /// What the words in the row at `at` say it sums up, if they do.
    fn label(&self, at: usize, names: &Names) -> Option<Label> {
        let texts_of = |at: usize| {
            let cells = self.row(at).cells.iter().enumerate();
            cells.filter(move |(i, _)| match self.value(at, *i) {
                Value::Text => true,
                // `2024 total`
                Value::Number(_, unit) => !is_amount(&self.columns[*i].units[*unit]),
                _ => false,
            })
        };
        let mut texts = texts_of(at).map(|(_, cell)| cell);
        let first = texts.next()?;
        if let Some((sums, is_all)) = names.find(first, false) {
            // `Media` is an average in Rome, and a trade elsewhere.
            let is_media = sums == Sums::Average && fold(first) == "media";
            return Some(Label {
                sums,
                is_all: is_all && !is_media,
                is_name: sums == Sums::Total,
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
        let begin = texts_of(at).map(|(_, cell)| cell).take(place + 1);
        let is_group = begin.eq(texts_of(above).map(|(_, cell)| cell).take(place + 1));
        Some(Label {
            sums,
            is_all: is_group,
            is_name: is_group && sums == Sums::Total,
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
    /// Of the `cells` at `at` of their rows.
    fn of(cells: &[(&Row, &str)], at: usize) -> Self {
        let mut votes = Self::default();
        for (row, cell) in cells {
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
                (None, _) => match order_of(cell) {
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
    if cell.contains(':') {
        // A minute is more than a hundredth of an hour.
        return 2;
    }
    let sign = shown(cell, n).map(|(_, decimals)| decimals.sign());
    let after = sign.and_then(|sign| cell.rsplit_once(sign));
    let after = after.map_or("", |(_, after)| after);
    after.bytes().take_while(u8::is_ascii_digit).count()
}

impl Column {
    /// Read `cells`, which are those at `at` of their rows. Where `is_sure`
    /// says that nothing told how numbers and dates are written, and that
    /// matters, it is noted.
    fn read(&mut self, cells: &[(&Row, &str)], at: usize, is_sure: (bool, bool)) -> Vec<Value> {
        let mut units = HashMap::new();
        let values = cells.iter();
        let values = values.map(|(row, cell)| self.value(row, at, cell, &mut units));
        let mut values: Vec<Value> = values.collect();
        // `5 kg` and `7 kg` are numbers; `12 May` and `3 June` are not. Nor is
        // `5 pending` among numbers without a word.
        let units = &self.units;
        let others = units.iter().filter(|unit| !is_amount(unit)).count();
        let count = |is_it: fn(&str) -> bool| {
            let own = values.iter().filter(|value| match value {
                Value::Number(_, unit) => is_it(&units[*unit]),
                _ => false,
            });
            own.count()
        };
        if others > 1 || (others == 1 && count(|unit| !is_amount(unit)) < count(str::is_empty)) {
            for value in &mut values {
                if matches!(value, Value::Number(_, unit) if !is_amount(&units[*unit])) {
                    *value = Value::Text;
                }
            }
        }
        self.settle_dates(cells, &mut values);
        let numbers = values.iter().filter(|v| matches!(v, Value::Number(..)));
        self.numbers = numbers.count();
        let open = cells.iter().filter(|(row, cell)| !is_exact(row, at, cell));
        for (_, cell) in open {
            if !is_sure.0 && self.notes.is_empty() {
                let both = number(cell, Decimals::Point).zip(number(cell, Decimals::Comma));
                if let Some((point, comma)) = both.filter(|(a, b)| a.value != b.value) {
                    let read = match self.decimals {
                        Decimals::Point => point.value,
                        Decimals::Comma => comma.value,
                    };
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
        values
    }

    /// Tell the dates from what only looks like one, or doesn't.
    fn settle_dates(&mut self, cells: &[(&Row, &str)], values: &mut [Value]) {
        let count = |values: &[Value], is_it: fn(&Value) -> bool| {
            let own = values.iter().filter(|value| is_it(value));
            own.count()
        };
        let is_date = |value: &Value| matches!(value, Value::Date(_));
        // `Mart 2025` between other shops is one of them.
        if count(values, is_date) * 2 <= values.len() {
            for (value, (_, cell)) in values.iter_mut().zip(cells) {
                let is_month = matches!(value, Value::Date(date) if date.len() == 7);
                if is_month && cell.contains(char::is_alphabetic) {
                    *value = Value::Text;
                }
            }
        }
        let is_number = |value: &Value| matches!(value, Value::Number(..));
        self.is_dates = count(values, is_date) > count(values, is_number);
        if !self.is_dates {
            return;
        }
        // `2025` between days is a year.
        for (value, (_, cell)) in values.iter_mut().zip(cells) {
            let is_year = cell.len() == 4 && cell.bytes().all(|b| b.is_ascii_digit());
            if is_year && matches!(value, Value::Number(n, _) if (1000.0..3000.0).contains(n)) {
                *value = Value::Date(cell.to_string());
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
            // Excel has times as parts of a day.
            (Some(n), _) if unit == TIME => Value::Number(n * 24.0, self.unit(unit, units)),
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
    unit.is_empty() || unit == "%" || unit == TIME || is_money(unit)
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
        let values = |at: usize| [0, 1].map(|row| table.value(row, at).clone());
        assert_eq!(
            values(1),
            [Value::Number(961.56, 0), Value::Number(1234.0, 0)]
        );
        let [Value::Number(a, unit), Value::Number(b, _)] = &values(2) else {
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
            let values = (0..table.len()).map(|row| table.value(row, at));
            values.map(value).collect::<Vec<_>>()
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
