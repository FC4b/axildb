//! Calculating with the tables of documents.
//!
//! What was sold in May stands in no passage; it takes every row of May. So
//! the rows are read from the file itself, each time anew, and a result names
//! those it comes from. A result that would mislead, as a sum of dollars and
//! euros, is refused, and what was left out is said.

use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::ops::Range;
use std::path::PathBuf;

use serde::Serialize;
use serde_json::{Map, Value as Json};

use super::table::{fold, is_rounded, is_scaled, is_share, tables_of, Column, Table, Value, NAMED};
use super::values::{date, is_money, is_name_of, number, shown, time, Decimals, Order, TIME};
use super::{FileKind, Limits};
use crate::{AxilError, Result};

/// Texts of a column that are shown to say what it holds.
const EXAMPLES: usize = 5;

/// Columns of a table that are described.
const DESCRIBED: usize = 60;

/// Units that are named, of a column that has more than one.
const UNITS: usize = 8;

/// Spans of rows a result names, before it only counts the rest.
const SPANS: usize = 30;

/// What to calculate, and from which rows. Columns are named as in the table,
/// or by their letter.
#[derive(Debug, Default, Clone)]
pub struct Calculation {
    /// Only in the sheet of this name, or in `table 2` or `slide 5` of a
    /// document.
    pub sheet: Option<String>,
    /// The number of the row with the names of the columns, where the wrong
    /// one was taken for it.
    pub header: Option<u32>,
    /// Columns with a name only in the first of the rows it is for: their
    /// empty cells mean the one above. Merged cells need no such word.
    pub fill: Vec<String>,
    /// Only rows for which all of these hold: `City = Lyon`,
    /// `Unit price >= 12.5`, `Date = 2025-03`, `Name contains ltd`.
    pub filter: Vec<String>,
    pub sum: Vec<String>,
    pub average: Vec<String>,
    pub min: Vec<String>,
    pub max: Vec<String>,
    /// A result for each value of these columns; for each month or year of a
    /// date with `Date:month` or `Date:year`.
    pub by: Vec<String>,
    /// The most results, rows, or tables that are described.
    pub limit: usize,
}

impl Calculation {
    /// Whether there is nothing to calculate, and no rows to look for.
    pub fn is_empty(&self) -> bool {
        self.filter.is_empty() && self.by.is_empty() && names_in(self).next().is_none()
    }
}

/// What a table holds: enough to say what to calculate.
#[derive(Debug, Clone, Serialize)]
pub struct Description {
    pub source: String,
    pub path: String,
    /// The number of the row with the names of the columns.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub header: Option<u32>,
    /// The numbers of its first and last row.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub rows: Option<(u32, u32)>,
    pub count: usize,
    pub columns: Vec<ColumnInfo>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub notes: Vec<String>,
}

/// What a column holds.
#[derive(Debug, Clone, Default, Serialize)]
pub struct ColumnInfo {
    pub name: String,
    /// `numbers`, `dates`, `text` or `nothing`: what most of its cells are.
    pub holds: &'static str,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub units: Vec<String>,
    /// The smallest and the largest number, or the first and the last date.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub range: Option<(Json, Json)>,
    /// Some of its texts.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub texts: Vec<String>,
    /// How many different texts it has, where not all are given.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub different: Option<usize>,
    #[serde(skip_serializing_if = "is_zero")]
    pub empty: usize,
}

fn is_zero(n: &usize) -> bool {
    *n == 0
}

/// What came out of a [`Calculation`].
#[derive(Debug, Default, Clone, Serialize)]
pub struct Calculated {
    /// One, or one for each group: the largest first, or by date.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub results: Vec<Outcome>,
    /// The rows themselves, if there was nothing to calculate.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub matching: Vec<Matching>,
    /// How many groups there are, where not all are given.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub groups: Option<usize>,
    /// The unit of the numbers in a column.
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub units: BTreeMap<String, String>,
    /// How many rows matched.
    pub rows: usize,
    /// Where these rows are.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub from: Vec<Origin>,
    /// What to know before relying on it.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub notes: Vec<String>,
}

/// A row that matches, as it is shown.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Matching {
    /// `sales.xlsx, sheet May, row 7`.
    pub source: String,
    /// `City: Lyon | Units: 12`.
    pub text: String,
}

/// The result for all rows, or for a group of them.
#[derive(Debug, Default, Clone, PartialEq, Serialize)]
pub struct Outcome {
    #[serde(skip_serializing_if = "Map::is_empty")]
    pub by: Map<String, Json>,
    pub rows: usize,
    #[serde(skip_serializing_if = "Map::is_empty")]
    pub sum: Map<String, Json>,
    #[serde(skip_serializing_if = "Map::is_empty")]
    pub average: Map<String, Json>,
    #[serde(skip_serializing_if = "Map::is_empty")]
    pub min: Map<String, Json>,
    #[serde(skip_serializing_if = "Map::is_empty")]
    pub max: Map<String, Json>,
}

/// The rows of one table that went into a result.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Origin {
    pub source: String,
    pub path: String,
    /// Their numbers in the sheet, or lines of a CSV file: `2-14, 17`.
    pub rows: String,
    pub count: usize,
}

/// Say which tables `files` have, and what is in them.
pub fn describe(files: &[PathBuf], what: &Calculation) -> Result<Vec<Description>> {
    let (tables, mut notes) = tables_in(files, what)?;
    let is_missing = |name: &&String| tables.iter().all(|table| table.find(name).is_none());
    if let Some(name) = what.fill.iter().find(is_missing) {
        return invalid(no_column(name, &tables.iter().collect::<Vec<_>>()));
    }
    let limit = what.limit.max(1);
    let shown = tables.iter().take(limit);
    let mut found: Vec<Description> = shown.map(describe_table).collect();
    if tables.len() > limit {
        notes.push(format!(
            "{} more tables are not shown",
            tables.len() - limit
        ));
    }
    if let Some(first) = found.first_mut() {
        first.notes.extend(notes);
    }
    Ok(found)
}

