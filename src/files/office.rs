//! Word, Excel and PowerPoint, the formats of today and those of before 2007.

use std::collections::HashMap;
use std::path::Path;

use office_oxide::ir::{DocumentIR, Element, HeaderFooter, InlineContent, List};
use office_oxide::xls::{CellValue as OldValue, XlsDocument};
use office_oxide::xlsx::cell::{CellRef, CellValue};
use office_oxide::xlsx::XlsxDocument;
use office_oxide::Document as Office;

use super::values::{date, time, Order};
use super::{Cell, Collector, Grid, Place, ReadError, Rows, Tall};

pub(super) fn read(path: &Path, out: &mut Collector) -> Result<Option<String>, ReadError> {
    let doc = Office::open(path).map_err(|e| {
        let why = e.to_string();
        match why.contains("password") || why.contains("encrypt") {
            true => ReadError::Password,
            false => ReadError::Damaged(why),
        }
    })?;
    // Workbooks are read cell by cell: only so is a row's number the one the
    // sheet shows.
    if let Some(book) = doc.as_xlsx() {
        workbook(book, out);
        return Ok(book.core_properties.as_ref().and_then(|p| p.title.clone()));
    }
    if let Some(book) = doc.as_xls() {
        old_workbook(book, out);
        let losses = doc.damage().into_iter().filter(|d| d.is_loss());
        out.warnings.extend(losses.map(|d| d.to_string()));
        return Ok(book.summary_properties().and_then(|p| p.title.clone()));
    }
    let ir = doc.to_ir();
    let slides = match (doc.as_pptx(), doc.as_ppt()) {
        (Some(show), _) => show.slides.len(),
        (_, Some(show)) => show.slides.len(),
        _ => 0,
    };
    sections(&ir, slides, out);
    if ir.metadata.text_truncated {
        out.warnings.extend(ir.metadata.warnings.iter().cloned());
    }
    Ok(ir.metadata.title)
}

/// Days from which on a time is taken for one with a date that isn't shown.
/// Excel has times as parts of a day, and counts days from 1900 on.
const LONGEST_TIME: f64 = 367.0;

/// The same for a format that counts hours on after a day, as `[h]:mm` does: a
/// million of them is no date. It is the longest that Excel shows.
const LONGEST_COUNT: f64 = 2_958_466.0;

/// The number of days `n` as `8:30` or `26:00`, unless it is `longest` or more
/// and has to be a date.
fn time_of(n: f64, longest: f64) -> Option<String> {
    (n.abs() < longest).then(|| time(n * 24.0))
}

/// The days from which on something else has to be meant, if a number format
/// shows times without a date: that of `id`, if the file has no `code` for it.
fn longest_of(id: u32, code: Option<&str>) -> Option<f64> {
    let Some(code) = code else {
        return match id {
            18..=21 | 32 | 33 | 45 | 47 => Some(LONGEST_TIME),
            46 => Some(LONGEST_COUNT),
            _ => None,
        };
    };
    let (mut has_time, mut has_date, mut is_count) = (false, false, false);
    let mut chars = code.chars();
    while let Some(c) = chars.next() {
        match c.to_ascii_lowercase() {
            // What follows is shown as it is, or is as wide as the blank.
            '\\' | '_' | '*' => drop(chars.next()),
            '"' => drop(chars.by_ref().find(|c| *c == '"')),
            // `[h]` counts on after a day; `[Red]` and `[$-409]` are no times.
            '[' => {
                let inner: String = chars.by_ref().take_while(|c| *c != ']').collect();
                let inner = inner.to_ascii_lowercase();
                is_count |= matches!(inner.trim_matches(['h', 'm', 's']), "") && !inner.is_empty();
            }
            // Another format, for numbers below zero.
            ';' => break,
            'h' | 's' => has_time = true,
            'y' | 'd' => has_date = true,
            _ => {}
        }
    }
    match (has_date, is_count, has_time) {
        (false, true, _) => Some(LONGEST_COUNT),
        (false, false, true) => Some(LONGEST_TIME),
        _ => None,
    }
}

