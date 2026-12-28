//! The tables in documents: which rows are theirs, what their columns are
//! called, and what number or date each cell stands for.
//!
//! A table made for people has more in it than its rows: a title above, a
//! total below, a remark at the side. What is taken for one of these is left
//! out of the rows, and noted.

use std::cell::{Cell, OnceCell};
use std::collections::{HashMap, HashSet};
use std::ops::Range;
use std::path::Path;
use std::rc::Rc;

use unicode_normalization::UnicodeNormalization;

use super::cut::widest_of;
use super::values::{
    date, is_code, is_money, number, order_of, plain, shown, Decimals, Number, Order, TIME,
};
use super::{words, Content, Document, FileKind, Place, Row, Tall};

/// Rows below a header that are looked at to tell whether it is one.
const LOOKED_AT: usize = 20;

/// Rows a note names, before it only counts the rest.
pub(super) const NAMED: usize = 5;

/// Totals that are kept in mind as the beginning of a next one: totals of
/// totals go back some, and to the beginning.
const MARKS: usize = 20;

/// What rounding can take from the last place of a number, or add to it, and a
/// little more: it is done in many ways.
const ROUNDED: f64 = 0.6;

/// How often totals are looked for again without those that were found. More
/// is only needed for totals of totals of totals, each above its rows.
const ROUNDS: usize = 3;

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
    /// The same for cells whose number the file has.
    exact_decimals: Decimals,
    pub(super) order: Order,
    pub(super) units: Vec<String>,
    /// Whether it has more dates than numbers.
    pub(super) is_dates: bool,
    /// How many numbers it has.
    numbers: usize,
    /// What a sheet shows with some of them for thousands or millions, with
    /// the unit they have: `M€` for `€`.
    scales: HashMap<String, String>,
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
/// the row `header` if that is given. In the columns named in `fill`, an empty
/// cell means the one above it.
pub(super) fn tables_of(
    path: &Path,
    document: Document,
    header: Option<u32>,
    fill: &[String],
) -> Vec<Table> {
    let name = path.file_name().unwrap_or_default().to_string_lossy();
    let mut found = Vec::new();
    let (mut number, mut left) = (0, COPIED);
    for block in document.blocks {
        let Content::Table(table) = block.content else {
            continue;
        };
        number += 1;
        let (part, source) = match block.place.clone() {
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
        let (first_column, mut all) = (table.first_column, table.rows);
        let mut are_all_copied = cover(&mut all, table.tall, first_column, &mut left);
        let parts = parts_of(&all, header);
        let mut all = Rc::new(all);
        for part in parts.iter().filter(|_| !fill.is_empty()) {
            let (places, others) = places_of(fill, &all, part, first_column);
            if let Some(all) = Rc::get_mut(&mut all) {
                are_all_copied &= fill_down(all, part.rows.clone(), &places, &others, &mut left);
            }
        }
        for Part {
            names,
            rows,
            mut above,
            doubtful,
            ..
        } in parts
        {
            let mut table = Table {
                source: source.clone(),
                path: path.display().to_string(),
                part: part.clone(),
                ..Table::new(&all, names, rows)
            };
            let is_sheet = matches!(block.place, Some(Place::Sheet(_)));
            if !are_all_copied {
                table
                    .notes
                    .push("too many cells mean the one above them: not all rows have it".into());
            }
            // Those that parts of names are taken from aren't left out.
            let above_names = table.notes.len();
            // Among names, a number can be one of them, or a value beside them.
            if let Some(names) = names.map(|names| &all[names]) {
                let cells = names.cells.iter().filter(|cell| !cell.is_empty());
                let (words, numbers): (Vec<&String>, Vec<_>) =
                    cells.partition(|cell| is_name(cell) || kind(cell) != Kind::Number);
                if !numbers.is_empty() && numbers.len() < words.len() {
                    let first = numbers[0];
                    table.notes.push(format!(
                        "row {} has the names of the columns, but also the number {first}",
                        names.number
                    ));
                }
            }
            if !doubtful.is_empty() {
                table.notes.push(format!(
                    "{} counted as one of the rows, but could be the names of another table",
                    rows_named(&doubtful)
                ));
            }
            let upper = names.filter(|at| *at > 0 && header.is_none());
            if upper.is_some_and(|at| could_be_values(&all[at - 1], &all[at])) {
                table.notes.push(format!(
                    "row {} was taken for a part of the names of the columns: if it has values, \
                     say `header` {}",
                    all[upper.unwrap_or_default()].number,
                    all[upper.unwrap_or_default() - 1].number
                ));
            }
            table.leave_out_remarks(names);
            // Without a word, the names would be counted as a row.
            if let (None, Some(first)) = (names, table.rows.first()) {
                let first = all[*first].number;
                table.notes.push(format!(
                    "no names of columns found: if row {first} has them, say so with `header`"
                ));
            }
            let used = table.read_columns(names, first_column);
            above.retain(|number| !used.contains(number));
            if !above.is_empty() {
                let rows = rows_named(&above);
                let note = format!("{rows} left out: above the names of the columns");
                table.notes.insert(above_names, note);
            }
            table.leave_out_totals();
            table.note_remarks();
            if is_sheet {
                table.note_texts();
            }
            found.push(table);
        }
    }
    found
}

/// Bytes that the copies of cells for the rows below can take, in all tables of
/// a file. It is as much as all its text: more is no table.
const COPIED: usize = 256 << 20;

/// Have each row say what a cell above it says that covers it. `false` if that
/// takes more than what is `left`.
fn cover(rows: &mut [Row], mut tall: Vec<Tall>, first_column: u32, left: &mut usize) -> bool {
    tall.sort_unstable();
    let mut end = (0, 0);
    for Tall {
        column,
        first,
        last,
    } in tall
    {
        // One that begins below another's first row is none of a real sheet.
        let Some(at) = column
            .checked_sub(first_column)
            .filter(|_| (column, first) > end)
        else {
            continue;
        };
        end = (column, last);
        let Ok(begin) = rows.binary_search_by_key(&first, |row| row.number) else {
            continue;
        };
        let covered = rows[begin..].partition_point(|row| row.number <= last);
        let (own, below) = rows[begin..begin + covered].split_at_mut(1);
        for row in below {
            let cost = copy_down(&own[0], row, at as usize);
            match left.checked_sub(cost + std::mem::size_of::<u32>()) {
                Some(rest) => *left = rest,
                None => return false,
            }
        }
    }
    true
}

/// Have the cell of `row` at `at` say what that of the row `above` does, if it
/// is empty. Gives the bytes it takes.
fn copy_down(above: &Row, row: &mut Row, at: usize) -> usize {
    let Some(text) = above.cells.get(at).filter(|text| !text.is_empty()) else {
        return 0;
    };
    let longer = (at + 1).saturating_sub(row.cells.len());
    if longer > 0 {
        row.cells.resize(at + 1, String::new());
    } else if !row.cells[at].is_empty() {
        return 0;
    }
    row.cells[at].clone_from(text);
    let place = at as u32;
    let mark = |places: &mut Vec<u32>| {
        let next = places.partition_point(|own| *own < place);
        places.insert(next, place);
    };
    mark(&mut row.copies);
    if above.texts.binary_search(&place).is_ok() {
        mark(&mut row.texts);
    }
    if let Some(n) = exact(above, at) {
        let next = row.exact.partition_point(|(own, _)| *own < place);
        row.exact.insert(next, (place, n));
    }
    longer.max(1) * std::mem::size_of::<String>() + text.len()
}

/// The places of the columns of `part` that `fill` names, and which of its rows
/// are none of the table's: remarks, and the names once more.
fn places_of(
    fill: &[String],
    all: &Rc<Vec<Row>>,
    part: &Part,
    first_column: u32,
) -> (Vec<usize>, HashSet<usize>) {
    let mut table = Table::new(all, part.names, part.rows.clone());
    table.read_columns(part.names, first_column);
    let places = fill.iter().filter_map(|name| table.find(name)).collect();
    let mut others = table.rows_apart(part.names);
    let names = part.names.map(|at| &all[at].cells);
    others.extend(
        part.rows
            .clone()
            .filter(|at| names == Some(&all[*at].cells)),
    );
    (places, others)
}

/// Have the empty cells of `own` in the columns at `places` say what the one
/// above them does. Below a total, nothing says of what a row is. `others` are
/// passed over, but for the name of a group that stands alone. `false` if that
/// takes more than what is `left`.
fn fill_down(
    rows: &mut [Row],
    own: Range<usize>,
    places: &[usize],
    others: &HashSet<usize>,
    left: &mut usize,
) -> bool {
    let sums = Names::new();
    for at in places {
        let mut above: Option<usize> = None;
        for own in own.clone() {
            let is_other = others.contains(&own);
            let cell = rows[own].cells.get(*at).filter(|cell| !cell.is_empty());
            match (cell, above) {
                (Some(_), _) if is_other && filled(&rows[own]) > 1 => {}
                (Some(cell), _) => above = sums.find(cell, false).is_none().then_some(own),
                (None, Some(above)) if !is_other => {
                    let (before, rest) = rows.split_at_mut(own);
                    match left.checked_sub(copy_down(&before[above], &mut rest[0], *at)) {
                        Some(rest) => *left = rest,
                        None => return false,
                    }
                }
                _ => {}
            }
        }
    }
    true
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
    // `Company | Acme` stands above `City | Units`, not the numbers. That can
    // have an empty row below it as well.
    let have_own_names = |from: usize, end: usize| {
        let far = if end < rows.len() { end_of(end) } else { end };
        let below =
            || names_at(&rows[from..far], true).is_some_and(|names| from + names + 1 == end);
        names_at(&rows[from..end], true).is_some() || below()
    };
    // A list has nothing but single texts, from its name on. Lines such as
    // `Report: | Harbour` can stand above that, and below the list, and so can
    // the day it was made.
    let is_single = rows.iter().all(is_text_alone);
    let has_date = |row: &Row| row.cells.iter().any(|cell| kind(cell) == Kind::Date);
    let (mut lead, mut below) = (0, 0);
    for (at, row) in rows.iter().enumerate().rev().take_while(|_| is_single) {
        if !is_remark(row) && !has_date(row) {
            below += 1;
        } else if below > 1 {
            lead = at + 1;
            break;
        }
    }
    // But a list of days has them as its rows.
    let days = rows[lead..].iter().filter(|row| is_single && has_date(row));
    let is_list = is_single && days.count() * 2 < rows.len() - lead;
    let list = if is_list { lead } else { rows.len() };
    let mut parts: Vec<Part> = Vec::new();
    let mut at = 0;
    while at < rows.len() {
        let mut end = end_of(at);
        let mut doubtful = Vec::new();
        let mut is_title = end <= list && rows[at..end].iter().all(is_text_alone);
        // A list of days has a name of its own.
        is_title &= !is_single || names_at(&rows[at..end], true).is_none();
        // Below the title of all, names needn't be sure.
        let is_below_title = parts.iter().all(|part| part.is_title);
        let mut names = match is_title && end < rows.len() {
            true => None,
            false => names_at(&rows[at..end], !is_below_title),
        };
        // `2024 |` above `Units | Paid`, and an empty row below them.
        if names.is_some_and(|names| at + names + 1 < end) && end < rows.len() {
            let is_name = |cell: &String| is_name(cell);
            let are_names = |row: &Row| row.cells.iter().all(is_name);
            let lines = rows[at..end].iter();
            let lines = lines.skip_while(|row| filled(row) < 2 || is_remark(row));
            let mut lines = lines.take(1 + LINES_OF_TITLE + 1).enumerate();
            // `City | 1 | 2 | 3` below `Region | Q1 | |`.
            let is_open = |row: &Row, at: usize| row.cells.get(at).is_none_or(String::is_empty);
            let goes_on = end > at + 1 && {
                let mut own = rows[end - 1].cells.iter().enumerate();
                own.any(|(at, cell)| !cell.is_empty() && is_open(&rows[end - 2], at))
            };
            let is_last = |row: &Row| goes_on && row.number == rows[end - 1].number;
            let is_header =
                lines.all(|(n, row)| n <= LINES_OF_TITLE && (are_names(row) || is_last(row)));
            let next = end_of(end);
            if is_header && !have_own_names(end, next) {
                let below = names_at(&rows[at..next], true).filter(|names| at + names + 1 == end);
                (names, end) = below.map_or((names, end), |_| (below, next));
            }
        }
        if names.is_none() && end < rows.len() {
            // The empty row can be right below the names. But between titles
            // there can be one as well.
            let next = end_of(end);
            let are_titles =
                is_title && next < rows.len() && rows[end..next].iter().all(is_text_alone);
            let below = match are_titles || have_own_names(end, next) {
                true => None,
                // The day it was made is no name.
                false => {
                    let mut cells = rows[at..end].iter().flat_map(|row| &row.cells);
                    let has_names = !is_title || cells.all(|cell| is_name(cell));
                    names_at(&rows[at..next], !is_below_title || !has_names)
                }
            };
            names = below.filter(|names| at + names + 1 == end);
            // `City | 2024` can have the names, or be one of the rows.
            let has_number = |row: &Row| row.cells.iter().any(|cell| kind(cell) != Kind::Text);
            let is_doubtful = has_number(&rows[end]) && names_at(&rows[end..next], false).is_some();
            doubtful.extend((names.is_some() && is_doubtful).then(|| rows[end].number));
            // The names can have an empty row below them as well.
            let is_name = end == at + 1 && has_number(&rows[at]);
            let is_doubtful = is_name && names_at(&rows[at..next], false) == Some(0);
            doubtful.extend((names.is_none() && is_doubtful).then(|| rows[at].number));
            end = names.map_or(end, |_| next);
        }
        let is_doubtful = names.is_none() && names_at(&rows[at..end], false) == Some(0);
        doubtful.extend((is_doubtful && at > 0).then_some(rows[at].number));
        let names = names.map(|names| at + names);
        let rows_of = names.map_or(at, |names| names + 1)..end;
        let title = parts.last().filter(|last| last.is_title);
        let begin = title.map_or(at, |title| title.rows.start);
        let above = names.map_or(at..at, |names| begin..names);
        let is_long = is_list || above.len() > LINES_OF_TITLE;
        let has_number = |row: &Row| row.cells.iter().any(|cell| !is_name(cell));
        let is_told = |row: &Row| is_long || filled(row) > 1 || has_number(row);
        let above = above.filter(|at| is_told(&rows[*at]));
        let above: Vec<u32> = above.map(|at| rows[at].number).collect();
        let last = parts.pop();
        let (title, table) = match last.as_ref().is_some_and(|last| last.is_title) {
            true => (last, parts.pop()),
            false => (None, last),
        };
        if names.is_some() {
            // What stood before was no table, but the title of this one.
            parts.extend(table);
            parts.push(Part {
                above,
                doubtful,
                ..part(names, rows_of)
            });
        } else if is_title {
            // Whose title it is, the next one says.
            let begin = title.map_or(at, |title| title.rows.start);
            parts.extend(table);
            parts.push(Part {
                is_title,
                ..part(None, begin..end)
            });
        } else {
            // Without names of its own, it goes on with the table before.
            let mut own = table.or(title).unwrap_or_else(|| part(None, rows_of));
            own.rows.end = end;
            own.is_title = false;
            own.doubtful.extend(doubtful);
            parts.push(own);
        }
        at = end;
    }
    // One at the end is a remark on what is above.
    if let [.., table, title] = &mut parts[..] {
        if title.is_title {
            table.rows.end = title.rows.end;
            parts.pop();
        }
    }
    parts
}

/// Lines a title has at most. What is longer can be a list.
const LINES_OF_TITLE: usize = 3;

/// Whether `row` has nothing but a text, or is a line such as `Report: | 7`.
fn is_text_alone(row: &Row) -> bool {
    let mut texts = own_cells(row);
    let is_alone = texts.next().is_some_and(is_line) && texts.next().is_none();
    is_alone || is_remark(row)
}

/// Whether `cell` can stand alone above a table: `Boats of 2025`, `2025`, or
/// the day it was made.
fn is_line(cell: &str) -> bool {
    is_name(cell) || kind(cell) == Kind::Date
}

/// Whether `row` is a line such as `Report: | Harbour`.
fn is_remark(row: &Row) -> bool {
    let mut cells = own_cells(row);
    let is_open = |cell: &str| cell.ends_with([':', '：']);
    cells.next().is_some_and(is_open)
        && cells.next().is_some_and(|cell| !is_open(cell))
        && cells.next().is_none()
}

/// The place of the row with the names of the columns. After an empty row
/// that has to be sure: a total or a remark can stand there as well.
fn names_at(rows: &[Row], must_be_sure: bool) -> Option<usize> {
    // Names can be missing over a column or two, and a remark beside a row of
    // values makes it the widest. So the names are there or above.
    // `Report: | Harbour` above them, and titles.
    let begin = rows
        .iter()
        .take_while(|row| width_of(row) < 2 || is_remark(row));
    let begin = begin.count();
    // `| Units` above `Kiel | 3`
    let is_alone = |at: &usize| {
        let name = rows[*at].cells.iter().position(|cell| !cell.is_empty());
        let below = rows.get(at + 1);
        name.zip(below).is_some_and(|(name, below)| {
            let own = below.cells.get(name).filter(|cell| !cell.is_empty());
            name > 0
                && filled(&rows[*at]) == 1
                && filled(below) == 2
                && !below.cells[0].is_empty()
                && !is_remark(below)
                && own.is_some_and(|own| kind(own) != Kind::Text)
                && are_names(&rows[*at], &rows[at + 1..]) == Some(true)
                && names_at(&rows[at + 1..], false).is_none()
        })
    };
    if let Some(alone) = (0..begin).find(is_alone) {
        return Some(alone);
    }
    let mut remarks = (0..begin).filter(|at| is_remark(&rows[*at]));
    if let Some(remark) = remarks.next() {
        let below = names_at(&rows[begin..], must_be_sure).map(|at| begin + at);
        // But `City: | Units` above cities and units has names.
        let is_names = || {
            let mut cells = rows[remark].cells.iter().filter(|cell| !cell.is_empty());
            remark + 1 == begin
                && cells.all(|cell| kind(cell) == Kind::Text)
                && are_names(&rows[remark], &rows[begin..]) == Some(true)
        };
        return below.or_else(|| is_names().then_some(remark));
    }
    let widest = widest_of(rows)?;
    let are_named = |at: usize| are_names(&rows[at], &rows[at + 1..]);
    let has_names = |row: &Row| {
        let mut cells = row.cells.iter();
        cells.all(|cell| is_name(cell) && !cell.ends_with(':'))
    };
    // `City | Plan | | Actual |` has the names of the row below it, which says
    // what its empty cells are, and nothing below `City`.
    let goes_on = |at: usize| {
        let is_line = |row: &Row| row.cells.iter().any(|cell| cell.ends_with(':'));
        let Some(next) = rows.get(at + 1).filter(|next| !is_line(next)) else {
            return false;
        };
        let is_open = |column| rows[at].cells.get(column).is_none_or(String::is_empty);
        let mut own = next.cells.iter().enumerate();
        have_one_first(&rows[at], next)
            && own.any(|(column, own)| !own.is_empty() && is_open(column))
            && are_named(at + 1) == Some(true)
    };
    let last_of = |at: usize| {
        let last = (at..at + LINES_OF_TITLE).find(|at| !goes_on(*at));
        last.unwrap_or(at)
    };
    if are_named(widest) == Some(true) {
        // `Date | 2025-01-01` can stand above the names, and more such lines.
        let below = widest + 1..rows.len().min(widest + 1 + LINES_OF_TITLE);
        let next = below.into_iter().find(|at| has_names(&rows[*at]));
        let next = next.filter(|at| {
            !has_names(&rows[widest])
                && width_of(&rows[*at]) >= width_of(&rows[widest])
                && are_named(*at) == Some(true)
        });
        return Some(last_of(next.unwrap_or(widest)));
    }
    let mut above: Vec<usize> = (0..widest).filter(|at| width_of(&rows[*at]) > 1).collect();
    above.sort_by_key(|at| std::cmp::Reverse(width_of(&rows[*at])));
    let sure = above
        .iter()
        .copied()
        .find(|at| are_named(*at) == Some(true));
    if sure.is_some() || must_be_sure {
        return sure.map(last_of);
    }
    // Nothing but texts: the first row that isn't `Source: harbour`.
    above.sort_unstable();
    above.push(widest);
    // The day it was made can stand above the name of a list.
    let is_day = |at: usize| rows[at].cells.iter().any(|cell| kind(cell) == Kind::Date);
    above.extend((is_day(widest) && widest + 1 < rows.len()).then_some(widest + 1));
    let named = above.iter().copied().filter(|at| has_names(&rows[*at]));
    let mut places = named.chain([widest]);
    places.find(|at| are_named(*at).is_some())
}

/// Whether the name of the first column in `row` is that of `next` as well,
/// which has it again or has none. A row of values has its own. With nothing in
/// the corner, as in `| 2025 | | Total`, there have to be names below a gap.
fn have_one_first(row: &Row, next: &Row) -> bool {
    let is_there = |cells: &[String], at: usize| cells.get(at).is_some_and(|c| !c.is_empty());
    let first = row.cells.iter().position(|cell| !cell.is_empty());
    first.is_some_and(|first| {
        let is_one = !is_there(&next.cells, first) || next.cells[first] == row.cells[first];
        let mut gaps = (first..next.cells.len()).filter(|at| !is_there(&row.cells, *at));
        let begins_before = (0..first).any(|at| is_there(&next.cells, at));
        is_one || (begins_before && gaps.any(|at| is_there(&next.cells, at)))
    })
}

/// Whether nothing tells names in two rows from names and a first row of texts:
/// `| Q1 | Q2` above `North | pending | pending`.
fn could_be_values(above: &Row, names: &Row) -> bool {
    let is_there = |row: &Row, at: usize| row.cells.get(at).is_some_and(|cell| !cell.is_empty());
    let own = 1..names.cells.len();
    !names.is_apart
        && filled(above) > 1
        && !is_there(above, 0)
        && is_there(names, 0)
        && own
            .into_iter()
            .all(|at| is_there(above, at) || !is_there(names, at))
}

/// Whether `row` can have the names of the columns of the rows `below`, and
/// whether it surely has: there is a name above numbers or dates.
fn are_names(row: &Row, below: &[Row]) -> Option<bool> {
    let below = &below[..below.len().min(LOOKED_AT)];
    // `Rate: | 1.25` says nothing about the row above it, unless it is one of
    // many such lines.
    let (lines, others): (Vec<&Row>, Vec<&Row>) = below.iter().partition(|row| is_remark(row));
    let below = match others.is_empty() && filled(row) == 2 {
        true => lines,
        false => others,
    };
    if below.is_empty() {
        return None;
    }
    let (mut is_sure, mut is_like) = (false, false);
    // Numbers that are names if there are several of them: 2023 and 2024, also
    // with a sign of money, 1 to 12, `5 kg` and `10 kg`.
    let (mut years, mut prices): (Vec<f64>, Vec<f64>) = (Vec::new(), Vec::new());
    let mut counted: Vec<(usize, f64)> = Vec::new();
    let (mut measures, mut scales) = (0, 0);
    let (mut has_nothing, mut is_like_name, mut texts) = (false, false, 0);
    let named = row.cells.iter().enumerate();
    for (at, name) in named.filter(|(_, name)| !name.is_empty()) {
        // A value that goes on below says nothing more about its name.
        let own = below.iter().filter(|row| !is_copy(row, at));
        let cells = own.filter_map(|row| row.cells.get(at));
        let cells = cells.filter(|cell| !cell.is_empty());
        let kinds: Vec<Kind> = cells.clone().map(|cell| kind(cell)).collect();
        let is_most = |own: &Kind| kinds.iter().filter(|k| *k == own).count() * 2 > kinds.len();
        let Some(most) = [Kind::Number, Kind::Date].into_iter().find(is_most) else {
            continue;
        };
        if is_nothing(name) {
            has_nothing = true;
            continue;
        }
        if kind(name) != most {
            (is_sure, texts) = (true, texts + 1);
            continue;
        }
        // Numbers above numbers, and dates above dates.
        let own = number_of(name).filter(|_| most == Kind::Number)?;
        let is_year = is_year(&own);
        let units: Vec<String> = cells
            .clone()
            .filter_map(|cell| Some(number_of(cell)?.unit))
            .collect();
        let has_words = units.iter().filter(|unit| !is_amount(unit)).count() * 2 > units.len();
        match &own.unit[..] {
            // `2024` above amounts is a name.
            "" if is_year => match cells.clone().all(|cell| is_plain_year(cell)) {
                true => is_like = true,
                false => years.push(own.value),
            },
            "" => counted.push((at, own.value)),
            unit if is_year && is_money(unit) => prices.push(own.value),
            // One of them, as `5 kg` above `7 kg`, or `500 g` above `2 l`.
            unit if has_words || units.iter().any(|other| other == unit) => return None,
            "%" | TIME => measures += 1,
            unit if SCALES.contains(&unit) => scales += 1,
            _ if is_year => is_sure = true,
            unit if is_amount(unit) => return None,
            // `24h Change` is more likely a name, and `5 pending` a value.
            unit if unit.contains(' ') => (measures, is_like_name) = (measures + 1, true),
            _ => measures += 1,
        }
    }
    let have_step = |numbers: &[f64], fits: fn(f64) -> bool| {
        let step = numbers.get(1).map_or(0.0, |second| second - numbers[0]);
        let is_step = |two: &[f64]| (two[1] - two[0] - step).abs() < 1e-9;
        fits(step) && numbers.windows(2).all(is_step)
    };
    // `2024 | 2025 | 2024 | 2025`, with other names above them.
    let once = |numbers: &[f64]| {
        let again = numbers.iter().skip(1).position(|n| *n == numbers[0]);
        let len = again.map_or(numbers.len(), |again| again + 1);
        let is_round = |part: &[f64]| part == &numbers[..part.len()];
        match numbers.chunks(len.max(1)).all(is_round) {
            true => len,
            false => numbers.len(),
        }
    };
    let are_in_order =
        |numbers: &[f64]| have_step(&numbers[..once(numbers)], |step| step.abs() == 1.0);
    // Among many names, one can be a number: `0 | Year | Name | Sold`.
    if !counted.is_empty() && (texts < 2 || counted.len() >= texts) {
        // `Day | 1 | 2 | 3`, but not above `Lund | 2 | 3 | 4`. With nothing in
        // the corner, any steps will do.
        let own: Vec<f64> = counted.iter().map(|(_, n)| *n).collect();
        let next = counted.iter().map(|(at, _)| below[0].cells.get(*at));
        let next: Option<Vec<f64>> = next.map(|cell| Some(number_of(cell?)?.value)).collect();
        let first = |row: &Row| row.cells.first().cloned().unwrap_or_default();
        let is_corner = first(row).is_empty() && !first(below[0]).is_empty();
        let least = if is_corner || matches!(own[0], 0.0 | 1.0) {
            3
        } else {
            4
        };
        let fits: fn(f64) -> bool = match is_corner {
            true => |step| step > 0.0,
            false => |step| step == 1.0,
        };
        let has_name = kind(&first(row)) == Kind::Text;
        let is_next = next.is_some_and(|next| have_step(&next, fits));
        if !has_name || own.len() < least || !have_step(&own, fits) || is_next {
            return None;
        }
        is_sure = true;
    }
    // One can be a number as those below, `2023` beside `2024` is a name.
    is_sure |= are_in_order(&years) || are_in_order(&prices);
    is_sure |= measures > 0 && measures + scales > 1;
    let is_value = !is_like_name && measures + scales > 0;
    if !is_sure && (has_nothing || is_value || !prices.is_empty()) {
        return None;
    }
    // `Kiel | 2023` above other cities and years is one of them.
    (is_sure || !is_like).then_some(is_sure)
}

/// The number that `cell` is, whichever way it is written, also with a zero in
/// front as in the months `01` to `12`.
fn number_of(cell: &str) -> Option<Number> {
    let of_code = || {
        is_code(cell).then(|| Number {
            value: cell.parse().unwrap_or(0.0),
            unit: String::new(),
        })
    };
    let own = number(cell, Decimals::Point).or_else(|| number(cell, Decimals::Comma));
    own.or_else(of_code)
}

fn is_year(number: &Number) -> bool {
    number.value.fract() == 0.0 && (1900.0..=2100.0).contains(&number.value)
}

fn is_plain_year(cell: &str) -> bool {
    number_of(cell).is_some_and(|own| own.unit.is_empty() && is_year(&own))
}

/// Whether `cell` can be a name or a title: `Sales`, `2025`, `2024 Sales`.
fn is_name(cell: &str) -> bool {
    let is_own = |own: &Number| !is_amount(&own.unit) && !SCALES.contains(&&own.unit[..]);
    kind(cell) == Kind::Text || is_plain_year(cell) || number_of(cell).is_some_and(|n| is_own(&n))
}

/// Whether `cell` says that there is no value: `n/a`, or `---`.
fn is_nothing(cell: &str) -> bool {
    const NOTHING: &[&str] = &[
        "n/a", "#n/a", "na", "n.a.", "nan", "null", "none", "nil", "tbd", "k.a.", "k. a.", "s/d",
        "n/d", "н/д", "無", "无",
    ];
    // `#`, `%` and `€` are names.
    let is_line = plain(cell)
        .chars()
        .all(|c| " -\u{2014}\u{2015}_.\u{2026}?*".contains(c));
    is_line || NOTHING.contains(&&fold(cell)[..])
}

#[derive(Debug, Clone, Copy, PartialEq)]
enum Kind {
    Number,
    Date,
    Text,
}

fn kind(text: &str) -> Kind {
    let is_date = |order| date(text, order).is_some();
    let is_number = |decimals| number(text, decimals).is_some() || is_code(text);
    if is_date(Order::Day) || is_date(Order::Month) {
        Kind::Date
    } else if is_number(Decimals::Point) || is_number(Decimals::Comma) {
        Kind::Number
    } else {
        Kind::Text
    }
}

fn filled(row: &Row) -> usize {
    own_cells(row).count()
}

/// The same with those that a cell above goes on in: names can be in it.
fn width_of(row: &Row) -> usize {
    row.cells.iter().filter(|cell| !cell.is_empty()).count()
}

/// What the cells of `row` say in the file itself.
fn own_cells(row: &Row) -> impl Iterator<Item = &str> {
    let cells = row.cells.iter().enumerate();
    let own = cells.filter(|(at, cell)| !cell.is_empty() && !is_copy(row, *at));
    own.map(|(_, cell)| cell.as_str())
}

/// Whether the cell of `row` at `at` only has what the one above it says.
fn is_copy(row: &Row, at: usize) -> bool {
    row.copies.binary_search(&(at as u32)).is_ok()
}

/// `text` for comparing it: in small letters, and what is written in several
/// ways in one.
pub(super) fn fold(text: &str) -> String {
    let small = text.nfkc().flat_map(char::to_lowercase);
    // `İ` is made of `i` and this.
    let text: String = small.filter(|c| *c != '\u{307}').collect();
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
    // Of more than one word, and what Excel calls those of a pivot table.
    "sub-total",
    "grand total",
    "sous-total",
    "total général",
    "total general",
    "total geral",
    "totale complessivo",
    "ergebnis",
    "gesamtergebnis",
    "eindtotaal",
    "totalsumma",
    "suma końcowa",
    "celkový součet",
    "итог",
    "общий итог",
    "genel toplam",
    "集計",
    "汇总",
    "요약",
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

/// Some numbers of a column together.
#[derive(Debug, Default, Clone, Copy)]
struct Sum {
    sum: f64,
    count: usize,
    least: f64,
    most: f64,
}

impl Sum {
    fn of(n: f64) -> Self {
        Self {
            sum: n,
            count: 1,
            least: n,
            most: n,
        }
    }

    fn add(&mut self, other: Self) {
        *self = match self.count {
            0 => other,
            _ => Self {
                sum: self.sum + other.sum,
                count: self.count + other.count,
                least: self.least.min(other.least),
                most: self.most.max(other.most),
            },
        };
    }
}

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
    /// The column of the word.
    column: usize,
    /// Whether other rows have the same word there.
    is_repeated: bool,
    /// Whether its number has to be right to the last place: `Average` between
    /// other rows can be a mark, as `Good` is.
    is_exact: bool,
    /// Whether the texts before it are the name of a group, if there are some.
    /// If not, it can be a way to pay.
    beside: Option<bool>,
}

impl Label {
    /// Whether it is a word for an average beside others, and can as well be a
    /// mark or, as `Media`, a trade.
    fn is_loose(&self) -> bool {
        let is_beside = |is_group: bool| !is_group || !self.is_name;
        self.sums == Sums::Average && self.beside.is_some_and(is_beside)
    }
}

/// How often the rows of a table can be added up for totals with others within.
const LEVELS: usize = 16;

impl Table {
    /// One of `rows`, before anything is known of it.
    fn new(all: &Rc<Vec<Row>>, names: Option<usize>, rows: Range<usize>) -> Self {
        Self {
            source: String::new(),
            path: String::new(),
            part: String::new(),
            header: names.map(|at| all[at].number),
            columns: Vec::new(),
            all: all.clone(),
            rows: rows.collect(),
            values: Vec::new(),
            notes: Vec::new(),
        }
    }

    pub(super) fn row(&self, at: usize) -> &Row {
        &self.all[self.rows[at]]
    }

    /// What the cell of the row at `at` in `column` stands for.
    pub(super) fn value(&self, at: usize, column: usize) -> &Value {
        self.values[at].get(column).unwrap_or(&Value::Empty)
    }

    /// Whether the cell of the row at `at` in `column` is empty in the file,
    /// and has what the one above it says.
    pub(super) fn is_copy(&self, at: usize, column: usize) -> bool {
        is_copy(self.row(at), column)
    }

    /// What to say if `column` seems to have a name only in the first of the
    /// rows it is meant for.
    pub(super) fn note_gaps(&self, column: usize) -> Option<String> {
        let mut last: Option<String> = None;
        let mut gaps = Vec::new();
        let mut is_right_below = false;
        for at in 0..self.len() {
            let cell = self.row(at).cells.get(column).map_or("", String::as_str);
            match self.value(at, column) {
                // The first row has to have one.
                Value::Empty if last.is_none() => return None,
                Value::Empty => gaps.push(self.row(at).number),
                // Prices can be missing, and nothing above is meant.
                Value::Number(..) if !is_plain_year(cell) && !is_code(cell) => return None,
                _ => {
                    // Written twice, it is written in each row.
                    let own = Some(fold(cell));
                    if is_right_below && own == last {
                        return None;
                    }
                    last = own;
                }
            }
            is_right_below = gaps.last() != Some(&self.row(at).number);
        }
        (!gaps.is_empty()).then(|| {
            format!(
                "{}: empty in {}: if the one above is meant there, say so with `fill`",
                self.columns[column].name,
                rows_named(&gaps)
            )
        })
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
    /// Also lines such as `Rate: | 1.25`, with empty rows between them and the
    /// others.
    fn leave_out_remarks(&mut self, names: Option<usize>) {
        let all = &self.all;
        let apart = self.rows_apart(names);
        let names = names.map(|at| &all[at].cells);
        let others = || self.rows.iter().filter(|at| !apart.contains(at));
        // Where the others have such a line as well, it is one of them.
        let has_remarks = others().any(|at| is_remark(&all[*at]));
        let widest_other = others().map(|at| filled(&all[*at])).max();
        let widest = self.rows.iter().map(|at| filled(&all[*at])).max();
        let sums = Names::new();
        let is_sum = |row: &Row| {
            let first = own_cells(row).next();
            first.is_some_and(|cell| sums.find(cell, false).is_some())
        };
        let (mut alone, mut remarks) = (Vec::new(), Vec::new());
        self.rows.retain(|at| {
            let row = &all[*at];
            let is_apart = apart.contains(at);
            let mut texts = own_cells(row);
            let first = texts.next();
            let is_line = match is_apart {
                true => widest_other > Some(1) && first.is_some_and(is_line),
                false => widest > Some(2) && first.is_none_or(|cell| kind(cell) == Kind::Text),
            };
            // Beside a cell that is for several rows, it is one of them.
            if is_line && texts.next().is_none() && row.copies.is_empty() {
                alone.push(row.number);
                return false;
            }
            // `Total: | 7` is compared with the others.
            let is_apart = is_apart && widest_other.is_some() && !has_remarks;
            if is_apart && is_remark(row) && !is_sum(row) {
                remarks.push(row.number);
                return false;
            }
            names != Some(&row.cells)
        });
        for (rows, why) in [
            (alone, "a single text and nothing else"),
            (remarks, "a remark, with an empty row between it and others"),
        ] {
            if !rows.is_empty() {
                let rows = rows_named(&rows);
                self.notes.push(format!("{rows} left out: {why}"));
            }
        }
    }

    /// Which of `all` stand between empty rows and have nothing but single texts
    /// and lines such as `Rate: | 1.25`, or begin such a block with lines.
    fn rows_apart(&self, names: Option<usize>) -> HashSet<usize> {
        let all = &self.all;
        let blocks = self.rows.chunk_by(|_, next| !all[*next].is_apart);
        let mut apart = HashSet::new();
        for (place, block) in blocks.enumerate() {
            // Right below the names, it is one of the rows.
            let is_first = place == 0 && names.is_some() && !all[block[0]].is_apart;
            let is_alone = block.iter().all(|at| is_text_alone(&all[*at]));
            let lines = block.iter().take_while(|at| is_remark(&all[**at]));
            match is_alone {
                true if !is_first => apart.extend(block),
                false if place > 0 => apart.extend(lines),
                _ => {}
            }
        }
        apart
    }

    /// Say which rows could be remarks: lines such as `Rate: | 1.25`, where
    /// most rows are none.
    fn note_remarks(&mut self) {
        let rows = self.rows.iter().map(|at| &self.all[*at]);
        let remarks: Vec<u32> = rows
            .filter(|row| is_remark(row))
            .map(|row| row.number)
            .collect();
        if !remarks.is_empty() && remarks.len() * 2 <= self.rows.len() {
            self.notes.push(format!(
                "{} counted as one of the rows, but could be a remark",
                rows_named(&remarks)
            ));
        }
    }

    /// Read what the cells stand for. Gives the numbers of the rows above the
    /// names that these have a part from.
    fn read_columns(&mut self, header: Option<usize>, first_column: u32) -> Vec<u32> {
        let rows: Vec<&Row> = self.rows.iter().map(|at| &self.all[*at]).collect();
        let names: &[String] = header.map_or(&[], |at| &self.all[at].cells);
        let width = rows.iter().map(|row| row.cells.len()).max();
        // Names can go on in the row above, over columns with nothing in them.
        let above = header.filter(|at| *at > 0 && !self.all[*at].is_apart);
        let above = above.map(|at| (&self.all[at - 1], &self.all[at]));
        let above =
            above.filter(|(above, names)| filled(above) > 1 && have_one_first(above, names));
        let width = width.max(above.map(|(above, _)| above.cells.len()));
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
        let kind = Path::new(&self.path).extension().unwrap_or_default();
        let kind = kind.to_string_lossy().to_lowercase();
        let is_open_document = kind.starts_with("od") || kind.starts_with("ot");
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
                exact_decimals: votes.exact().or(all.exact()).unwrap_or(Decimals::Point),
                order: votes.order().or(order).unwrap_or(Order::Day),
                units: Vec::new(),
                scales: HashMap::new(),
                is_dates: false,
                numbers: 0,
                notes: Vec::new(),
            };
            let is_sure = [
                votes.decimals().or(all.decimals()).is_some(),
                votes.order().or(order).is_some(),
                // A sheet of OpenDocument is shown as its country does.
                votes.exact().or(all.exact()).is_some() || !is_open_document,
            ];
            let read = column.read(&cells_of(&filled[at], at), at, is_sure);
            for (row, value) in filled[at].iter().zip(read) {
                values[*row as usize][at] = value;
            }
            self.columns.push(column);
        }
        self.values = values;
        let used = header.map_or(Vec::new(), |header| self.add_titles(header));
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
        used
    }

    /// Tell columns of the same name apart by what stands above the names:
    /// `2024` and `2025` above `Units | Paid | Units | Paid`. A column with no
    /// name of its own has the one above, as `Region` beside `2024`. Gives the
    /// numbers of the rows of which everything is in a name.
    fn add_titles(&mut self, header: usize) -> Vec<u32> {
        let all = &self.all;
        // By the level above the names and the place in its row: where the title
        // of each column is from, and which are a part of a name.
        let mut from: Vec<Vec<Option<usize>>> = Vec::new();
        let mut used: HashSet<(usize, usize)> = HashSet::new();
        let names = &all[header].cells;
        let has_name = |at: usize| names.get(at).is_some_and(|name| !name.is_empty());
        let mut is_open: Vec<bool> = (0..self.columns.len()).map(|at| !has_name(at)).collect();
        let mut titles = vec![String::new(); self.columns.len()];
        for level in 1..=LINES_OF_TITLE.min(header) {
            let (row, next) = (&all[header - level], &all[header - level + 1]);
            if next.is_apart || filled(row) < 2 || is_remark(row) {
                break;
            }
            for (at, cell) in row.cells.iter().enumerate() {
                if is_line(cell) && !cell.is_empty() && is_open.get(at) == Some(&true) {
                    is_open[at] = false;
                    used.insert((level, at));
                    self.columns[at].name.clone_from(cell);
                }
            }
            // The first of the columns it is for has it.
            let mut title = None;
            let mut places = vec![None; titles.len()];
            for (at, own) in titles.iter_mut().enumerate() {
                let cell = row.cells.get(at).filter(|cell| !cell.is_empty());
                if let Some(cell) = cell {
                    // One that goes on below is there already.
                    let is_there = is_copy(next, at) || used.contains(&(level, at));
                    let is_new = is_line(cell) && !is_there;
                    title = is_new.then_some(at);
                }
                if let Some(title) = title {
                    let below = std::mem::take(own);
                    *own = format!("{} {below}", row.cells[title])
                        .trim_end()
                        .to_owned();
                }
                places[at] = title;
            }
            from.push(places);
            let mut same: HashMap<String, Vec<usize>> = HashMap::new();
            for (at, column) in self.columns.iter().enumerate() {
                same.entry(fold(&column.name)).or_default().push(at);
            }
            for places in same.into_values().filter(|places| places.len() > 1) {
                let own: HashSet<String> = places.iter().map(|at| fold(&titles[*at])).collect();
                if own.len() < places.len() || own.contains("") {
                    continue;
                }
                for at in places {
                    let name = &mut self.columns[at].name;
                    *name = format!("{} {name}", titles[at]);
                    let own = (1..).zip(&from);
                    used.extend(own.filter_map(|(level, from)| Some((level, from[at]?))));
                }
            }
        }
        let is_used = |level: &usize| {
            let (row, next) = (&all[header - level], &all[header - level + 1]);
            let mut cells = row.cells.iter().enumerate();
            cells.all(|(at, cell)| {
                cell.is_empty() || is_copy(next, at) || used.contains(&(*level, at))
            })
        };
        let rows = (1..=from.len()).filter(is_used);
        rows.map(|level| all[header - level].number).collect()
    }

    /// Say which numbers a sheet has as texts, beside others that are none: a
    /// sum in the sheet itself leaves them out.
    fn note_texts(&mut self) {
        let mut texts: HashMap<usize, Vec<usize>> = HashMap::new();
        for (at, values) in self.values.iter().enumerate() {
            let row = self.row(at);
            for (column, value) in values.iter().enumerate() {
                let is_text = matches!(value, Value::Number(..))
                    && !is_copy(row, column)
                    && exact(row, column).is_none()
                    && (row.cells[column].parse::<f64>().is_err()
                        || row.texts.binary_search(&(column as u32)).is_ok());
                if is_text {
                    texts.entry(column).or_default().push(at);
                }
            }
        }
        for (column, texts) in texts {
            if texts.len() < self.columns[column].numbers {
                let rows: Vec<u32> = texts.iter().map(|at| self.row(*at).number).collect();
                let note = format!(
                    "{}: {} counted, though text in the sheet, as {}",
                    self.columns[column].name,
                    rows_named(&rows),
                    self.row(texts[0]).cells[column]
                );
                self.columns[column].notes.push(note);
            }
        }
    }

    /// Leave out the rows that sum up others. Added to those, they would
    /// count everything twice.
    fn leave_out_totals(&mut self) {
        let (totals, counted) = self.totals();
        for (sums, why) in [
            (Sums::Total, "a total: not the sum of other rows"),
            (Sums::Average, "an average: not that of other rows"),
        ] {
            let rows = counted.iter().filter(|(_, label)| label.sums == sums);
            let numbers: Vec<u32> = rows.map(|(at, _)| self.row(*at).number).collect();
            if !numbers.is_empty() {
                let rows = rows_named(&numbers);
                self.notes
                    .push(format!("{rows} counted, though called {why}"));
            }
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
        // Some units can have been those of totals only.
        let columns = self.columns.iter_mut();
        let mut units: Vec<_> = columns.map(Column::without_units).collect();
        for row in &mut self.values {
            let columns = self.columns.iter_mut().zip(&mut units);
            for (value, (column, (units, places))) in row.iter_mut().zip(columns) {
                column.settle_unit(value, units, places);
            }
        }
    }

    /// The places of the rows that sum up others, with what they are and
    /// whether they are right, and of rows that only have such a name.
    ///
    /// Such a row has a name for it, or nothing but numbers and fewer cells
    /// than all before it. Its numbers are what the rows above come to: all of
    /// them, or those since another total; or what the rows below it do.
    fn totals(&self) -> (Vec<Summed>, Vec<(usize, Label)>) {
        let names = Names::new();
        // The last text above each row in every column, of the table's own rows.
        // The name of a group can stand only in its first one.
        let mut before: HashMap<usize, &str> = HashMap::new();
        let label = |at| {
            let label = self.label(at, &before, &names);
            if label.is_none_or(|label| !label.is_name && !label.is_all) {
                before.extend(self.texts_of(at));
            }
            label
        };
        let mut labels: Vec<_> = (0..self.len()).map(label).collect();
        // The rows with the same word for an average.
        let mut same: HashMap<(usize, String), Vec<usize>> = HashMap::new();
        for (at, label) in labels.iter().enumerate() {
            if let Some(label) = label.filter(|label| label.sums == Sums::Average) {
                let word = self.row(at).cells.get(label.column);
                let key = (
                    label.column,
                    word.map_or_else(String::new, |word| fold(word)),
                );
                same.entry(key).or_default().push(at);
            }
        }
        for places in same.values() {
            let is_between = self.is_followed(places[0])
                && labels.get(places[0] + 1).is_some_and(Option::is_none);
            for at in places {
                if let Some(label) = &mut labels[*at] {
                    label.is_repeated = places.len() > 1;
                    // The group before it can have a single row.
                    let is_loose = label.is_loose();
                    if label.is_repeated || !(label.is_all || is_loose) {
                        label.least = 1;
                    }
                    let is_mark = label.is_all || is_loose;
                    label.is_exact = is_mark && places.len() == 1 && is_between;
                }
            }
        }
        // The rows with the same word for a total beside other texts, and
        // whether these are the name of a group.
        type Places = Vec<(usize, bool)>;
        let mut beside: HashMap<(usize, String), Places> = HashMap::new();
        for (at, label) in labels.iter().enumerate() {
            let label = label.filter(|label| label.sums == Sums::Total);
            if let Some((label, is_group)) = label.and_then(|label| Some((label, label.beside?))) {
                let word = self.row(at).cells.get(label.column);
                let key = (
                    label.column,
                    word.map_or_else(String::new, |word| fold(word)),
                );
                beside.entry(key).or_default().push((at, is_group));
            }
        }
        let (mut found, mut open) = self.totals_among(&labels, HashMap::new());
        // One for each group is right nearly everywhere. A mark that many rows
        // have is it by chance, now and then.
        let (mut marks, mut wrong) = (Vec::new(), HashMap::new());
        let mut same: Vec<_> = same.into_values().collect();
        same.sort_unstable();
        let changes = OnceCell::new();
        for places in same {
            let own = |at: &usize| found.binary_search_by_key(at, |(at, _)| *at).ok();
            // Where all numbers are 1, a mark is an average as well.
            let is_plain = |at: usize| {
                let label = labels[at].filter(|label| label.is_name && !label.is_loose());
                let mut before = self.values[at].iter().take(label.map_or(0, |l| l.column));
                label.is_some() && !before.any(|value| matches!(value, Value::Date(_)))
            };
            // Whether not all of these rows have the same in a column where
            // the row at `at` has a number.
            let differ = |at: usize, rows: Range<usize>| {
                let changes = changes.get_or_init(|| self.changes(&labels));
                self.numbers(at).iter().any(|(i, ..)| {
                    let of = changes.get(i).map_or(&[][..], Vec::as_slice);
                    let next = of.partition_point(|(before, _)| *before < rows.start);
                    of.get(next).is_some_and(|(_, at)| *at < rows.end)
                })
            };
            // An average can stand above its rows, too.
            let is_proven = |i: usize| {
                let begin = i.checked_sub(1).map_or(0, |i| places[i] + 1);
                let end = places.get(i + 1).copied().unwrap_or(self.len());
                let sides = [begin..places[i], places[i] + 1..end];
                sides.into_iter().any(|rows| differ(places[i], rows))
            };
            let is_clear = places.len() == 1 && is_plain(places[0]);
            if !is_clear && !(0..places.len()).any(is_proven) {
                marks.extend(places);
                continue;
            }
            if places.len() == 1 {
                continue;
            }
            let is_right = |i: &usize| {
                let at = places[*i];
                // Two can only stand together at the end: for the last group,
                // and for all.
                let is_apart = *i == 0
                    || i + 1 == places.len()
                    || labels[places[i - 1] + 1..at].iter().any(Option::is_none);
                is_apart && own(&at).is_some_and(|i| found[i].1 .1)
            };
            if (0..places.len()).filter(is_right).count() * 4 < places.len() * 3 {
                marks.extend(places);
            } else {
                let odd = places.into_iter().filter(|at| own(at).is_none());
                wrong.extend(odd.map(|at| (at, (Sums::Average, false))));
            }
        }
        // `total` as a way to pay is right by chance, now and then.
        for places in beside.into_values() {
            let is_right = |at: usize| {
                let own = found.binary_search_by_key(&at, |(at, _)| *at);
                own.is_ok_and(|i| found[i].1 .1)
            };
            let right = places.iter().filter(|(at, _)| is_right(*at)).count();
            let is_all = places.len() > 3 && right * 2 < places.len();
            let loose = places.iter().filter(|(_, is_group)| !is_group);
            let (loose, own): (Vec<bool>, Vec<usize>) =
                loose.map(|(at, _)| (is_right(*at), *at)).unzip();
            let right = loose.iter().filter(|is_right| **is_right).count();
            if is_all {
                marks.extend(places.into_iter().map(|(at, _)| at));
            } else if loose.len() > 1 && right * 4 < loose.len() * 3 {
                marks.extend(own);
            }
        }
        let labels_of = |at: usize| labels[at].take().map(|label| (at, label));
        let marks: Vec<_> = marks.into_iter().filter_map(labels_of).collect();
        if !marks.is_empty() || !wrong.is_empty() {
            // The others can be right without them, or with them.
            (found, open) = self.totals_among(&labels, wrong);
        }
        // Most who write `Media` beside something mean the trade.
        let is_told = |(at, label): &(usize, Label)| {
            (label.is_name || label.beside.is_none()) && !self.numbers(*at).is_empty()
        };
        open.extend(marks.into_iter().filter(is_told));
        open.sort_unstable_by_key(|(at, _)| *at);
        (found, open)
    }

    /// For each column, the rows without a label whose number is another than
    /// that of the last one before, which comes first.
    fn changes(&self, labels: &[Option<Label>]) -> HashMap<usize, Vec<(usize, usize)>> {
        let mut last: HashMap<usize, (usize, f64)> = HashMap::new();
        let mut changes: HashMap<usize, Vec<_>> = HashMap::new();
        for at in (0..self.len()).filter(|at| labels[*at].is_none()) {
            for (i, n, _) in self.numbers(at) {
                match last.insert(i, (at, n)) {
                    Some((before, own)) if own != n => {
                        changes.entry(i).or_default().push((before, at));
                    }
                    _ => {}
                }
            }
        }
        changes
    }

    /// Whether another row comes right after the one at `at`.
    fn is_followed(&self, at: usize) -> bool {
        let next = self.rows.get(at + 1);
        next.is_some_and(|next| !self.all[*next].is_apart)
    }

    /// The same, with the words the rows have, and what is `known` of some.
    fn totals_among(
        &self,
        labels: &[Option<Label>],
        mut known: HashMap<usize, (Sums, bool)>,
    ) -> (Vec<Summed>, Vec<(usize, Label)>) {
        let (mut found, mut open) = self.totals_below(labels, &known);
        for _ in 0..ROUNDS {
            let more = self.totals_above(labels, &open, &found);
            if more.is_empty() {
                break;
            }
            // Without them, one below can be right after all.
            known.extend(more.into_iter().map(|(at, sums)| (at, (sums, true))));
            (found, open) = self.totals_below(labels, &known);
        }
        // `Media` that is an average of nothing is a trade.
        open.retain(|(_, label)| label.is_name);
        (found, open)
    }

    /// The totals and averages that stand below the rows they are of, and
    /// those that are `known`. And the rows that are called one, and are not
    /// that of the rows above them.
    fn totals_below(
        &self,
        labels: &[Option<Label>],
        known: &HashMap<usize, (Sums, bool)>,
    ) -> (Vec<Summed>, Vec<(usize, Label)>) {
        type Of = HashMap<usize, Sum>;
        let add = |sums: &mut Of, i: usize, own: Sum| sums.entry(i).or_default().add(own);
        let mut found = Vec::new();
        let mut open = Vec::new();
        // The sum and the count of each column, from one total to the next.
        let mut parts = vec![(0, Of::new())];
        // The same since the last average.
        let mut last = (0, Of::new());
        let has_averages = labels.iter().flatten().any(|l| l.sums == Sums::Average);
        // Whether there were only such rows until now.
        let mut is_begin = true;
        let mut fewest = usize::MAX;
        for (at, label) in labels.iter().copied().enumerate() {
            let numbers = self.numbers(at);
            let cells = filled(self.row(at));
            let is_bare = cells < fewest && cells == numbers.len();
            let own = known.get(&at).copied();
            let is_last = !self.is_followed(at);
            let is_average = label.is_some_and(|label| label.sums == Sums::Average);
            let own = own.or_else(|| {
                if at == 0 || numbers.is_empty() || (label.is_none() && !is_bare) {
                    return None;
                }
                let comes_to = |sums: &Of| {
                    self.comes_to(at, label, |i| sums.get(&i).copied().unwrap_or_default())
                };
                // One of several averages is that of the rows since the one
                // before. At the end, or right below that, it can be of all.
                let is_own = label.is_some_and(|label| is_average && label.is_repeated)
                    && !is_last
                    && !last.1.is_empty();
                let begin = if is_own { last.0 } else { 0 };
                let mut is_right = is_average && comes_to(&last.1);
                // From the last total on, from the one before it, and so on.
                let mut sums = Of::new();
                for (from, part) in parts.iter().rev() {
                    if is_right || *from < begin {
                        break;
                    }
                    for (i, ..) in &numbers {
                        if let Some(own) = part.get(i) {
                            add(&mut sums, *i, *own);
                        }
                    }
                    is_right = comes_to(&sums);
                }
                let is_one = is_right || (is_last && label.is_some_and(|label| label.is_all));
                is_one.then(|| (label.map_or(Sums::Total, |label| label.sums), is_right))
            });
            if let Some(own) = own {
                found.push((at, own));
                match own.0 {
                    Sums::Total => parts.push((at, Of::new())),
                    Sums::Average => last = (at, Of::new()),
                }
                if parts.len() > MARKS {
                    for (i, own) in parts.remove(1).1 {
                        add(&mut parts[0].1, i, own);
                    }
                }
                continue;
            }
            let label = label.filter(|_| !numbers.is_empty());
            open.extend(label.map(|label| (at, label)));
            is_begin &= label.is_some();
            for (i, own, _) in numbers {
                if let Some((_, part)) = parts.last_mut() {
                    add(part, i, Sum::of(own));
                }
                if has_averages {
                    add(&mut last.1, i, Sum::of(own));
                }
            }
            if is_average {
                last = (at, Of::new());
            }
            if is_begin && parts.len() < MARKS {
                // Below a total of all, the next ones begin anew.
                parts.push((at, Of::new()));
            }
            fewest = fewest.min(cells);
        }
        (found, open)
    }

    /// The totals and averages among those that are `open` that stand above
    /// the rows they are of, or below them in the last table. `found` are
    /// those that are known already.
    fn totals_above(
        &self,
        labels: &[Option<Label>],
        open: &[(usize, Label)],
        found: &[Summed],
    ) -> Vec<(usize, Sums)> {
        let sums_of = |rows: Range<usize>, out: &HashSet<usize>| {
            let mut sums: HashMap<usize, Sum> = HashMap::new();
            for at in rows.filter(|at| !out.contains(at)) {
                for (i, n, _) in self.numbers(at) {
                    sums.entry(i).or_default().add(Sum::of(n));
                }
            }
            sums
        };
        // A row called an average can also be one like the others. So all is
        // tried with those, and without them.
        let places = |sums: Sums| {
            let own = open.iter().filter(move |(_, label)| label.sums == sums);
            own.map(|(at, _)| *at)
        };
        let known: HashSet<usize> = found.iter().map(|(at, _)| *at).collect();
        let mut ends = known.clone();
        ends.extend(places(Sums::Total));
        let mut ways = vec![(known, ends)];
        if places(Sums::Average).next().is_some() {
            let mut way = ways[0].clone();
            way.0.extend(places(Sums::Average));
            way.1.extend(places(Sums::Average));
            ways.push(way);
        }
        let mut above = Vec::new();
        let left = Cell::new(LEVELS * self.len());
        for (n, (at, label)) in open.iter().enumerate().rev() {
            let is_first = n < MARKS && open[0].0 + n == *at;
            // One average ends at the next.
            let ways_of = match label.sums {
                Sums::Total => &ways[..],
                Sums::Average => &ways[ways.len() - 1..],
            };
            let is_right = ways_of.iter().any(|(out, ends)| {
                let is_sum_of = |rows: Range<usize>| {
                    let sums = sums_of(rows, out);
                    self.comes_to(*at, Some(*label), |i| {
                        sums.get(&i).copied().unwrap_or_default()
                    })
                };
                let mut after = (at + 1..self.len()).filter(|at| ends.contains(at));
                let end = after.next();
                // `Land | Land Total` goes on over `Land | Region | Region Total`.
                let is_within =
                    |at: &usize| labels[*at].is_some_and(|own| own.column > label.column);
                let is_wide = left.get() > 0 && end.is_some_and(|end| is_within(&end));
                let mut wide = || {
                    let end = after.find(|at| !is_within(at)).unwrap_or(self.len());
                    left.set(left.get().saturating_sub(end - at));
                    end
                };
                // Those that stand first can be those of all others.
                is_sum_of(at + 1..end.unwrap_or(self.len()))
                    || (is_wide && is_sum_of(at + 1..wide()))
                    || (is_first && is_sum_of(at + 1..self.len()))
            });
            if is_right {
                for (out, _) in &mut ways {
                    out.insert(*at);
                }
                above.push((*at, label.sums));
            }
        }
        above
    }

    /// The numbers of the row at `at`, with the places of their columns, and
    /// whether they are shares.
    fn numbers(&self, at: usize) -> Vec<(usize, f64, bool)> {
        let values = self.values[at].iter().enumerate();
        let values = values.filter(|(i, _)| !self.is_copy(at, *i));
        let numbers = values.filter_map(|(i, value)| match value {
            Value::Number(n, unit) => Some((i, *n, is_share(&self.columns[i].units[*unit]))),
            _ => None,
        });
        numbers.collect()
    }

    /// Whether the numbers of the row at `at` are what others come to, whose
    /// sum and count `sums` has for each column.
    fn comes_to(&self, at: usize, label: Option<Label>, sums: impl Fn(usize) -> Sum) -> bool {
        let (what, least) = label.map_or((Sums::Total, 2), |label| (label.sums, label.least));
        let numbers = self.numbers(at);
        // Beside amounts, shares needn't add up: `growth` doesn't.
        let has_amounts = numbers.iter().any(|(.., is_share)| !is_share);
        let (mut right, mut weak, mut wrong, mut most) = (0, 0, 0, 0);
        for (i, own, _) in numbers
            .iter()
            .filter(|(.., is_share)| !(*is_share && has_amounts))
        {
            let of = sums(*i);
            let (sum, count) = (of.sum, of.count);
            let n = match what {
                Sums::Total => sum,
                Sums::Average => sum / count.max(1) as f64,
            };
            let cell = self.row(at).cells.get(*i);
            let rounded = cell.and_then(|cell| rounded(cell, *own));
            let near = rounded.unwrap_or(match label {
                Some(label) if label.is_exact => 1e-9,
                _ => ROUNDED,
            });
            let near_all = own.abs() * 1e-9;
            let near = near.max(near_all);
            // Many a whole number is about the average, and `2025` is that of
            // a column with nothing else.
            let is_about = what == Sums::Average && rounded.is_none();
            let is_same = what == Sums::Average && count > 1 && of.least == of.most;
            // `3` after 1 and 2 can be the number of the row.
            let count_of_all = count as f64;
            let is_running =
                *own == count_of_all + 1.0 && sum == count_of_all * (count_of_all + 1.0) / 2.0;
            if count < least || (n - own).abs() > near {
                wrong += 1;
            } else if *own == 0.0
                || is_running
                || is_same
                || (is_about && (n - own).abs() > near_all)
            {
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

    /// The texts of the row at `at`, with the places of their columns.
    fn texts_of(&self, at: usize) -> impl Iterator<Item = (usize, &str)> {
        let cells = self.row(at).cells.iter().enumerate();
        let texts = cells.filter(move |(i, _)| match self.value(at, *i) {
            _ if self.is_copy(at, *i) => false,
            Value::Text => true,
            // `2024 total`
            Value::Number(_, unit) => !is_amount(&self.columns[*i].units[*unit]),
            _ => false,
        });
        texts.map(|(i, cell)| (i, cell.as_str()))
    }

    /// What the words in the row at `at` say it sums up, if they do. `before`
    /// are the last texts above it, of rows that sum up nothing.
    fn label(&self, at: usize, before: &HashMap<usize, &str>, names: &Names) -> Option<Label> {
        let texts_of = |at| self.texts_of(at);
        let (column, first) = texts_of(at).next()?;
        let of_first = names.find(first, false).map(|(sums, is_all)| {
            // `Media` is an average in Rome, and a trade elsewhere.
            let is_media = sums == Sums::Average && fold(first) == "media";
            Label {
                sums,
                is_all: is_all && !is_media,
                is_name: !is_media,
                least: match sums {
                    Sums::Total => 1,
                    Sums::Average => 2,
                },
                column,
                is_repeated: false,
                is_exact: false,
                beside: None,
            }
        });
        if of_first.is_some_and(|label| label.is_name) {
            return of_first;
        }
        let others = texts_of(at).enumerate().skip(1);
        let others = others.filter_map(|(place, (column, cell))| {
            let (sums, is_whole) = names.find(cell, false)?;
            let own = (place, column, cell);
            let label = self.label_beside(at, own, (sums, is_whole), before)?;
            Some((label, is_whole))
        });
        // `Total` says more than `Total Station` before it, and that more than
        // `Media`.
        let first_one = others.min_by_key(|(label, is_whole)| (!label.is_name, !is_whole));
        first_one.map(|(label, _)| label).or(of_first)
    }

    /// What `cell` says in the row at `at`, which has other texts before it: as
    /// many as its `place`.
    fn label_beside(
        &self,
        at: usize,
        (place, own_column, cell): (usize, usize, &str),
        (sums, is_whole): (Sums, bool),
        before: &HashMap<usize, &str>,
    ) -> Option<Label> {
        let texts_of = |at| self.texts_of(at);
        let column = texts_of(at).next()?.0;
        // After the numbers, in `Lyon | 8 | total`, it can say how it was paid.
        let numbers = self.numbers(at);
        let last = numbers.last().map(|(i, ..)| *i);
        let is_beside = last.is_none_or(|last| own_column < last || column > last);
        if !is_beside && !is_whole {
            return None;
        }
        // `North | Subtotal` below other rows of the north, or above them.
        let is_same = |a: &str, b: &str| a == b || fold(a) == fold(b);
        let mut begin = texts_of(at).take(place);
        let is_below = begin.all(|(i, own)| before.get(&i).is_some_and(|name| is_same(name, own)));
        let is_above = || {
            let next = Some(at + 1).filter(|_| self.is_followed(at));
            let next = next.map(|next| &self.row(next).cells);
            let is_there = |i: usize, own: &str| next?.get(i).map(|name| is_same(name, own));
            let mut begin = texts_of(at).take(place);
            begin.all(|(i, own)| is_there(i, own) == Some(true))
        };
        let is_group = is_beside && (is_below || is_above());
        // `North | North Subtotal`, or `Summe Nord`.
        let has_name = || {
            let own = format!(" {} ", words::of(cell));
            let mut names = texts_of(at).take(place).map(|(_, name)| words::of(name));
            names.any(|name| !name.is_empty() && own.contains(&format!(" {name} ")))
        };
        let is_of_group = is_group && (is_whole || has_name());
        // After the numbers it is a mark.
        if sums == Sums::Average && !is_beside {
            return None;
        }
        let is_media = fold(cell) == "media";
        Some(Label {
            sums,
            is_all: is_group && is_whole && !is_media,
            is_name: !is_media,
            least: match sums {
                Sums::Total if is_of_group => 1,
                _ => 2,
            },
            column: own_column,
            is_repeated: false,
            is_exact: false,
            beside: Some(is_group),
        })
    }

    /// What to say if `name` is that of the column at `at` and the letter of
    /// another.
    pub(super) fn note_letter(&self, name: &str, at: usize) -> Option<String> {
        let other = self.columns.iter().position(|c| c.letter == name)?;
        let (own, other) = (&self.columns[at], &self.columns[other]);
        (own.letter != name).then(|| {
            format!(
                "{name} was taken as the name of column {}; column {name} is \"{}\"",
                own.letter, other.name
            )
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
            let is_plain = cell.bytes().all(|b| b.is_ascii_digit());
            if exact.is_none() && is_plain && !is_code(cell) {
                votes.numbers += 1;
                continue;
            }
            let ways = [Decimals::Point, Decimals::Comma].map(|way| number(cell, way));
            votes.numbers += usize::from(exact.is_some() || ways.iter().any(Option::is_some));
            let only = match &ways {
                [Some(_), None] => Some(Decimals::Point),
                [None, Some(_)] => Some(Decimals::Comma),
                // `1.500 k€` fits both ways.
                [Some(a), Some(b)] if a.value != b.value => exact
                    .filter(|_| is_share(&a.unit) || without_scale(&a.unit, false) == a.unit)
                    .and_then(|n| Some(meant(cell, n)?.1)),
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
    match is_share(&found.0.unit) {
        true => shown(cell, n * 100.0),
        false => Some(found),
    }
}

/// How far the number `n` of `cell` can be from the exact one, being rounded.
/// `None` for one without decimals.
fn rounded(cell: &str, n: f64) -> Option<f64> {
    match cell.matches(':').count() {
        0 => {}
        1 => return Some(ROUNDED / 60.0),
        _ => return Some(ROUNDED / 3600.0),
    }
    let (_, decimals) = shown(cell, n)?;
    let cell = plain(cell);
    // The point in `Rs.21` belongs to the sign, but not that in `.21`.
    let is_digit = |c: char| c.is_ascii_digit();
    let (begin, end) = (cell.find(is_digit)?, cell.rfind(is_digit)? + 1);
    let before = cell[..begin].strip_suffix(decimals.sign());
    let is_sign =
        |before: &&str| before.ends_with(char::is_alphabetic) || is_money(cell[..begin].trim());
    // `1.2E+08`
    let body = &cell[begin..end];
    let (body, power) = body.split_once(['e', 'E']).unwrap_or((body, "0"));
    let after = match before.filter(|before| !is_sign(before)) {
        Some(_) => body,
        None => body.rsplit_once(decimals.sign())?.1,
    };
    let (decimals, power) = (after.len() as i32, power.parse::<i32>().ok()?);
    (decimals > 0).then(|| ROUNDED * 10f64.powi(power.saturating_sub(decimals)))
}

/// Whether `cell` shows the number `n` as `shown`, being rounded, and not `1.5`
/// for 1.5 million.
pub(super) fn is_rounded(cell: &str, shown: f64, n: f64) -> bool {
    (shown - n).abs() <= rounded(cell, n).unwrap_or(ROUNDED).max(n.abs() * 1e-9)
}

impl Column {
    /// Read `cells`, which are those at `at` of their rows. Where `is_sure`
    /// says that nothing told how numbers and dates are written, or the numbers
    /// a sheet shows, and that matters, it is noted.
    fn read(&mut self, cells: &[(&Row, &str)], at: usize, is_sure: [bool; 3]) -> Vec<Value> {
        let mut units = HashMap::new();
        let values = cells.iter();
        let values = values.map(|(row, cell)| self.value(row, at, cell, &mut units));
        let mut values: Vec<Value> = values.collect();
        // `0.0M` beside `2.5M` has no unit either, but `0.5M` for 0.5 has.
        if !self.scales.is_empty() {
            for (value, (row, cell)) in values.iter_mut().zip(cells) {
                if let Value::Number(n, unit) = value {
                    let own = self.scales.get(&self.units[*unit]).cloned();
                    let is_none = || !plain(cell).contains(|c| matches!(c, '1'..='9'));
                    let own = own.filter(|_| exact(row, at).is_some() && n.abs() < 1.0);
                    let own = own.filter(|_| is_none());
                    if let Some(own) = own {
                        *unit = self.unit(&own, &mut units);
                    }
                }
            }
        }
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
        if others > 1
            || (others == 1
                && count(|unit| !is_amount(unit))
                    < count(|unit| is_amount(unit) && unit != OF_OTHERS))
        {
            for value in &mut values {
                if matches!(value, Value::Number(_, unit) if !is_amount(&units[*unit])) {
                    *value = Value::Text;
                }
            }
        }
        self.settle_dates(cells, &mut values);
        if let Some(open) = self.units.iter().position(|unit| unit == OF_OTHERS) {
            let used = values.iter().filter_map(|value| match value {
                Value::Number(_, unit) if *unit != open => Some(*unit),
                _ => None,
            });
            let used: HashSet<usize> = used.collect();
            let only = used.iter().next().filter(|_| used.len() == 1);
            self.units[open] = only.map_or_else(String::new, |only| self.units[*only].clone());
        }
        let (units, mut places) = self.without_units();
        for value in &mut values {
            self.settle_unit(value, &units, &mut places);
        }
        // `1.500 TEUR` for 1500 is 1500 of these, or 1500 euros.
        let scaled = cells.iter().filter(|(row, cell)| {
            let is_open = !is_sure[2] && cell.contains(['.', ',']);
            is_open && cell.contains(char::is_alphabetic) && exact(row, at).is_some()
        });
        let scaled = scaled.take(LOOKED_AT).find_map(|(row, cell)| {
            let n = exact(row, at)?;
            let of = |way| OfSheet::read(cell, n, way).unit;
            let (point, comma) = (of(Decimals::Point), of(Decimals::Comma));
            let own = if self.exact_decimals == Decimals::Point {
                &point
            } else {
                &comma
            };
            let read = format!("{n} {own}");
            (point != comma).then(|| (cell, read.trim_end().to_owned()))
        });
        if let Some((cell, read)) = scaled {
            self.notes.push(format!(
                "{}: nothing tells whether {cell} has decimals; it was read as {read}",
                self.name
            ));
        }
        let open = cells.iter().zip(&values);
        let open = open.filter(|((row, cell), _)| !is_exact(row, at, cell));
        for ((_, cell), value) in open {
            let is_number = matches!(value, Value::Number(..));
            if is_number && !is_sure[0] && self.notes.is_empty() {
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
            let is_date = matches!(value, Value::Date(_));
            if is_date && !is_sure[1] && self.notes.is_empty() {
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
        let is_plain = cell.bytes().all(|b| b.is_ascii_digit()) && !is_code(cell);
        if let Some(n) = (is_plain && exact.is_none())
            .then(|| cell.parse().ok())
            .flatten()
        {
            return Value::Number(n, self.unit("", units));
        }
        if let Some(date) = date(cell, self.order) {
            return Value::Date(date);
        }
        if let Some(n) = exact {
            let own = OfSheet::read(cell, n, self.exact_decimals);
            let scale = own.scale.map(|scale| (scale, own.unit.clone()));
            self.scales.extend(scale);
            return Value::Number(own.value, self.unit(&own.unit, units));
        }
        match number(cell, self.decimals) {
            Some(shown) => Value::Number(shown.value, self.unit(&shown.unit, units)),
            None => Value::Text,
        }
    }

    /// Take its units away, to add those again that its values have.
    fn without_units(&mut self) -> (Vec<String>, HashMap<String, usize>) {
        self.numbers = 0;
        (std::mem::take(&mut self.units), HashMap::new())
    }

    /// Count `value` if it is a number, and add its unit again. `units` are
    /// those from before, `places` those from now on.
    fn settle_unit(
        &mut self,
        value: &mut Value,
        units: &[String],
        places: &mut HashMap<String, usize>,
    ) {
        if let Value::Number(_, unit) = value {
            self.numbers += 1;
            *unit = self.unit(&units[*unit], places);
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

/// What a cell of a sheet stands for, which has a number and a format.
struct OfSheet {
    value: f64,
    unit: String,
    /// What was shown with it for thousands or millions.
    scale: Option<String>,
}

impl OfSheet {
    /// The number `n` that is shown as `cell`. It counts as the file has it,
    /// and in full, but as a person reads it: 0.125 as `12.5 %`, and half a
    /// day as `12:00`.
    fn read(cell: &str, n: f64, decimals: Decimals) -> Self {
        let of = |value: f64, unit: &str| Self {
            value,
            unit: unit.to_owned(),
            scale: None,
        };
        let Some((own, _)) = shown(cell, n) else {
            // `$1.5M`, and `-` for nothing.
            let sign = money_in(cell);
            if let (None, Some(share)) = (&sign, share_in(cell, n)) {
                return of(share, "%");
            }
            let scaled = sign
                .as_deref()
                .and_then(|sign| scaled(cell, sign, n, decimals));
            if let (Some((unit, is_all)), Some(sign)) = (scaled, &sign) {
                return match is_all {
                    true => of(n, &unit),
                    false => Self {
                        scale: Some(unit),
                        ..of(n, sign)
                    },
                };
            }
            let is_open = n == 0.0 && sign.is_none();
            return of(
                n,
                sign.as_deref()
                    .unwrap_or(if is_open { OF_OTHERS } else { "" }),
            );
        };
        let is_near = |shown: f64, n: f64| is_rounded(cell, shown, n);
        if is_share(&own.unit) {
            // The sign can be a part of the format, or just stand there.
            let of_hundred = shown(cell, n * 100.0).map_or(own.value, |(shown, _)| shown.value);
            let is_plain = is_near(own.value, n) && !is_near(of_hundred, n * 100.0);
            return of(if is_plain { n } else { n * 100.0 }, "%");
        }
        if own.unit == TIME {
            // Excel has times as parts of a day. But the format `0":00"` shows
            // 8 as `8:00`, and `00":"00` shows 830 as `08:30`.
            let is_day = is_near(own.value, n * 24.0);
            return match n {
                n if !is_day && is_near(own.value, n) => of(n, TIME),
                n if !is_day && n.fract() == 0.0 && own.value != 0.0 => of(n, ""),
                n => of(n * 24.0, TIME),
            };
        }
        let text = plain(cell);
        let is_in_front = text[..number_in(&text)].contains(&own.unit);
        let unit = without_scale(&own.unit, is_in_front);
        let has_scale = unit != own.unit && (!unit.is_empty() || is_scale(&own.unit));
        // `1.500 k€` is 1500 of these, or 1500 €: that is for the sign of the
        // decimals to say.
        // But `1.500 m` for 1500 is a length, and no 1.5 million.
        let is_scaled_by = |by: &f64| {
            let read = number(cell, decimals);
            read.is_some_and(|read| is_near(read.value, n / by))
        };
        let has_scale = has_scale
            && (!is_near(own.value, n) || times_of(&own.unit, &unit).iter().any(is_scaled_by));
        let read = number(cell, decimals).filter(|_| has_scale);
        let value = read.map_or(own.value, |read| read.value);
        if is_near(value, n) {
            return of(n, &own.unit);
        }
        Self {
            value: n,
            scale: (unit != own.unit).then_some(own.unit),
            unit,
        }
    }
}

/// What a `cell` as `$1.5M` shows its number `n` in, `M$`, and whether `n` is
/// 1.5 of these and not 1,500,000.
fn scaled(cell: &str, sign: &str, n: f64, decimals: Decimals) -> Option<(String, bool)> {
    let rest = plain(cell).replacen(sign, "", 1);
    let ways = [decimals, Decimals::Point, Decimals::Comma].into_iter();
    let own = ways.filter_map(|way| number(&rest, way)).next()?;
    if !is_scale(&own.unit) {
        return None;
    }
    let is_sign = !sign.contains(char::is_alphabetic) && own.unit.len() == 1;
    let blank = if is_sign { "" } else { " " };
    let unit = format!("{}{blank}{sign}", own.unit);
    // `EUR 1.500 Mio.` for 1500 can't be 1.5 million.
    let is_in = times_of(&own.unit, "").iter();
    let is_in = is_in
        .into_iter()
        .any(|by| is_rounded(&rest, own.value, n / by));
    let is_shown = || shown(&rest, n).is_some_and(|(own, _)| is_rounded(&rest, own.value, n));
    let is_all = is_rounded(&rest, own.value, n) || (!is_in && is_shown());
    Some((unit, is_all))
}

/// The sign or code of money in `cell`, as `R$` in `R$ 1.5M`.
fn money_in(cell: &str) -> Option<String> {
    let cell = plain(cell);
    let (before, after) = cell.split_at(number_in(&cell));
    let is_between = |c: char| c.is_ascii_digit() || c.is_whitespace() || "()+-,".contains(c);
    let sides = [(before, true), (after, false)].into_iter();
    let mut words = sides.flat_map(|(side, is_in_front)| {
        let words = side.split(is_between);
        words.map(move |word| without_scale(word.trim_start_matches('.'), is_in_front))
    });
    words.find(|word| is_money(word))
}

/// Where the number of `cell` begins, or the `-` for one.
fn number_in(cell: &str) -> usize {
    let first = cell.find(|c: char| c.is_ascii_digit());
    first.or_else(|| cell.rfind('-')).unwrap_or(0)
}

/// The share that `cell` shows for `n` beside other signs, as in `▼ 5.0% YoY`
/// or `▲ %5`.
fn share_in(cell: &str, n: f64) -> Option<f64> {
    let cell = plain(cell);
    let at = cell.find('%')?;
    let is_part = |c: char| c.is_ascii_digit() || " .,'".contains(c);
    let begin = cell[..at].trim_end_matches(is_part).len();
    let end = cell.len() - cell[at + 1..].trim_start_matches(is_part).len();
    let mut parts = [&cell[begin..=at], &cell[at..end]].into_iter();
    parts.find_map(|part| {
        let cell = part.trim();
        // Without a number in it, reading it would come back to here.
        shown(cell, n)?;
        let own = OfSheet::read(cell, n.abs(), Decimals::Point).value;
        let (shown, _) = shown(cell, own)?;
        is_rounded(cell, shown.value, own).then_some(own.copysign(n))
    })
}

/// `unit` without the letters for thousands and more, as `€` for `M€` and `EUR`
/// for `TEUR`. Nothing is left of a unit that isn't money.
fn without_scale(unit: &str, is_in_front: bool) -> String {
    let unit = unit.trim();
    // `k€/t` and `€ / month`, but not `S/` and `B/.`
    let per = unit.rsplit_once('/');
    if let Some((unit, per)) = per.filter(|(_, per)| !matches!(per.trim(), "" | ".")) {
        let own = without_scale(unit, is_in_front);
        let blank = &unit[unit.trim_end().len()..];
        return if own.is_empty() {
            own
        } else {
            format!("{own}{blank}/{per}")
        };
    }
    // `RMB` has no billions in it.
    if is_money(unit) && unit.chars().all(char::is_alphabetic) {
        return unit.to_owned();
    }
    let behind = SCALES.iter().filter_map(|scale| unit.strip_suffix(scale));
    let before = SCALES.iter().filter_map(|scale| {
        let own = unit.strip_prefix(scale)?;
        // `B$ 5` is money of Brunei, and `5 B$` can be billions. `MX$` is
        // no `X$` in millions.
        let is_land = is_in_front && matches!(*scale, "B" | "G" | "T");
        let dollars = own.split_once('$');
        let is_own = dollars.is_none_or(|(land, _)| !is_land && DOLLARS.contains(&land.trim()));
        is_own.then_some(own)
    });
    let parts = behind.chain(before).map(str::trim).chain([unit]);
    let own = parts.into_iter().find(|part| is_money(part));
    own.unwrap_or_default().to_owned()
}

/// What stands before `$` where that has letters for thousands before it.
const DOLLARS: &[&str] = &["", "US", "R", "A", "C", "S", "AU", "CA", "HK", "NT", "NZ"];

fn is_scale(unit: &str) -> bool {
    SCALES.contains(&unit)
}

/// Whether numbers with this unit are thousands or more of something: `K`, `M€`.
pub(super) fn is_scaled(unit: &str) -> bool {
    let own = without_scale(unit, false);
    is_scale(unit) || (!own.is_empty() && own != unit)
}

/// What the letters for thousands and more in `unit` can stand for, which is
/// `own` without them.
fn times_of(unit: &str, own: &str) -> &'static [f64] {
    let letters = unit.trim().strip_suffix(own).unwrap_or(unit);
    let letters = letters.strip_prefix(own).unwrap_or(letters);
    match letters.trim() {
        "Tsd." | "Tsd" | "k" | "K" => &[1e3],
        "Mrd." | "Mrd" | "bn" | "B" | "G" => &[1e9],
        // `TEUR` are thousands, and `M` is a Roman one.
        "T" => &[1e3, 1e12],
        "M" => &[1e6, 1e3],
        _ => &[1e6],
    }
}

/// Letters for thousands, millions and more.
const SCALES: &[&str] = &[
    "Tsd.", "Tsd", "Mio.", "Mio", "Mrd.", "Mrd", "bn", "mn", "mm", "k", "K", "m", "M", "T", "B",
    "G",
];

/// Whether numbers with this unit are parts of a hundred: `%`, or `% YoY`.
pub(super) fn is_share(unit: &str) -> bool {
    unit.starts_with('%')
}

/// The unit of a zero that is shown as `-`, until those of the others are known.
const OF_OTHERS: &str = "-";

/// Whether two of these can't be added, while `kg` beside `m` means that the
/// column has no numbers at all.
pub(super) fn is_amount(unit: &str) -> bool {
    let is_plain = matches!(unit, "" | "%" | TIME | OF_OTHERS);
    // `€`, `M EUR` and `TEUR`
    is_plain || is_money(unit) || !without_scale(unit, false).is_empty()
}

#[cfg(test)]
mod tests {
    use super::super::{Block, Table as Rows};
    use super::*;

    fn table(rows: Vec<Row>) -> Table {
        table_in("a.xlsx", rows)
    }

    fn table_in(path: &str, rows: Vec<Row>) -> Table {
        let blocks = vec![Block {
            place: Some(Place::Sheet("S".into())),
            content: Content::Table(Rows {
                first_column: 2,
                rows,
                tall: Vec::new(),
            }),
        }];
        let document = Document {
            kind: FileKind::Spreadsheet,
            title: None,
            blocks,
            warnings: Vec::new(),
        };
        tables_of(Path::new(path), document, None, &[]).remove(0)
    }

    fn row(number: u32, cells: &[&str], exact: &[(u32, f64)]) -> Row {
        Row {
            number,
            is_apart: false,
            cells: cells.iter().map(|cell| cell.to_string()).collect(),
            exact: exact.to_vec(),
            texts: Vec::new(),
            copies: Vec::new(),
        }
    }

    #[test]
    fn shares_are_parts_of_a_hundred_whatever_stands_with_them() {
        let table = table(vec![
            row(1, &["City", "Growth", "Share", "Worked"], &[]),
            row(
                2,
                &["Kiel", "12.5% YoY", "20.0%", "8:30"],
                &[(1, 0.125), (2, 0.2), (3, 8.5 / 24.0)],
            ),
            row(
                3,
                &["Lund", "7% YoY", "-", "-"],
                &[(1, 0.07), (2, 0.0), (3, 0.0)],
            ),
        ]);
        let units = |column: usize| table.columns[column].units.clone();
        assert_eq!([units(1), units(2), units(3)], [["%"], ["%"], [TIME]]);
        assert_eq!(*table.value(0, 1), Value::Number(12.5, 0));
        assert_eq!(*table.value(1, 2), Value::Number(0.0, 0));
        assert_eq!(*table.value(1, 3), Value::Number(0.0, 0));
    }

    #[test]
    fn a_zero_that_is_shown_as_a_line_has_the_unit_of_the_others() {
        let table = table(vec![
            row(1, &["Item", "Weight", "Sold", "Paid"], &[]),
            row(
                2,
                &["Rope", "5 kg", "1.5 M", "$1.5M"],
                &[(1, 5.0), (2, 1.5e6), (3, 1.5e6)],
            ),
            row(
                3,
                &["Net", "-", "500 k", "$2M"],
                &[(1, 0.0), (2, 5e5), (3, 2e6)],
            ),
            row(4, &["Buoy", "-", "-", "-"], &[(1, 0.0), (2, 0.0), (3, 0.0)]),
        ]);
        let sum = |column: usize| {
            let values = (0..table.len()).map(|at| match table.value(at, column) {
                Value::Number(n, _) => *n,
                other => panic!("{other:?}"),
            });
            let units = table.columns[column].units.join(" ");
            (values.sum::<f64>(), units)
        };
        assert_eq!(sum(1), (5.0, "kg".into()));
        assert_eq!(sum(2), (2e6, "".into()));
        assert_eq!(sum(3), (3.5e6, "$".into()));
    }

    #[test]
    fn a_format_says_what_the_number_of_a_sheet_is() {
        for (cell, n, value, unit) in [
            ("962", 961.56, 961.56, ""),
            ("13%", 0.125, 12.5, "%"),
            ("0%", 0.004, 0.4, "%"),
            ("7%", 0.07, 7.000000000000001, "%"),
            // The sign is only text there.
            ("12.5%", 12.5, 12.5, "%"),
            ("12.5% YoY", 0.125, 12.5, "%"),
            // With other signs around it, which can say that it is less.
            ("▲ 12.5%", 0.125, 12.5, "%"),
            ("▼ 5.0%", -0.05, -5.0, "%"),
            ("▼ -5.0% (YoY)", -0.05, -5.0, "%"),
            ("▲ 12.5%", 12.5, 12.5, "%"),
            // As in Turkey.
            ("%12,5", 0.125, 12.5, "%"),
            ("-%5", -0.05, -5.0, "%"),
            ("▲ %12,5", 0.125, 12.5, "%"),
            ("5 (12.5%)", 5.0, 5.0, ""),
            ("▲ %", 0.5, 0.5, ""),
            ("1.2.3 4.5.6%", 0.5, 0.5, ""),
            ("$5 (12.5%)", 5.0, 5.0, "$"),
            ("8:30", 8.5 / 24.0, 8.5, TIME),
            ("36:00", 1.5, 36.0, TIME),
            // Without the days, but the number has them.
            ("12:00", 1.5, 36.0, TIME),
            ("0:00", 2.0, 48.0, TIME),
            // The formats `0":00"` and `00":"00`.
            ("8:00", 8.0, 8.0, TIME),
            ("08:30", 830.0, 830.0, ""),
            ("5 kg", 5.0, 5.0, "kg"),
            ("€ 20.83", 20.8333, 20.8333, "€"),
            // In thousands and millions.
            ("1.5 M", 1.5e6, 1.5e6, ""),
            ("1.021K", 1021.0, 1021.0, ""),
            ("EUR 1.5M", 1.5e6, 1.5e6, "EUR"),
            ("R$ 1.5M", 1.5e6, 1.5e6, "R$"),
            ("1.5 M€", 1.5e6, 1.5e6, "€"),
            ("12 TEUR", 12_345.0, 12_345.0, "EUR"),
            ("T€ 12", 12_345.0, 12_345.0, "€"),
            ("k$ 12", 12_345.0, 12_345.0, "$"),
            ("US$M 1.5", 1.5e6, 1.5e6, "US$"),
            ("1.5 MUS$", 1.5e6, 1.5e6, "US$"),
            // Letters of a country, and not for billions.
            ("B$ 1.5M", 1.5e6, 1.5e6, "B$"),
            ("B$ 1.5", 1.5e6, 1.5e6, "B$"),
            ("1.5 B$", 1.5e9, 1.5e9, "$"),
            ("MX$ 1.5M", 1.5e6, 1.5e6, "MX$"),
            ("1.5 MX$", 1.5e6, 1.5e6, "MX$"),
            ("TW$ 1,200.00", 1200.0, 1200.0, "TW$"),
            ("RMB 1.5", 1.5e6, 1.5e6, "RMB"),
            ("MX$ -", 0.0, 0.0, "MX$"),
            ("- M€", 0.0, 0.0, "€"),
            ("R$ -", 0.0, 0.0, "R$"),
            ("-", 0.0, 0.0, OF_OTHERS),
            ("1.2E+03", 1234.0, 1234.0, ""),
        ] {
            let own = OfSheet::read(cell, n, Decimals::Point);
            assert_eq!((own.value, &own.unit[..]), (value, unit), "{cell}");
        }
        // One sign is for decimals, and the other between thousands.
        for (cell, n, point, comma) in [
            ("1.500 k€", 1500.0, "€", "k€"),
            ("1,500 k€", 1500.0, "k€", "€"),
            ("T€ 1.500", 1500.0, "€", "T€"),
            ("1.500 TEUR", 1500.0, "EUR", "TEUR"),
            ("1.500 Tsd.", 1500.0, "", "Tsd."),
            ("1,500 k€/t", 1500.0, "k€/t", "€/t"),
            ("900 k€", 900.0, "k€", "k€"),
            ("900 k€", 900_400.0, "€", "€"),
            ("1.500 kg", 1500.0, "kg", "kg"),
        ] {
            for (decimals, unit) in [(Decimals::Point, point), (Decimals::Comma, comma)] {
                let own = OfSheet::read(cell, n, decimals);
                assert_eq!(
                    (own.value, &own.unit[..]),
                    (n, unit),
                    "{cell}: {decimals:?}"
                );
            }
        }
        // Where a sheet has millions as they are shown, `1.5` is no 1.5 dollars.
        for (cell, n, unit) in [
            ("$1.5M", 1.5, "M$"),
            ("EUR 1.5M", 1.5, "M EUR"),
            ("1.5 Mio. €", 1.5, "Mio. €"),
            ("1.5 Mio. €", 1.5e6, "€"),
            ("€1,5M", 1.5, "M€"),
            ("EUR 1,5M", 1.5e6, "EUR"),
            ("($150k)", -150.0, "k$"),
            ("($150k)", -150_000.0, "$"),
            ("120K", 120.0, "K"),
            ("120K", 120_000.0, ""),
            ("S/ 1.5M", 1.5e6, "S/"),
            ("S/. 1.5M", 1.5, "M S/."),
            ("B/. 1.5", 1.5e6, "B/."),
            ("€ 1.5 / month", 1.5, "€/ month"),
            ("50 € / month", 50.0, "€ / month"),
            ("1.5 k€ / month", 1500.0, "€ / month"),
        ] {
            let own = OfSheet::read(cell, n, Decimals::Point);
            assert_eq!((own.value, &own.unit[..]), (n, unit), "{cell}");
        }
        // A zero in millions is known by the others.
        let table = table(vec![
            row(1, &["City", "Sold"], &[]),
            row(2, &["Kiel", "2.5M"], &[(1, 2.5e6)]),
            row(3, &["Lund", "0.0M"], &[(1, 0.0)]),
            row(4, &["Nice", "0.0M"], &[(1, 0.0)]),
        ]);
        assert_eq!(table.columns[1].units, [""]);
        assert_eq!(*table.value(1, 1), Value::Number(0.0, 0));
        let units = |cells: [(&str, f64); 3]| {
            let rows = (2..).zip(cells);
            let rows = rows.map(|(at, (cell, n))| row(at, &["Kiel", cell], &[(1, n)]));
            let names = row(1, &["City", "Sold"], &[]);
            let table = self::table([names].into_iter().chain(rows).collect());
            table.columns[1].units.clone()
        };
        let paid = units([("$2.5M", 2.5e6), ("$0.0M", 0.0), ("$500", 500.0)]);
        assert_eq!(paid, ["$"]);
        // There, all are millions. And one alone isn't added to the others.
        assert_eq!(
            units([("$2.5M", 2.5), ("$0.0M", 0.0), ("$1.0M", 1.0)]),
            ["M$"]
        );
        let mixed = units([("$2.5M", 2.5e6), ("$1.5M", 1.5), ("$1.0M", 1e6)]);
        assert_eq!(mixed, ["$", "M$"]);
        // A share tells how the others are written as well.
        let table = self::table(vec![
            row(1, &["City", "Sold", "Growth"], &[]),
            row(
                2,
                &["Kiel", "1.500 k€", "1.200 %"],
                &[(1, 1500.0), (2, 12.0)],
            ),
            row(
                3,
                &["Lund", "1.700 k€", "1.300 %"],
                &[(1, 1700.0), (2, 13.0)],
            ),
        ]);
        assert_eq!(table.columns[1].units, ["k€"]);
    }

    #[test]
    fn a_total_leaves_nothing_behind() {
        let table = table(vec![
            row(1, &["Day", "Worked", "Paid"], &[]),
            row(2, &["Mon", "7:30", "$10"], &[(1, 7.5 / 24.0), (2, 10.0)]),
            row(3, &["Tue", "8:15", "20"], &[(1, 8.25 / 24.0)]),
            row(4, &["Total", "15.75", "USD 30"], &[(1, 15.75)]),
        ]);
        assert_eq!(table.len(), 2);
        assert_eq!(table.columns[1].units, [TIME]);
        assert_eq!(table.columns[2].units, ["$", ""]);
        assert_eq!(table.columns[2].notes, [""; 0]);
    }

    #[test]
    fn rounding_is_known_by_the_decimals_of_the_number_itself() {
        for (cell, n, right) in [
            ("20.83 Fr.", 20.83, Some(0.006)),
            ("S/.21", 21.0, None),
            ("Rs.21", 21.0, None),
            ("Rs.21.5", 21.5, Some(0.06)),
            (".21", 0.21, Some(0.006)),
            ("1.234,5 €", 1234.5, Some(0.06)),
            ("1.2E+03", 1234.0, Some(60.0)),
            ("2.50E-03", 0.0025, Some(0.000_006)),
            ("1e+05", 100_000.0, None),
            ("7:31", 7.5, Some(0.01)),
        ] {
            let own = rounded(cell, n);
            let far = own.zip(right).map_or(0.0, |(a, b)| (a - b).abs());
            assert!(
                own.is_some() == right.is_some() && far < 1e-9,
                "{cell}: {own:?}"
            );
        }
    }

    #[test]
    fn a_number_shown_in_thousands_is_the_whole_one() {
        let table = table(vec![
            row(1, &["City", "Visits"], &[]),
            row(2, &["Kiel", "950"], &[]),
            row(3, &["Lund", "1.021K"], &[(1, 1021.0)]),
            row(4, &["Nice", "2.25M"], &[(1, 2_250_400.0)]),
            row(5, &["Bari", "(30,2)"], &[]),
        ]);
        let numbers = [950.0, 1021.0, 2_250_400.0, -30.2];
        for (at, n) in numbers.into_iter().enumerate() {
            assert_eq!(*table.value(at, 1), Value::Number(n, 0));
        }
        // The last one is a text, which a sum in the sheet leaves out.
        let note = "Visits: row 5 counted, though text in the sheet, as (30,2)";
        assert_eq!(table.columns[1].notes, [note]);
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
    fn a_length_is_no_number_in_millions() {
        // As a sheet from Germany shows 1500, 2200 and 800.
        let own = |at: u32, cell: &str, n: f64| row(at, &["Tunnel", cell], &[(1, n)]);
        for unit in ["m", "mm"] {
            let table = table(vec![
                row(1, &["Part", "Length"], &[]),
                own(2, &format!("1.500 {unit}"), 1500.0),
                own(3, &format!("2.200 {unit}"), 2200.0),
                own(4, &format!("800 {unit}"), 800.0),
            ]);
            let numbers = (0..3).map(|at| match table.value(at, 1) {
                Value::Number(n, unit) => (*n, &table.columns[1].units[*unit][..]),
                other => panic!("{other:?}"),
            });
            let numbers: Vec<(f64, &str)> = numbers.collect();
            assert_eq!(numbers, [(1500.0, unit), (2200.0, unit), (800.0, unit)]);
        }
    }

    #[test]
    fn an_amount_keeps_its_millions() {
        // 1500 and 2300, as sheets of several countries show them.
        for (path, first, second, unit, is_told) in [
            (
                "a.ods",
                "EUR 1.500 Mio.",
                "EUR 2.300 Mio.",
                "Mio. EUR",
                false,
            ),
            ("a.ods", "1.500 TEUR", "2.300 TEUR", "EUR", true),
            ("a.ods", "1.500 M€", "2.300 M€", "€", true),
            ("a.ods", "1.500 kg", "2.300 kg", "kg", false),
            ("a.xlsx", "1,500 k€", "2,300 k€", "k€", false),
        ] {
            let own = |at: u32, cell: &str, n: f64| row(at, &["Kiel", "45", cell], &[(2, n)]);
            let table = table_in(
                path,
                vec![
                    row(1, &["City", "Orders", "Revenue"], &[]),
                    own(2, first, 1500.0),
                    own(3, second, 2300.0),
                ],
            );
            let column = &table.columns[2];
            for (at, right) in [1500.0, 2300.0].into_iter().enumerate() {
                match table.value(at, 2) {
                    Value::Number(n, own) => {
                        assert_eq!((*n, &column.units[*own][..]), (right, unit), "{first}");
                    }
                    other => panic!("{other:?}"),
                }
            }
            let has_note = column
                .notes
                .iter()
                .any(|note| note.contains("has decimals"));
            assert_eq!(has_note, is_told, "{first}: {:?}", column.notes);
        }
    }

    #[test]
    fn copies_have_an_end() {
        // A cell far to the right, or a long text, for 200,000 rows.
        let long = "x".repeat(10 << 20);
        for (first, at) in [("Far", 16_383), (&long[..], 0)] {
            let mut cells = vec![String::new(); at + 1];
            cells[at] = first.to_owned();
            let own = |number, cells| Row {
                cells,
                ..row(number, &[], &[])
            };
            let mut rows = vec![own(1, cells)];
            rows.extend((2..200_000).map(|number| own(number, vec![String::new(), "7".into()])));
            let all = rows.len();
            let (mut left, others) = (COPIED, HashSet::new());
            let is_done = fill_down(&mut rows, 0..all, &[at], &others, &mut left);
            let last = rows.len() as u32;
            let tall = Tall {
                column: at as u32 + 1,
                first: 1,
                last,
            };
            rows.iter_mut().skip(1).for_each(|row| {
                row.cells.truncate(1);
                row.copies.clear();
            });
            rows.iter_mut().skip(1).for_each(|row| row.cells[0].clear());
            let mut left = COPIED;
            assert!(
                !is_done && !cover(&mut rows, vec![tall], 1, &mut left),
                "{at}"
            );
        }
        // It is one end for all tables of a file.
        let of = |left: &mut usize| {
            let mut rows = vec![row(1, &[&long[..100]], &[]), row(2, &["", "7"], &[])];
            let (column, first, last) = (1, 1, 2);
            let tall = Tall {
                column,
                first,
                last,
            };
            cover(&mut rows, vec![tall], 1, left)
        };
        let mut left = 200;
        assert!(of(&mut left) && !of(&mut left));
    }

    #[test]
    fn letters_go_on_after_z() {
        let named = [1, 26, 27, 52, 703, 16384].map(letter);
        assert_eq!(named, ["A", "Z", "AA", "AZ", "AAA", "XFD"]);
    }
}