/// Calculate with the rows of all tables in `files` that have the columns
/// which `what` names.
pub fn calculate(files: &[PathBuf], what: &Calculation) -> Result<Calculated> {
    let (tables, mut notes) = tables_in(files, what)?;
    let mut run = Run::new(what);
    let mut missing: Vec<(&Table, String)> = Vec::new();
    for table in &tables {
        match Plan::of(what, table)? {
            Ok(plan) => run.take(table, &plan),
            Err(name) => missing.push((table, name)),
        }
    }
    if missing.len() == tables.len() {
        let name = missing.first().map_or("", |(_, name)| name);
        let tables: Vec<&Table> = missing.iter().map(|(table, _)| *table).collect();
        return invalid(no_column(name, &tables));
    }
    for (table, name) in missing.iter().take(NAMED) {
        // What it has says whether it is another table, or was read as one.
        let names: Vec<&str> = table.columns.iter().map(|c| &c.name[..]).collect();
        let more = if names.len() > NAMED { ", …" } else { "" };
        let has = match names.is_empty() {
            true => String::new(),
            false => format!(", but {}{more}", names[..names.len().min(NAMED)].join(", ")),
        };
        let numbers = || (0..table.len()).map(|at| table.row(at).number);
        let rows = match (numbers().min(), numbers().max()) {
            (Some(first), Some(last)) if first < last => format!("rows {first}-{last}"),
            (Some(first), _) => format!("row {first}"),
            _ => "no rows".to_owned(),
        };
        notes.push(format!(
            "{} was not used ({rows}): it has no column \"{name}\"{has}",
            table.source
        ));
    }
    if missing.len() > NAMED {
        let more = missing.len() - NAMED;
        notes.push(format!(
            "{more} more tables without one of the columns were not used"
        ));
    }
    run.finish(notes)
}

/// That none of `tables` has the column `name`, and what they have.
fn no_column(name: &str, tables: &[&Table]) -> String {
    let have = tables.iter().take(NAMED).map(|table| {
        let names = table.columns.iter().take(DESCRIBED).map(|c| &c.name[..]);
        let names: Vec<&str> = names.collect();
        let more = match table.columns.len() - names.len() {
            0 => String::new(),
            more => format!(" and {more} more"),
        };
        format!("{} has {}{more}", table.source, names.join(", "))
    });
    let have: Vec<String> = have.collect();
    format!("there is no column \"{name}\": {}", have.join("; "))
}

fn invalid<T>(why: String) -> Result<T> {
    Err(AxilError::InvalidQuery(why))
}

/// The tables of `files` that `what` is about, and what couldn't be read.
fn tables_in(files: &[PathBuf], what: &Calculation) -> Result<(Vec<Table>, Vec<String>)> {
    let (mut tables, mut notes) = (Vec::new(), Vec::new());
    let (mut pdfs, mut failed) = (0, None);
    for file in files {
        if FileKind::of(file) == Some(FileKind::Pdf) {
            pdfs += 1;
            continue;
        }
        let name = file.file_name().unwrap_or_default().to_string_lossy();
        match super::read(file, &Limits::default()) {
            Ok(document) => {
                let warnings = document.warnings.iter();
                notes.extend(warnings.map(|warning| format!("{name}: {warning}")));
                tables.extend(tables_of(file, document, what.header, &what.fill));
            }
            Err(e) => {
                let why = format!("{name} can't be read: {e}");
                notes.push(why.clone());
                failed = failed.or(Some(why));
            }
        }
    }
    if tables.is_empty() {
        return invalid(match (failed, pdfs) {
            (Some(why), _) => why,
            (None, 0) => "there is no table in it".into(),
            (None, _) => {
                "the tables of a PDF can't be calculated with: search for the numbers".into()
            }
        });
    }
    if pdfs > 0 {
        notes.push(format!(
            "{pdfs} PDF left out: their tables can't be calculated with"
        ));
    }
    if let Some(sheet) = &what.sheet {
        let wanted = fold(sheet);
        let is_it = |table: &Table| fold(&table.part) == wanted;
        let is_like_it = |table: &Table| fold(&table.part).contains(&wanted);
        let parts: Vec<String> = tables.iter().map(|table| table.part.clone()).collect();
        match tables.iter().any(is_it) {
            true => tables.retain(is_it),
            false => tables.retain(is_like_it),
        }
        if tables.is_empty() {
            let mut parts: Vec<&str> = parts.iter().map(String::as_str).collect();
            parts.dedup();
            return invalid(match parts[..] {
                [""] => "a CSV file has no sheets".into(),
                _ => format!("there is no sheet \"{sheet}\", only: {}", parts.join(", ")),
            });
        }
    }
    Ok((tables, notes))
}

fn describe_table(table: &Table) -> Description {
    let mut notes = table.notes.clone();
    notes.extend(
        table
            .columns
            .iter()
            .flat_map(|column| column.notes.iter().cloned()),
    );
    let last = table.len().checked_sub(1);
    let columns = 0..table.columns.len().min(DESCRIBED);
    if table.columns.len() > DESCRIBED {
        let more = table.columns.len() - DESCRIBED;
        notes.push(format!("{more} more columns are not shown"));
    }
    Description {
        source: table.source.clone(),
        path: table.path.clone(),
        header: table.header,
        rows: last.map(|last| (table.row(0).number, table.row(last).number)),
        count: table.len(),
        columns: columns.map(|at| describe_column(table, at)).collect(),
        notes,
    }
}