/// What a cell shows, but the number `n` itself for a fraction: `3/4` could be a
/// day, and -1.05 is shown as `-1 /4`.
fn whole(shown: String, n: Option<f64>) -> String {
    let is_fraction = |n: f64| {
        let (above, below) = shown.rsplit_once('/')?;
        let fits = |c: char| c.is_ascii_digit() || matches!(c, ' ' | '-');
        // `S/ 500` and `12.50 €/100` are prices.
        if !above.chars().all(fits) || !below.trim().chars().all(|c| c.is_ascii_digit()) {
            return None;
        }
        let (whole, above) = above.rsplit_once([' ', '-']).unwrap_or(("", above));
        let whole = whole.trim_matches([' ', '-']);
        let (Ok(above), Ok(below)) = (above.parse::<f64>(), below.trim().parse::<f64>()) else {
            return Some(true);
        };
        let own = whole.parse().unwrap_or(0.0) + above / below;
        // `10/2025` for 102025 is the name of something.
        Some((own - n.abs()).abs() <= 1.0 / below)
    };
    match n {
        // With the 15 digits that are sure: 0.7, and not 0.7000000000000001.
        Some(n) if is_fraction(n) == Some(true) => {
            let sure = format!("{n:.14e}").parse().unwrap_or(n);
            sure.to_string()
        }
        _ => shown,
    }
}

/// The whole number `n` in a format that has a place for each digit, with the
/// zeros in front: `01067` for `00000`, `A-0007` for `"A-"0000` and `078-05-1120`
/// for `000-00-0000`. `None` for any other format.
fn in_places(code: &str, n: f64) -> Option<String> {
    let has_choice = code.contains(';');
    if n.fract() != 0.0 || !(0.0..1e15).contains(&n) || (n == 0.0 && has_choice) {
        return None;
    }
    // A place that is always there, one that can stay empty, or a letter.
    let (mut places, mut is_meant) = (Vec::new(), true);
    let mut chars = code.chars();
    while let Some(c) = chars.next() {
        match c {
            '0' => places.push(Ok(true)),
            '#' => places.push(Ok(false)),
            '\\' => places.extend(chars.next().map(Err)),
            '"' => places.extend(chars.by_ref().take_while(|c| *c != '"').map(Err)),
            // As wide as the letter that follows, or filled with it.
            '_' | '*' => drop(chars.next()),
            '-' | ' ' | '(' | ')' | '+' => places.push(Err(c)),
            '[' => {
                let inner: String = chars.by_ref().take_while(|c| *c != ']').collect();
                let least = inner.trim_start_matches(['<', '>', '=']);
                match &inner[..inner.len() - least.len()] {
                    // `[Red]` and `[$-407]`
                    "" if inner.starts_with("$-") => {}
                    "" if matches!(
                        inner.to_ascii_lowercase().as_str(),
                        "red" | "blue" | "black"
                    ) => {}
                    sign => {
                        let least: f64 = least.trim().parse().ok()?;
                        is_meant = match sign {
                            "<" => n < least,
                            "<=" => n <= least,
                            ">" => n > least,
                            ">=" => n >= least,
                            "=" => n == least,
                            _ => return None,
                        };
                    }
                }
            }
            ';' if is_meant => break,
            // For the numbers that the one before isn't for.
            ';' => (places, is_meant) = (Vec::new(), true),
            _ if is_meant => return None,
            _ => {}
        }
    }
    let count = places.iter().filter(|place| place.is_ok()).count();
    // After a `0`, a `#` is one as well.
    let mut has_zero = false;
    for place in places.iter_mut().flatten() {
        has_zero |= *place;
        *place = has_zero;
    }
    let zeros = places.iter().filter(|place| **place == Ok(true)).count();
    let begin = places.iter().position(Result::is_ok)?;
    let end = places.iter().rposition(Result::is_ok)?;
    // `0` and `#` alone say nothing about zeros. In `# ##0`, `#'##0` and `0.00`
    // the sign is one of a number, and in `###-####` it is none.
    let has = |signs: &[char]| {
        let mut own = places[begin..=end].iter();
        own.any(|place| place.is_err_and(|c| signs.contains(&c)))
    };
    let is_name = zeros > 1 || has(&['-', ')']);
    if !is_meant || !is_name || has(&['.', ',', '\'', '\u{2019}']) {
        return None;
    }
    let digits = if n == 0.0 {
        String::new()
    } else {
        n.to_string()
    };
    let more = digits.len().saturating_sub(count);
    let (first, mut digits) = (&digits[..more], digits[more..].chars());
    let mut free = count - digits.as_str().len();
    let mut text = String::new();
    for (at, place) in places.into_iter().enumerate() {
        if at == begin {
            text.push_str(first);
        }
        match place {
            Err(c) => text.push(c),
            Ok(is_always) if free > 0 => {
                free -= 1;
                text.extend(is_always.then_some('0'));
            }
            Ok(_) => text.extend(digits.next()),
        }
    }
    // `12-03-56` is the number of a bank, and would be read as a day.
    let is_day = |order| date(&text, order).is_some();
    let text = text.trim();
    (!is_day(Order::Day) && !is_day(Order::Month)).then(|| text.to_owned())
}