fn describe_column(table: &Table, at: usize) -> ColumnInfo {
    let column = &table.columns[at];
    let values = || (0..table.len()).map(|row| table.value(row, at));
    let (mut empty, mut numbers, mut dates) = (0, Vec::new(), Vec::new());
    let mut seen: HashSet<&str> = HashSet::new();
    let mut texts = Vec::new();
    for (row, value) in values().enumerate() {
        match value {
            Value::Empty => empty += 1,
            Value::Number(n, _) => numbers.push(*n),
            Value::Date(date) => dates.push(date.as_str()),
            Value::Text => {
                let text = table.row(row).cells[at].as_str();
                if seen.insert(text) && texts.len() < EXAMPLES {
                    texts.push(text.to_owned());
                }
            }
        }
    }
    let other = table.len() - empty - numbers.len() - dates.len();
    let range = if !numbers.is_empty() && numbers.len() >= dates.len() {
        let are_times = column.units.iter().all(|unit| unit == TIME);
        let unit = if are_times { TIME } else { "" };
        let least = numbers.iter().copied().reduce(f64::min);
        least
            .zip(numbers.iter().copied().reduce(f64::max))
            .map(|(a, b)| (written(a, unit), written(b, unit)))
    } else {
        let first = dates.iter().min().map(|date| Json::from(*date));
        first.zip(dates.iter().max().map(|date| Json::from(*date)))
    };
    ColumnInfo {
        name: column.name.clone(),
        holds: match numbers.len().max(dates.len()).max(other) {
            0 => "nothing",
            most if most == numbers.len() => "numbers",
            most if most == dates.len() => "dates",
            _ => "text",
        },
        units: (column.units.iter())
            .filter(|unit| !unit.is_empty())
            .take(UNITS)
            .cloned()
            .collect(),
        range,
        different: Some(seen.len()).filter(|n| *n > texts.len()),
        texts,
        empty,
    }
}

/// A number for people: with the 15 digits that are sure, as Excel has them.
fn plain(n: f64) -> Json {
    let n: f64 = format!("{n:.14e}").parse().unwrap_or(n);
    match n.fract() == 0.0 && n.abs() < 9e15 {
        true => Json::from(n as i64),
        false => Json::from(n),
    }
}

/// The number `n` of a column with this unit: hours as `41:45`.
fn written(n: f64, unit: &str) -> Json {
    match unit == TIME {
        true => time(n).into(),
        false => plain(n),
    }
}

/// `2-14, 17` for the numbers of rows, which are in order.
fn spans(numbers: &[u32]) -> String {
    let mut spans: Vec<(u32, u32)> = Vec::new();
    for n in numbers {
        match spans.last_mut() {
            Some((_, last)) if last.checked_add(1) == Some(*n) => *last = *n,
            _ => spans.push((*n, *n)),
        }
    }
    let shown = spans
        .iter()
        .take(SPANS)
        .map(|(first, last)| match first == last {
            true => first.to_string(),
            false => format!("{first}-{last}"),
        });
    let shown = shown.collect::<Vec<_>>().join(", ");
    match spans.get(SPANS) {
        Some((first, _)) => format!("{shown} and more from {first} on"),
        None => shown,
    }
}

/// How much of a date is the same for each year, month or day.
const STEPS: &[(&str, usize)] = &[("year", 4), ("month", 7), ("day", 10)];

#[derive(Debug, Clone, Copy, PartialEq)]
enum Op {
    Is,
    IsNot,
    Below,
    AtMost,
    Above,
    AtLeast,
    Contains,
}

/// How conditions are written, longer signs before those they begin with.
const SIGNS: &[(&str, Op)] = &[
    (">=", Op::AtLeast),
    ("<=", Op::AtMost),
    ("!=", Op::IsNot),
    ("<>", Op::IsNot),
    ("==", Op::Is),
    ("=", Op::Is),
    ("<", Op::Below),
    (">", Op::Above),
    (" contains ", Op::Contains),
];

struct Condition {
    column: usize,
    op: Op,
    /// As it was written.
    written: String,
    text: String,
    number: Option<f64>,
    /// The unit of the number, or nothing for one of any.
    unit: String,
    /// Whether the column has no other unit. Then its numbers without one are
    /// in it too.
    is_only_unit: bool,
    /// Whether a number without it is another thing.
    is_own_unit: bool,
    date: Option<String>,
    notes: Vec<String>,
}

impl Condition {
    /// Read a condition as `Unit price >= 12.5`, or give the name of the
    /// column that `table` doesn't have. A name may have blanks and signs in
    /// it, so it ends at the first sign with the name of a column before it.
    fn read(written: &str, table: &Table) -> Result<std::result::Result<Self, String>> {
        let mut first = None;
        for (at, end, op) in signs_in(written) {
            let name = written[..at].trim();
            let bare = name.trim_matches(['"', '\'', '`']);
            if let Some(column) = table.find(name).or_else(|| table.find(bare)) {
                let value = written[end..].trim();
                let quoted = end_of_quoted(value);
                let value = match quoted {
                    Some(end) if end == value.len() => value[1..end - 1].trim(),
                    // `Lyon AND Unitz > 5`: this table has no such column.
                    end => match joined_to(&value[end.unwrap_or(0)..]) {
                        Some(name) => return Ok(Err(name.to_owned())),
                        None if has_or(&value[end.unwrap_or(0)..], table) => {
                            return invalid(format!(
                                "\"{written}\": there is no OR. Ask once for each, or group the \
                                 rows by the column"
                            ))
                        }
                        None => value,
                    },
                };
                let mut own = Self::new(table, column, op, written.trim(), value);
                own.notes.extend(table.note_letter(bare, column));
                return Ok(Ok(own));
            }
            first = first.or(Some(bare));
        }
        match first {
            Some(name) if !name.is_empty() => Ok(Err(name.to_owned())),
            _ => invalid(format!(
                "\"{written}\" is no condition: write it as `City = Lyon`, with =, !=, <, <=, >, >= \
                 or contains"
            )),
        }
    }

    /// Read conditions that are joined by `AND`. The word can also be a part
    /// of a value: it joins two only where a condition follows.
    fn read_all(written: &str, table: &Table) -> Result<std::result::Result<Vec<Self>, String>> {
        let (mut begin, mut found) = (0, Vec::new());
        let quoted = quoted_in(written);
        let mut ends: Vec<(usize, usize)> = Vec::new();
        for (at, next) in ands_in(written) {
            // The first sign after it says whether a condition begins here.
            let is_quoted = quoted.iter().any(|quoted| quoted.contains(&at));
            if !is_quoted && Self::column_of(&written[next..], table).is_some() {
                ends.push((at, next));
            }
        }
        ends.push((written.len(), written.len()));
        for (end, next) in ends {
            match Self::read(&written[begin..end], table)? {
                Ok(condition) => found.push(condition),
                Err(name) => return Ok(Err(name)),
            }
            begin = next;
        }
        Ok(Ok(found))
    }

    /// The column whose name `written` begins with, if a sign follows.
    fn column_of(written: &str, table: &Table) -> Option<usize> {
        signs_in(written).find_map(|(at, _, _)| {
            let name = written[..at].trim();
            let bare = name.trim_matches(['"', '\'', '`']);
            table.find(name).or_else(|| table.find(bare))
        })
    }

    fn new(table: &Table, column: usize, op: Op, written: &str, value: &str) -> Self {
        let own = &table.columns[column];
        // As the column writes its numbers, or else as programs do.
        let as_own = number(value, own.decimals);
        let other = match own.decimals {
            Decimals::Point => Decimals::Comma,
            Decimals::Comma => Decimals::Point,
        };
        let as_other = number(value, other);
        let both = as_own.as_ref().zip(as_other.as_ref());
        let is_number = |own: &Value| matches!(own, Value::Number(..));
        let of_number = both.and_then(|(read, other)| {
            let is_open =
                read.value != other.value && op != Op::Contains && table.has(column, is_number);
            is_open.then(|| format!("`{written}`: {value} was read as {}", plain(read.value)))
        });
        let is_year = value.len() == 4 && value.bytes().all(|b| b.is_ascii_digit());
        // The same for the order of `3/4/2025`.
        let other_order = match own.order {
            Order::Day => Order::Month,
            Order::Month => Order::Day,
        };
        let (day, other_day) = (date(value, own.order), date(value, other_order));
        let of_date = || {
            let read = day.as_ref()?;
            let is_date = |own: &Value| matches!(own, Value::Date(_));
            let is_open = other_day.is_some() && day != other_day && op != Op::Contains;
            (is_open && table.has(column, is_date))
                .then(|| format!("`{written}`: {value} was read as {read}"))
        };
        let of_date = of_date();
        let read = as_own.or(as_other);
        let is_own_unit = read.as_ref().is_some_and(|n| is_of_its_own(&n.unit));
        let unit = read.as_ref().map_or(String::new(), |n| fold(&n.unit));
        let mut units = own.units.iter().filter(|unit| !unit.is_empty());
        let is_bare = units.clone().next().is_none() && table.has(column, is_number);
        let as_unit = read.as_ref().filter(|n| {
            is_bare && op != Op::Contains && !n.unit.is_empty() && !is_of_its_own(&n.unit)
        });
        let of_unit = as_unit.map(|n| {
            let unit = &n.unit;
            format!("`{written}`: numbers without a unit were taken as {unit}")
        });
        let notes = of_number.or(of_date).into_iter().chain(of_unit).collect();
        Self {
            column,
            op,
            written: written.to_owned(),
            text: fold(value),
            number: read.map(|n| n.value),
            is_only_unit: units.all(|own| fold(own) == unit),
            is_own_unit,
            unit,
            date: match is_year {
                true => Some(value.to_owned()),
                false => day.or(other_day),
            },
            notes,
        }
    }

    /// Whether it holds for a cell. `None` where the two can't be compared,
    /// as a text with `>= 5`.
    fn holds(&self, column: &Column, value: &Value, cell: &str) -> Option<bool> {
        use std::cmp::Ordering::{Equal, Greater, Less};
        let is_equality = matches!(self.op, Op::Is | Op::IsNot);
        let order = match (value, &self.number, &self.date) {
            _ if self.op == Op::Contains => return Some(fold(cell).contains(&self.text)),
            // `01067` is not 1067, but who asks for that can mean it.
            (Value::Number(n, unit), wanted, _)
                if is_equality && column.units[*unit].is_empty() && is_name_of(cell, *n) =>
            {
                match fold(cell) == self.text {
                    true => Equal,
                    false if *wanted == Some(*n) => return None,
                    false => Less,
                }
            }
            // `4 Machi 2025` can be a day in a language that isn't known.
            (Value::Text, _, Some(_))
                if is_equality
                    && column.is_dates
                    && cell.contains(char::is_numeric)
                    && fold(cell) != self.text =>
            {
                return None;
            }
            (Value::Number(n, unit), Some(wanted), _) => {
                let unit = &column.units[*unit];
                // A price without a sign has the sign of the others.
                let is_one_of_them = unit.is_empty() && self.is_only_unit && !self.is_own_unit;
                let is_other = !self.unit.is_empty() && fold(unit) != self.unit && !is_one_of_them;
                // A person asks for the number that is shown.
                let is_shown = || {
                    let shown = shown(cell, *n).map(|(shown, _)| shown.value);
                    shown == Some(*wanted) && is_rounded(cell, *wanted, *n)
                };
                match is_equality {
                    _ if is_other && !is_equality => return None,
                    _ if is_other => Less,
                    true if is_shown() => Equal,
                    // 7 % is 7.000000000000001 in a file that has it as 0.07.
                    // But one whole number is not the next.
                    _ if (n.fract() != 0.0 || wanted.fract() != 0.0)
                        && (n - wanted).abs() <= n.abs().max(wanted.abs()) * 1e-14 =>
                    {
                        Equal
                    }
                    _ => n.partial_cmp(wanted)?,
                }
            }
            // `2025-03` is all of March. The other way round, nothing says
            // whether `March` is before the 15th.
            (Value::Date(date), _, Some(wanted)) => match wanted.starts_with(date.as_str()) {
                true if date == wanted => Equal,
                true if is_equality => Less,
                true => return None,
                false => {
                    let len = date.len().min(wanted.len());
                    date[..len].cmp(&wanted[..len])
                }
            },
            _ if is_equality && fold(cell) == self.text => Equal,
            _ if is_equality => Less,
            (Value::Empty, ..) => return Some(false),
            _ => return None,
        };
        Some(match self.op {
            Op::Is => order == Equal,
            Op::IsNot => order != Equal,
            Op::Below => order == Less,
            Op::AtMost => order != Greater,
            Op::Above => order == Greater,
            Op::AtLeast | Op::Contains => order != Less,
        })
    }