/// What to say if a program wrote the formulas of `book` and left it to Excel
/// to calculate them. Some write 0 for each result, and some nothing.
fn note_formulas(book: &XlsxDocument, out: &mut Collector) {
    let rows = book.worksheets.iter().flat_map(|sheet| &sheet.rows);
    let cells = rows.flat_map(|row| &row.cells);
    let mut formulas = 0;
    for cell in cells.filter(|cell| cell.formula().is_some()) {
        match &cell.value {
            CellValue::Empty | CellValue::Number(0.0) => formulas += 1,
            CellValue::String(text) if text.is_empty() => formulas += 1,
            _ => return,
        }
    }
    if formulas > 0 {
        out.warnings.push(format!(
            "every formula in it ({formulas}) has the result 0 or none: if that can't be, open \
             the file in Excel or LibreOffice and save it there"
        ));
    }
}

fn workbook(book: &XlsxDocument, out: &mut Collector) {
    note_formulas(book, out);
    let mut times: HashMap<u32, Option<f64>> = HashMap::new();
    let styles = book.styles.as_ref();
    let code_of = |style| styles.and_then(|styles| styles.number_format_override_for(style));
    let mut longest_time = |style: u32| {
        *times.entry(style).or_insert_with(|| {
            let id = styles.and_then(|styles| styles.number_format_id_for(style));
            id.and_then(|id| longest_of(id, code_of(style)))
        })
    };
    for sheet in &book.worksheets {
        if out.full() {
            break;
        }
        let place = Some(Place::Sheet(sheet.name.clone()));
        let mut rows = Rows::new();
        for row in &sheet.rows {
            let cells = row.cells.iter().map(|cell| {
                let number = match cell.value {
                    CellValue::Number(n) => Some(n),
                    _ => None,
                };
                let longest = number.and(cell.style_index).and_then(&mut longest_time);
                let time = number.zip(longest).and_then(|(n, own)| time_of(n, own));
                let text = time.or_else(|| in_places(cell.style_index.and_then(code_of)?, number?));
                let text = text.unwrap_or_else(|| whole(book.format_cell_value(cell), number));
                (cell.reference.col + 1, Cell { text, number })
            });
            if !out.row(&mut rows, row.index, cells) {
                break;
            }
        }
        let merged = sheet.merged_cells.iter();
        let tall = merged.filter_map(|range| tall_of(range)).collect();
        out.table(place.clone(), rows, tall);
        for comment in sheet.comments.iter() {
            out.text(
                place.clone(),
                &format!("{}: {}", comment.cell_ref, comment.text),
            );
        }
        for shape in sheet.text_shapes.iter() {
            out.text(place.clone(), &shape.text);
        }
        for chart in &sheet.chart_text {
            out.text(place.clone(), chart);
        }
        if let Some(damage) = &sheet.damage {
            out.warnings.push(format!("sheet {}: {damage}", sheet.name));
        }
        if sheet.comments_truncated {
            out.warnings
                .push(format!("sheet {}: not all comments were read", sheet.name));
        }
    }
    for chart in &book.chart_text {
        out.text(None, chart);
    }
    let unread = book
        .unreadable_sheets
        .iter()
        .map(|(name, why)| format!("sheet {name}: {why}"));
    let parts = book
        .unreadable_parts
        .iter()
        .map(|(name, why)| format!("{name}: {why}"));
    let unread: Vec<String> = unread.chain(parts).collect();
    out.warnings
        .extend(unread.into_iter().map(|part| format!("not read: {part}")));
    let more = book.unreadable_sheets_omitted + book.unreadable_parts_omitted;
    if more > 0 {
        out.warnings
            .push(format!("not read: {more} more sheets or parts"));
    }
}