    /// What to know if no row fits: what there is.
    fn hint(&self, table: &Table) -> String {
        let info = describe_column(table, self.column);
        let there = match (&info.range, info.texts.is_empty()) {
            (_, false) => {
                let more = info.different.map_or(0, |all| all - info.texts.len());
                let more = match more {
                    0 => String::new(),
                    more => format!(" and {more} more"),
                };
                format!("has {}{more}", info.texts.join(", "))
            }
            (Some((first, last)), true) => format!("goes from {first} to {last}").replace('"', ""),
            (None, true) => "is empty".into(),
        };
        format!("no row has `{}`: \"{}\" {there}", self.written, info.name)
    }
}

/// The signs of conditions in `written`, with where they begin and end.
fn signs_in(written: &str) -> impl Iterator<Item = (usize, usize, Op)> + '_ {
    written.char_indices().filter_map(|(at, _)| {
        let is_here = |sign: &str| {
            let here = written.get(at..at + sign.len());
            here.is_some_and(|here| here.eq_ignore_ascii_case(sign))
        };
        let (sign, op) = SIGNS.iter().find(|(sign, _)| is_here(sign))?;
        Some((at, at + sign.len(), *op))
    })
}

/// Where the word `AND` is in `written`, and where it goes on after it.
fn ands_in(written: &str) -> Vec<(usize, usize)> {
    let small = written.to_ascii_lowercase();
    let ands = small.match_indices(" and ");
    ands.map(|(at, and)| (at, at + and.len())).collect()
}

/// The values in quotes in `written`: they begin after a sign, and end before
/// `AND` or with it.
fn quoted_in(written: &str) -> Vec<Range<usize>> {
    let values = signs_in(written).filter_map(|(_, end, _)| {
        let begin = written.len() - written[end..].trim_start().len();
        Some(begin..begin + end_of_quoted(&written[begin..])?)
    });
    values.collect()
}

/// Where the quotes end that `value` begins with: at its own end, or before
/// `AND` or `OR`. There can be blanks after them.
fn end_of_quoted(value: &str) -> Option<usize> {
    let quote = value.chars().next().filter(|c| matches!(c, '"' | '\''))?;
    let mut ends: Vec<usize> = ands_in(value).into_iter().map(|(at, _)| at).collect();
    ends.extend(ors_in(value).into_iter().map(|(at, _)| at));
    ends.sort_unstable();
    let ends = ends.into_iter().chain([value.len()]).filter(|end| *end > 0);
    let mut ends = ends.map(|end| value[1..end].trim_end());
    let inner = ends.find(|inner| inner.ends_with(quote))?;
    Some(1 + inner.len())
}

/// The name before the sign of a condition that `AND` joins to this value.
fn joined_to(value: &str) -> Option<&str> {
    let last = ands_in(value).into_iter().rev();
    let mut names = last.filter_map(|(_, next)| {
        let (at, ..) = signs_in(&value[next..]).next()?;
        let name = value[next..next + at].trim();
        (!name.is_empty()).then(|| name.trim_matches(['"', '\'', '`']))
    });
    names.next()
}

/// Whether `OR` or `||` joins another condition to this value.
fn has_or(value: &str, table: &Table) -> bool {
    let mut ends = ors_in(value).into_iter().map(|(_, end)| end);
    ends.any(|end| Condition::column_of(&value[end..], table).is_some())
}

/// Where the word `OR` or `||` is in `written`, and where it goes on after it.
fn ors_in(written: &str) -> Vec<(usize, usize)> {
    let small = written.to_ascii_lowercase();
    let ors = small.match_indices(" or ").chain(small.match_indices("||"));
    ors.map(|(at, or)| (at, at + or.len())).collect()
}

/// A [`Calculation`] for one table: its columns by their places.
struct Plan {
    filter: Vec<Condition>,
    /// With how much of a date makes a group.
    by: Vec<(usize, Option<usize>)>,
    /// In the order of [`names_in`].
    asked: Vec<usize>,
    /// The signs that prices without one have there: those of all others.
    signs: Vec<Option<String>>,
    /// The same for the columns of `by`.
    signs_by: Vec<Option<String>>,
    notes: Vec<String>,
}

impl Plan {
    /// The plan, or the name of a column that `table` doesn't have.
    fn of(what: &Calculation, table: &Table) -> Result<std::result::Result<Self, String>> {
        let mut plan = Self {
            filter: Vec::new(),
            by: Vec::new(),
            asked: Vec::new(),
            signs: Vec::new(),
            signs_by: Vec::new(),
            notes: Vec::new(),
        };
        let sign_of = |column: usize| {
            let units = table.columns[column].units.iter();
            let mut units = units.filter(|unit| !unit.is_empty());
            match (units.next(), units.next()) {
                (Some(sign), None) if is_money(sign) && !is_of_its_own(sign) => Some(sign.clone()),
                _ => None,
            }
        };
        for written in &what.filter {
            match Condition::read_all(written, table)? {
                Ok(conditions) => plan.filter.extend(conditions),
                Err(name) => return Ok(Err(name)),
            }
        }
        for name in &what.fill {
            if table.find(name).is_none() {
                return Ok(Err(name.clone()));
            }
        }
        for written in &what.by {
            let step = || {
                let (name, step) = written.rsplit_once(':')?;
                let (_, len) = STEPS.iter().find(|(own, _)| *own == step.trim())?;
                Some((table.find(name)?, Some(*len)))
            };
            match table.find(written).map(|at| (at, None)).or_else(step) {
                Some(by) => {
                    let name = written.rsplit_once(':').filter(|_| by.1.is_some());
                    let name = name.map_or(&written[..], |(name, _)| name);
                    plan.notes.extend(table.note_letter(name, by.0));
                    plan.signs_by.push(sign_of(by.0));
                    plan.by.push(by);
                }
                None => return Ok(Err(written.clone())),
            }
        }
        let of_filter = plan.filter.iter().map(|condition| condition.column);
        let named = of_filter.chain(plan.by.iter().map(|(column, _)| *column));
        let named: BTreeSet<usize> = named.collect();
        plan.notes
            .extend(named.into_iter().filter_map(|at| table.note_gaps(at)));
        for name in names_in(what) {
            match table.find(name) {
                Some(at) => {
                    plan.notes.extend(table.note_letter(name, at));
                    plan.signs.push(sign_of(at));
                    plan.asked.push(at);
                }
                None => return Ok(Err(name.clone())),
            }
        }
        Ok(Ok(plan))
    }
}