/// The cells of a range as `A2:A4`, if it has several rows.
fn tall_of(range: &str) -> Option<Tall> {
    let (first, last) = range.split_once(':')?;
    let (first, last) = (CellRef::parse(first)?, CellRef::parse(last)?);
    (first.row < last.row).then_some(Tall {
        column: first.col + 1,
        first: first.row + 1,
        last: last.row + 1,
    })
}

fn old_workbook(book: &XlsDocument, out: &mut Collector) {
    for sheet in &book.sheets {
        if out.full() {
            return;
        }
        let place = Some(Place::Sheet(sheet.name.clone()));
        // The formats themselves are not to be had, but what they make of a
        // day in 2023 is. Of the year 1900 there are times, and no dates.
        let mut times: HashMap<u16, bool> = HashMap::new();
        let mut is_time = |format: u16| {
            *times.entry(format).or_insert_with(|| {
                let shown = sheet.formats.display(&OldValue::Number(45_000.0), format);
                date(&shown, Order::Day).is_some()
            })
        };
        let mut rows = Rows::new();
        for row in 0..sheet.rows.len() {
            let cells = (0..sheet.rows[row].len()).filter_map(|column| {
                let number = match sheet.rows[row][column] {
                    OldValue::Number(n) => Some(n),
                    _ => None,
                };
                let format = sheet.xf.get(row).and_then(|formats| formats.get(column));
                let time = number.filter(|n| n.abs() < LONGEST_TIME);
                let time = time.filter(|_| format.is_some_and(|format| is_time(*format)));
                let text = match time.and_then(|n| time_of(n, LONGEST_TIME)) {
                    Some(time) => time,
                    None => whole(sheet.display_text(row, column)?.into_owned(), number),
                };
                Some((column as u32 + 1, Cell { text, number }))
            });
            if !out.row(&mut rows, row as u32 + 1, cells) {
                break;
            }
        }
        let merged = sheet.merged_cells.iter();
        let tall = merged.map(|(first, last, column, _)| Tall {
            column: u32::from(*column) + 1,
            first: u32::from(*first) + 1,
            last: u32::from(*last) + 1,
        });
        let tall = tall.filter(|own| own.first < own.last).collect();
        out.table(place.clone(), rows, tall);
        for comment in &sheet.comments {
            let column = office_oxide::xlsx::cell::CellRef::col_name(comment.col.into());
            let row = u32::from(comment.row) + 1;
            out.text(place.clone(), &format!("{column}{row}: {}", comment.text));
        }
        for chart in &sheet.chart_text {
            out.text(place.clone(), chart);
        }
    }
    for chart in book.chart_text() {
        out.text(None, chart);
    }
}

/// Everything of a document, or of a show with `slides` slides.
fn sections(ir: &DocumentIR, slides: usize, out: &mut Collector) {
    let mut heads: Vec<String> = Vec::new();
    for (at, section) in ir.sections.iter().enumerate() {
        if out.full() {
            return;
        }
        let place = (at < slides).then_some(Place::Slide(at as u32 + 1));
        let around: [&Option<HeaderFooter>; 6] = [
            &section.first_page_header,
            &section.header,
            &section.even_page_header,
            &section.first_page_footer,
            &section.footer,
            &section.even_page_footer,
        ];
        // Said once, however many sections repeat them. One without a letter
        // is a page number.
        for part in around.into_iter().flatten() {
            let text = lines(&part.content);
            if text.chars().any(char::is_alphabetic) && !heads.contains(&text) {
                out.text(place.clone(), &text);
                heads.push(text);
            }
        }
        for element in &section.elements {
            put(element, &place, out);
        }
        if let Some(notes) = &section.speaker_notes {
            let text = lines(notes);
            if !text.trim().is_empty() {
                out.text(place, &format!("Speaker notes: {text}"));
            }
        }
    }
}