/// Whether a number without this unit is another thing: one without `%` is no
/// share, one without `:` no time, and `50000` beside `120K` no thousands.
fn is_of_its_own(unit: &str) -> bool {
    is_share(unit) || unit == TIME || is_scaled(unit)
}

/// The columns `what` calculates with, those that are added up first.
fn names_in(what: &Calculation) -> impl Iterator<Item = &String> {
    let first = what.sum.iter().chain(&what.average);
    first.chain(&what.min).chain(&what.max)
}

/// What is known of the values of a column in a group.
#[derive(Debug, Default, Clone)]
struct Gathered {
    count: usize,
    sum: f64,
    /// What the additions to `sum` have lost.
    lost: f64,
    least: Option<f64>,
    most: Option<f64>,
    first: Option<String>,
    last: Option<String>,
}

impl Gathered {
    fn add(&mut self, n: f64) {
        self.count += 1;
        let sum = self.sum + n;
        self.lost += match self.sum.abs() >= n.abs() {
            true => (self.sum - sum) + n,
            false => (n - sum) + self.sum,
        };
        self.sum = sum;
        self.least = Some(self.least.map_or(n, |least| least.min(n)));
        self.most = Some(self.most.map_or(n, |most| most.max(n)));
    }

    fn add_date(&mut self, date: &str) {
        if self.first.as_deref().is_none_or(|first| date < first) {
            self.first = Some(date.to_owned());
        }
        if self.last.as_deref().is_none_or(|last| date > last) {
            self.last = Some(date.to_owned());
        }
    }

    fn sum(&self) -> Option<f64> {
        (self.count > 0).then_some(self.sum + self.lost)
    }

    fn average(&self) -> Option<f64> {
        self.sum().map(|sum| sum / self.count as f64)
    }
}

#[derive(Default)]
struct Group {
    by: Map<String, Json>,
    rows: usize,
    /// For each of [`names_in`].
    gathered: Vec<Gathered>,
}

/// Cells of a column that couldn't be used.
#[derive(Default)]
struct Unused {
    empty: usize,
    /// Those that only repeat the one above them.
    copies: usize,
    count: usize,
    /// The first of them: the table, the row and what is there.
    named: Vec<(String, u32, String)>,
}

impl Unused {
    fn add(&mut self, table: &Table, at: usize, cell: &str) {
        self.count += 1;
        if self.named.len() < NAMED {
            let number = table.row(at).number;
            self.named
                .push((table.source.clone(), number, cell.to_owned()));
        }
    }

    fn rows(&self, are_of_one: bool) -> String {
        let named = self
            .named
            .iter()
            .map(|(source, row, cell)| match are_of_one {
                true => format!("row {row} (\"{cell}\")"),
                false => format!("{source}, row {row} (\"{cell}\")"),
            });
        let named = named.collect::<Vec<_>>().join("; ");
        match self.count - self.named.len() {
            0 => named,
            more => format!("{named} and {more} more"),
        }
    }
}

/// Gathers what the rows of one table after another give.
struct Run<'a> {
    what: &'a Calculation,
    names: Vec<&'a String>,
    /// By what is the same for all rows of a group.
    groups: BTreeMap<Vec<String>, Group>,
    is_by_date: bool,
    units: BTreeMap<&'a str, Vec<String>>,
    /// The tables that have numbers without a unit in a column, unless all
    /// others there have the same sign.
    bare: BTreeMap<&'a str, Vec<String>>,
    /// Which columns have dates, as the first table with one has it.
    are_dates: BTreeMap<&'a str, bool>,
    /// By the column, and whether dates were looked for in it.
    unused: BTreeMap<(&'a str, bool), Unused>,
    /// Cells that a condition can't be compared with, by its column.
    uncompared: BTreeMap<String, Unused>,
    /// The conditions with `!=`, and whether one of the cells was that.
    unlike: BTreeMap<String, bool>,
    /// Cells without a date, by the grouping that asks for one.
    undated: BTreeMap<String, Unused>,
    /// What to say if no row matches.
    hints: Vec<String>,
    /// How many tables were looked through.
    tables: usize,
    done: Calculated,
}

impl<'a> Run<'a> {
    fn new(what: &'a Calculation) -> Self {
        Self {
            what,
            names: names_in(what).collect(),
            groups: BTreeMap::new(),
            is_by_date: false,
            units: BTreeMap::new(),
            bare: BTreeMap::new(),
            are_dates: BTreeMap::new(),
            unused: BTreeMap::new(),
            uncompared: BTreeMap::new(),
            unlike: BTreeMap::new(),
            undated: BTreeMap::new(),
            hints: Vec::new(),
            tables: 0,
            done: Calculated::default(),
        }
    }

    fn take(&mut self, table: &Table, plan: &Plan) {
        for (name, column) in self.names.iter().zip(&plan.asked) {
            if table.has(*column, |v| !matches!(v, Value::Empty | Value::Text)) {
                let is_dates = table.columns[*column].is_dates;
                self.are_dates.entry(name).or_insert(is_dates);
            }
        }
        self.tables += 1;
        let mut numbers = Vec::new();
        // For how many rows each condition holds, whatever the others do.
        let mut alone = vec![0usize; plan.filter.len()];
        for at in 0..table.len() {
            let mut fits = true;
            for (condition, alone) in plan.filter.iter().zip(&mut alone) {
                let column = &table.columns[condition.column];
                let shown = cell(table, at, condition.column);
                let holds = condition.holds(column, table.value(at, condition.column), shown);
                if holds.is_none() {
                    let unused = self.uncompared.entry(column.name.clone()).or_default();
                    unused.add(table, at, shown);
                }
                let holds = holds == Some(true);
                *alone += usize::from(holds);
                fits &= holds;
            }
            if !fits {
                continue;
            }
            numbers.push(table.row(at).number);
            if !self.names.is_empty() || !plan.by.is_empty() {
                self.add(table, plan, at);
            } else if self.done.matching.len() < self.what.limit {
                self.done.matching.push(matching(table, at));
            }
        }
        for (condition, alone) in plan.filter.iter().zip(&alone) {
            if condition.op == Op::IsNot {
                let has_one = self.unlike.entry(condition.written.clone()).or_default();
                *has_one |= *alone < table.len();
            }
        }
        let of_filter = plan.filter.iter().map(|condition| condition.column);
        let of_groups = plan.by.iter().map(|(column, _)| *column);
        let used = of_filter.chain(of_groups).chain(plan.asked.iter().copied());
        let used: HashSet<usize> = used.collect();
        let columns = table.columns.iter().enumerate();
        let columns = columns.filter(|(at, _)| used.contains(at));
        // How it was read can be why no row matches.
        let of_conditions = plan.filter.iter().flat_map(|own| &own.notes);
        let notes = columns
            .flat_map(|(_, column)| &column.notes)
            .chain(of_conditions)
            .chain(&plan.notes);
        let named = |note: &String| format!("{}: {note}", table.source);
        self.done.notes.extend(notes.map(named));
        if numbers.is_empty() {
            let hints = plan.filter.iter().zip(alone).filter(|(_, n)| *n == 0);
            let hints = hints.map(|(condition, _)| condition.hint(table));
            let mut hints: Vec<String> = hints.collect();
            if hints.is_empty() && plan.filter.len() > 1 {
                hints.push(format!(
                    "{}: each condition has rows, but none has all",
                    table.source
                ));
            }
            self.hints.extend(hints);
            self.hints.extend(table.notes.iter().map(named));
            return;
        }
        self.done.notes.extend(table.notes.iter().map(named));
        self.done.rows += numbers.len();
        self.done.from.push(Origin {
            source: table.source.clone(),
            path: table.path.clone(),
            rows: spans(&numbers),
            count: numbers.len(),
        });
    }

    /// Add the row at `at` to its group.
    fn add(&mut self, table: &Table, plan: &Plan, at: usize) {
        let (mut key, mut by) = (Vec::new(), Map::new());
        let asked = plan.by.iter().zip(&plan.signs_by).zip(&self.what.by);
        for (((column, step), sign), name) in asked {
            let shown = cell(table, at, *column);
            let (own, value) = match (table.value(at, *column), step) {
                (Value::Date(date), step) => {
                    self.is_by_date = true;
                    let len = step.unwrap_or(date.len()).min(date.len());
                    (date[..len].to_owned(), Json::from(&date[..len]))
                }
                (Value::Empty, _) => (String::new(), Json::Null),
                (_, Some(_)) => {
                    let undated = self.undated.entry(name.clone()).or_default();
                    undated.add(table, at, shown);
                    (String::new(), Json::Null)
                }
                // `01067`, which a sheet has as 1067.
                (Value::Number(n, unit), None)
                    if table.columns[*column].units[*unit].is_empty() && is_name_of(shown, *n) =>
                {
                    (fold(shown), Json::from(shown))
                }
                (Value::Number(n, unit), None) => {
                    let unit = &table.columns[*column].units[*unit];
                    let sign = sign.as_ref().filter(|_| unit.is_empty());
                    let unit = sign.unwrap_or(unit);
                    let n = written(*n, unit);
                    match unit.is_empty() || unit == TIME {
                        true => (n.to_string(), n),
                        false => (format!("{n} {unit}"), format!("{n} {unit}").into()),
                    }
                }
                (Value::Text, None) => (fold(shown), Json::from(shown)),
            };
            key.push(own);
            by.insert(name.clone(), value);
        }
        let group = self.groups.entry(key).or_insert_with(|| Group {
            by,
            rows: 0,
            gathered: vec![Gathered::default(); self.names.len()],
        });
        group.rows += 1;
        for (i, (name, column)) in self.names.iter().zip(&plan.asked).enumerate() {
            let added_up = self.what.sum.len() + self.what.average.len();
            let are_dates =
                |i: usize, name: &str| i >= added_up && self.are_dates.get(name) == Some(&true);
            let is_dates = are_dates(i, name);
            // Asked for twice, as its sum and its average, it is noted once.
            let mut before = self.names[..i].iter().enumerate();
            let is_new = !before.any(|(j, own)| own == name && are_dates(j, own) == is_dates);
            let gathered = &mut group.gathered[i];
            let own = &table.columns[*column];
            // An amount for several rows is added up once.
            let is_twice = i < added_up && table.is_copy(at, *column);
            match table.value(at, *column) {
                Value::Number(..) if is_twice => {
                    let unused = self.unused.entry((name, is_dates)).or_default();
                    unused.copies += usize::from(is_new);
                }
                Value::Number(n, unit) if !is_dates => {
                    gathered.add(*n);
                    let units = self.units.entry(name).or_default();
                    let unit = &own.units[*unit];
                    let sign = plan.signs[i].as_ref().filter(|_| unit.is_empty());
                    let unit = sign.unwrap_or(unit);
                    // Two are enough to know that they are mixed.
                    if units.len() < UNITS && !units.contains(unit) {
                        units.push(unit.clone());
                    }
                    if unit.is_empty() {
                        let bare = self.bare.entry(name).or_default();
                        if bare.last() != Some(&table.source) {
                            bare.push(table.source.clone());
                        }
                    }
                }
                Value::Date(date) if is_dates => gathered.add_date(date),
                _ if !is_new => {}
                Value::Empty => self.unused.entry((name, is_dates)).or_default().empty += 1,
                _ => {
                    let unused = self.unused.entry((name, is_dates)).or_default();
                    unused.add(table, at, cell(table, at, *column));
                }
            }
        }
    }