fn put(element: &Element, place: &Option<Place>, out: &mut Collector) {
    match element {
        Element::Heading(h) => out.heading(place.clone(), h.level, &inline(&h.content)),
        Element::Table(t) => {
            // The library takes the caption out of the text around the table.
            out.text(place.clone(), t.caption.as_deref().unwrap_or_default());
            let cells = || t.rows.iter().flat_map(|r| &r.cells);
            let content = || cells().flat_map(|c| &c.content);
            // A table with a table in a cell is there for the layout.
            if content().any(|e| matches!(e, Element::Table(_))) {
                return content().for_each(|e| put(e, place, out));
            }
            let mut kept = Rows::new();
            let mut tall = Vec::new();
            let mut grid = Grid::default();
            for (number, row) in (1u32..).zip(&t.rows) {
                grid.next_row();
                let cells = row.cells.iter().map(|cell| {
                    let column = grid.place(cell.col_span, cell.row_span);
                    if cell.row_span > 1 {
                        let last = number.saturating_add(cell.row_span - 1);
                        tall.push(Tall {
                            column,
                            first: number,
                            last,
                        });
                    }
                    (column, lines(&cell.content))
                });
                if !out.row(&mut kept, number, cells) {
                    break;
                }
            }
            out.table(place.clone(), kept, tall);
        }
        Element::TextBox(b) => b.content.iter().for_each(|e| put(e, place, out)),
        other => {
            let mut text = String::new();
            write(other, 0, &mut text);
            out.text(place.clone(), &text);
        }
    }
}

/// The text of `elements`, one line for each paragraph.
fn lines(elements: &[Element]) -> String {
    let mut text = String::new();
    for element in elements {
        write(element, 0, &mut text);
    }
    text.truncate(text.trim_end().len());
    text
}

/// Append the text of `element` and a line end, if it has any.
fn write(element: &Element, depth: usize, to: &mut String) {
    let line = match element {
        Element::Heading(h) => inline(&h.content),
        Element::Paragraph(p) => inline(&p.content),
        Element::CodeBlock(c) => c.content.clone(),
        Element::Image(i) => i.alt_text.clone().unwrap_or_default(),
        Element::List(l) => return list(l, depth, to),
        Element::TextBox(b) => return b.content.iter().for_each(|e| write(e, depth, to)),
        Element::Footnote(n) | Element::Endnote(n) => {
            return n.content.iter().for_each(|e| write(e, depth, to))
        }
        Element::Table(t) => {
            for line in t.caption.iter().filter(|c| !c.trim().is_empty()) {
                to.push_str(line.trim());
                to.push('\n');
            }
            for row in &t.rows {
                let cells: Vec<String> = row.cells.iter().map(|c| lines(&c.content)).collect();
                to.push_str(&cells.join(" | "));
                to.push('\n');
            }
            return;
        }
        // Breaks and lines.
        _ => return,
    };
    if !line.trim().is_empty() {
        to.push_str(line.trim_end());
        to.push('\n');
    }
}

fn list(list: &List, depth: usize, to: &mut String) {
    let first = list.start_number.unwrap_or(1);
    for (at, item) in list.items.iter().enumerate() {
        let text = lines(&item.content);
        if !text.trim().is_empty() {
            to.push_str(&"  ".repeat(depth));
            match list.ordered {
                true => to.push_str(&format!("{}. ", u64::from(first) + at as u64)),
                false => to.push_str("- "),
            }
            to.push_str(text.trim());
            to.push('\n');
        }
        if let Some(inner) = &item.nested {
            self::list(inner, depth + 1, to);
        }
    }
}

fn inline(content: &[InlineContent]) -> String {
    let mut text = String::new();
    for part in content {
        match part {
            InlineContent::Text(span) => text.push_str(&span.text),
            InlineContent::LineBreak => text.push('\n'),
            // Marks that point at a note or a comment, which come later.
            _ => {}
        }
    }
    text
}

#[cfg(test)]
mod tests {
    use super::super::values::{number, Decimals};
    use super::*;