    fn finish(mut self, notes: Vec<String>) -> Result<Calculated> {
        let what = self.what;
        for (name, units) in &self.units {
            let unit = units.iter().find(|unit| !unit.is_empty());
            // A price without a sign has the sign of the others.
            let are_mixed = units.iter().filter(|unit| !unit.is_empty()).count() > 1
                || (units.len() > 1 && units.iter().any(|unit| is_of_its_own(unit)));
            if let Some(unit) = unit {
                if are_mixed {
                    let named = units.iter().map(|unit| match unit.is_empty() {
                        true => "none",
                        false => unit,
                    });
                    let named: Vec<&str> = named.collect();
                    let unit = if unit == TIME { ":" } else { unit };
                    return invalid(format!(
                        "\"{name}\" has numbers of different units: {}. Take those of one, with a \
                         condition as `{name} contains {unit}`",
                        named.join(", ")
                    ));
                }
                self.done.units.insert(name.to_string(), unit.clone());
                if let Some(bare) = self.bare.get(name) {
                    let more = match bare.len().saturating_sub(NAMED) {
                        0 => String::new(),
                        more => format!(" and {more} more"),
                    };
                    let bare = bare[..bare.len().min(NAMED)].join(", ");
                    self.done.notes.push(format!(
                        "\"{name}\": numbers without a unit were taken as {unit}, in {bare}{more}"
                    ));
                }
            }
        }

        // A number, or else a date.
        type First<'a> = (Option<f64>, Option<&'a String>);
        fn first<'a>(what: &Calculation, group: &'a Group) -> First<'a> {
            match group.gathered.first() {
                None => (Some(group.rows as f64), None),
                Some(own) if !what.sum.is_empty() => (own.sum(), None),
                Some(own) if !what.average.is_empty() => (own.average(), None),
                Some(own) if !what.min.is_empty() => (own.least, own.first.as_ref()),
                Some(own) => (own.most, own.last.as_ref()),
            }
        }
        let mut groups: Vec<Group> = self.groups.into_values().collect();
        if !self.is_by_date {
            groups.sort_by(|a, b| {
                let ((a, day), (b, other)) = (first(what, a), first(what, b));
                let of = |n: Option<f64>| n.unwrap_or(f64::NEG_INFINITY);
                of(b).total_cmp(&of(a)).then_with(|| other.cmp(&day))
            });
        }
        let limit = what.limit.max(1);
        self.done.groups = Some(groups.len()).filter(|n| *n > limit);
        groups.truncate(limit);
        let units = &self.done.units;
        let results = groups.into_iter().map(|group| {
            let Group { by, rows, gathered } = group;
            let mut gathered = gathered.iter();
            type Of = fn(&Gathered) -> (Option<f64>, &Option<String>);
            let mut next = |names: &[String], value: Of| {
                let own = names.iter().zip(&mut gathered);
                own.map(|(name, own)| {
                    let unit = units.get(name).map_or("", String::as_str);
                    let (n, date) = value(own);
                    let date = date.as_deref().map_or(Json::Null, Json::from);
                    (name.clone(), n.map_or(date, |n| written(n, unit)))
                })
                .collect()
            };
            Outcome {
                by,
                rows,
                sum: next(&what.sum, |own| (own.sum(), &None)),
                average: next(&what.average, |own| (own.average(), &None)),
                min: next(&what.min, |own| (own.least, &own.first)),
                max: next(&what.max, |own| (own.most, &own.last)),
            }
        });
        self.done.results = results.collect();

        let are_of_one = self.done.from.len() < 2;
        let done = &mut self.done;
        for ((name, is_dates), unused) in &self.unused {
            if unused.empty > 0 {
                let s = if unused.empty == 1 { "" } else { "s" };
                done.notes.push(format!(
                    "\"{name}\": {} empty cell{s} not counted",
                    unused.empty
                ));
            }
            if unused.copies > 0 {
                let (s, are) = match unused.copies {
                    1 => ("", "is"),
                    _ => ("s", "are"),
                };
                done.notes.push(format!(
                    "\"{name}\": {} cell{s} not counted that {are} part of the one above, which \
                     counts in its first row",
                    unused.copies
                ));
            }
            if unused.count > 0 {
                let rows = unused.rows(are_of_one);
                let what = if *is_dates { "date" } else { "number" };
                done.notes
                    .push(format!("\"{name}\": not counted, being no {what}: {rows}"));
            }
        }
        for (name, unused) in &self.uncompared {
            // These can be of a table that has no row in the result.
            let rows = unused.rows(self.tables < 2);
            done.notes.push(format!(
                "\"{name}\": can't be compared, and left out: {rows}"
            ));
        }
        // It can be written in another way there.
        let nothing = self.unlike.iter().filter(|(_, has_one)| !**has_one);
        done.notes.extend(
            nothing.map(|(written, _)| {
                format!("`{written}` leaves nothing out: no row has that value")
            }),
        );
        for (name, undated) in &self.undated {
            let rows = undated.rows(are_of_one);
            done.notes.push(format!(
                "\"{name}\": no date, and counted together under none: {rows}"
            ));
        }
        if !are_of_one {
            let n = done.from.len();
            done.notes.push(format!(
                "the rows are from {n} tables: see that none repeats another, as a summary does"
            ));
        }
        if done.rows == 0 {
            self.hints.truncate(NAMED);
            done.notes.append(&mut self.hints);
        }
        done.notes.extend(notes);
        Ok(self.done)
    }
}

fn cell(table: &Table, at: usize, column: usize) -> &str {
    table.row(at).cells.get(column).map_or("", String::as_str)
}

fn matching(table: &Table, at: usize) -> Matching {
    // Not those of all columns: a row can end long before the last one.
    let cells = table.columns.iter().zip(&table.row(at).cells);
    let cells = cells.map(|(own, cell)| (&own.name, cell));
    let cells = cells.filter(|(_, cell)| !cell.is_empty());
    let cells: Vec<String> = cells
        .map(|(name, cell)| format!("{name}: {cell}"))
        .collect();
    let what = if table.part.is_empty() { "line" } else { "row" };
    Matching {
        source: format!("{}, {what} {}", table.source, table.row(at).number),
        text: cells.join(" | "),
    }
}