    #[test]
    fn hours_that_are_counted_go_on_after_a_year() {
        let of = |code: &str| longest_of(164, Some(code));
        for code in [
            "[h]:mm",
            "[hh]:mm:ss",
            "[Blue][h]:mm;[Red]-[h]:mm",
            "[m]:ss",
        ] {
            assert_eq!(of(code), Some(LONGEST_COUNT), "{code}");
        }
        assert_eq!(longest_of(46, None), Some(LONGEST_COUNT));
        assert_eq!(of("h:mm"), Some(LONGEST_TIME));
        assert_eq!(longest_of(20, None), Some(LONGEST_TIME));
        for code in ["d.m.yyyy h:mm", "[Red]0.00", "0\":00\"", "General"] {
            assert_eq!(of(code), None, "{code}");
        }
        for (days, text) in [(500.0, "12000:00"), (2_000_000.5, "48000012:00")] {
            assert_eq!(time_of(days, LONGEST_TIME), None);
            assert_eq!(time_of(days, LONGEST_COUNT).as_deref(), Some(text));
            let own = number(text, Decimals::Point);
            assert_eq!(own.map(|own| own.value), Some(days * 24.0));
        }
    }

    #[test]
    fn a_format_with_places_for_digits_keeps_the_zeros() {
        for (code, n, right) in [
            ("00000", 1067.0, "01067"),
            ("00000", 123_456.0, "123456"),
            ("00000", 0.0, "00000"),
            ("[$-407]00000", 1067.0, "01067"),
            ("00000_);[Red](00000)", 7.0, "00007"),
            ("\"A-\"0000", 7.0, "A-0007"),
            ("\\N\\r000", 12.0, "Nr012"),
            ("000-00-0000", 78_051_120.0, "078-05-1120"),
            ("[<=99999]00000;00000-0000", 1067.0, "01067"),
            ("[<=99999]00000;00000-0000", 10_670_012.0, "01067-0012"),
            (
                "[<=9999999]###-####;(###) ###-####",
                5_550_134.0,
                "555-0134",
            ),
            (
                "[<=9999999]###-####;(###) ###-####",
                2_125_550_134.0,
                "(212) 555-0134",
            ),
            ("#0000", 7.0, "0007"),
            ("0# ## ## ## ##", 123_456_789.0, "01 23 45 67 89"),
            ("0# ## ## ## ##", 12_345_678.0, "00 12 34 56 78"),
            ("0####", 7.0, "00007"),
            ("0#", 7.0, "07"),
            ("0000 000", 1067.0, "0001 067"),
        ] {
            assert_eq!(in_places(code, n).as_deref(), Some(right), "{code}");
        }
        for (code, n) in [
            ("0", 7.0),
            ("#", 7.0),
            ("General", 7.0),
            ("00.0", 7.0),
            ("#,##0", 1067.0),
            ("#\\ ##0\\ \"kr\"", 1_234_567.0),
            ("#\\'##0", 1067.0),
            ("0\\.00", 1067.0),
            ("00%", 0.07),
            ("00000", 12.5),
            ("00000", -7.0),
            ("0000;;", 0.0),
            ("[<=99999]00000;General", 123_456.0),
            ("00\" kg\";0", f64::NAN),
            // A day, if it had one.
            ("00-00-00", 120_356.0),
            ("[h]000", 7.0),
            ("[DBNum1]000", 7.0),
            ("dd000", 7.0),
        ] {
            assert_eq!(in_places(code, n), None, "{code}");
        }
    }

    #[test]
    fn a_fraction_is_its_number_and_a_price_is_none() {
        for (shown, n, right) in [
            ("3/4", 0.75, "0.75"),
            ("7/10", 0.7000000000000001, "0.7"),
            ("1 1/3", 1.33, "1.33"),
            ("-1 1/3", -1.33, "-1.33"),
            // As the library shows some.
            ("-1 /4", -1.05, "-1.05"),
            ("/", 0.25, "0.25"),
            ("S/ 500", 500.0, "S/ 500"),
            ("500.50 S/", 500.5, "500.50 S/"),
            ("12.50 €/100", 12.5, "12.50 €/100"),
            ("10/2025", 102_025.0, "10/2025"),
            ("5 km/h", 5.0, "5 km/h"),
        ] {
            assert_eq!(whole(shown.into(), Some(n)), right, "{shown}");
        }
        assert_eq!(whole("3/4".into(), None), "3/4");
    }
}
