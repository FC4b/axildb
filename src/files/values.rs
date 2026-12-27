//! Numbers and dates as people write them in tables.
//!
//! `1.234` is a thousand and more in one country and little more than one in
//! the next, and `03/04/2025` is in April or in March. One cell can't say
//! which; the others of its column mostly can. So each is read in a given way,
//! and [`decimals_of`] and [`order_of`] say what a cell allows.

/// The sign before the decimals. The other one can part thousands.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Decimals {
    Point,
    Comma,
}

/// Which comes first in `03/04/2025`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Order {
    Day,
    Month,
}

/// A number, with what stands around it.
#[derive(Debug, Clone, PartialEq)]
pub(super) struct Number {
    pub(super) value: f64,
    /// `€`, `USD`, `%` or `kg`; often nothing.
    pub(super) unit: String,
}

/// What is written before an amount of money, beside the signs for it and the
/// codes of three letters.
const MONEY: &[&str] = &[
    "fr", "fr.", "kr", "kr.", "rs", "rs.", "rp", "rp.", "rm", "zł", "kč", "ft", "лв", "руб",
    "руб.", "s/", "s/.", "tk", "sfr", "sfr.",
];

/// Where the digits of other scripts begin, each with its zero.
const ZEROS: &[u32] = &[
    0x0660, 0x06F0, 0x07C0, 0x0966, 0x09E6, 0x0A66, 0x0AE6, 0x0B66, 0x0BE6, 0x0C66, 0x0CE6, 0x0D66,
    0x0E50, 0x0ED0, 0x0F20, 0x1040, 0x17E0, 0x1810,
];

/// Whether `text` can be a number or a date at all. Most cells with text can't,
/// and a large table has millions.
fn has_digits(text: &str) -> bool {
    text.len() <= LONGEST && text.contains(char::is_numeric)
}

/// Bytes a number or date has at most, with all that stands around it.
const LONGEST: usize = 100;

/// The number `text` is.
pub(super) fn number(text: &str, decimals: Decimals) -> Option<Number> {
    if !has_digits(text) {
        return None;
    }
    let text = plain(text);
    let is_digit = |c: char| c.is_ascii_digit();
    let (mut first, last) = (text.find(is_digit)?, text.rfind(is_digit)? + 1);
    // `.5` and `-.5`, but not the point of `Fr.5`.
    if matches!(text[..first].trim_start_matches('-'), "." | ",") {
        first -= 1;
    }
    let (before, body, after) = (&text[..first], &text[first..last], &text[last..]);
    let in_brackets = before.contains('(') && after.contains(')');
    let after = after.trim();
    // `20,-` for no cents, and `20-` for less than nothing.
    let no_cents = [",--", ".--", ",-", ".-"];
    let after = no_cents.iter().find_map(|end| after.strip_prefix(end));
    let after = after.unwrap_or(text[last..].trim());
    let minuses = before.matches('-').count() + usize::from(after == "-");
    if minuses + usize::from(in_brackets) > 1 {
        return None;
    }
    let around = |part: &str| {
        let part = part.replace(['-', '+'], "");
        match in_brackets {
            true => part.replace(['(', ')'], "").trim().to_owned(),
            false => part.trim().to_owned(),
        }
    };
    let unit = match (around(before), around(after)) {
        (unit, none) if none.is_empty() && (unit.is_empty() || is_money(&unit)) => unit,
        (none, unit) if none.is_empty() && is_unit(&unit) => unit,
        _ => return None,
    };
    let value = digits(body, decimals)?;
    let is_less = in_brackets || minuses == 1;
    Some(Number {
        value: if is_less { -value } else { value },
        unit,
    })
}

/// The only way `text` can be read as a number, if there is only one.
pub(super) fn decimals_of(text: &str) -> Option<Decimals> {
    let reads = |decimals| number(text, decimals).is_some();
    match (reads(Decimals::Point), reads(Decimals::Comma)) {
        (true, false) => Some(Decimals::Point),
        (false, true) => Some(Decimals::Comma),
        _ => None,
    }
}

/// Whether a unit is one of money or a share, of which two can't be added.
pub(super) fn is_money(unit: &str) -> bool {
    let is_sign = |c: char| {
        matches!(c, '$' | '£' | '¥' | '¢' | '฿' | '؋' | '﷼' | '៛')
            || ('\u{20A0}'..='\u{20CF}').contains(&c)
    };
    unit.chars().any(is_sign)
        || (unit.len() == 3 && unit.bytes().all(|b| b.is_ascii_uppercase()))
        || MONEY.contains(&unit.to_lowercase().as_str())
}

fn is_unit(unit: &str) -> bool {
    let fits = |c: char| c.is_alphabetic() || " %‰°/.²³µ".contains(c);
    unit.is_empty() || is_money(unit) || (unit.chars().count() <= 12 && unit.chars().all(fits))
}

/// `text` with the digits and signs of a plain keyboard.
fn plain(text: &str) -> String {
    let sign = |c: char| match c {
        '\u{2212}' | '\u{2010}'..='\u{2013}' | '\u{FE63}' => '-',
        '\u{2019}' | '\u{066C}' => '\'',
        '\u{066B}' => '.',
        // Full width.
        '\u{FF01}'..='\u{FF5E}' => char::from_u32(c as u32 - 0xFEE0).unwrap_or(c),
        c if c.is_whitespace() => ' ',
        c if c.is_ascii() => c,
        c => {
            let zero = ZEROS
                .iter()
                .find(|zero| (**zero..**zero + 10).contains(&(c as u32)));
            let digit = zero.and_then(|zero| char::from_digit(c as u32 - zero, 10));
            digit.unwrap_or(c)
        }
    };
    text.trim().chars().map(sign).collect()
}

/// `1,234,567.89`, `1 234`, `12,34,567` or `1.2E+05`.
fn digits(body: &str, decimals: Decimals) -> Option<f64> {
    if body.contains(['e', 'E']) {
        return body.parse().ok().filter(|n: &f64| n.is_finite());
    }
    let point = match decimals {
        Decimals::Point => '.',
        Decimals::Comma => ',',
    };
    let (whole, part) = body.split_once(point).unwrap_or((body, ""));
    let is_digits = |s: &str| s.bytes().all(|b| b.is_ascii_digit());
    if !is_digits(part) {
        return None;
    }
    let sign = whole.chars().find(|c| !c.is_ascii_digit());
    if let Some(sign) = sign {
        let groups: Vec<&str> = whole.split(sign).collect();
        let (first, rest) = groups.split_first()?;
        let (last, middle) = rest.split_last()?;
        let fits = matches!(sign, ',' | '.' | ' ' | '\'' | '_')
            && groups.iter().all(|group| is_digits(group))
            && (1..=3).contains(&first.len())
            && last.len() == 3
            // India counts in hundreds above the thousand.
            && middle.iter().all(|group| matches!(group.len(), 2 | 3));
        if !fits {
            return None;
        }
    }
    let whole: String = whole.chars().filter(char::is_ascii_digit).collect();
    format!("0{whole}.{part}0").parse().ok()
}

/// The date `text` is, as `2025-03-14`, `2025-03-14 10:30` or, without a day,
/// `2025-03`.
pub(super) fn date(text: &str, order: Order) -> Option<String> {
    if !has_digits(text) {
        return None;
    }
    let text = plain(text);
    let (day, time) = match text.find(':') {
        None => (&text[..], None),
        Some(at) => {
            let begin = text[..at].rfind([' ', 'T'])?;
            (&text[..begin], Some(clock(&text[begin + 1..])?))
        }
    };
    let day = day.trim().trim_end_matches(',');
    let (mut numbers, mut words, mut signs) = (Vec::new(), Vec::new(), Vec::new());
    let kind = |c: char| match c {
        c if c.is_ascii_digit() => 0,
        c if c.is_alphabetic() => 1,
        _ => 2,
    };
    let mut rest = day;
    while let Some(first) = rest.chars().next() {
        let end = rest.find(|c| kind(c) != kind(first)).unwrap_or(rest.len());
        let (run, after) = rest.split_at(end);
        rest = after;
        match kind(first) {
            0 => numbers.push(run),
            1 => words.push(run.to_lowercase()),
            _ => signs.push(run.trim()),
        }
    }
    let n = |text: &str| text.parse::<u32>().ok();
    let (year, month, day) = match (&numbers[..], &words[..]) {
        // `年月日`, and the same in Korean.
        ([y, m, rest @ ..], [a, b, more @ ..])
            if y.len() == 4
                && matches!((&a[..], &b[..]), ("年", "月") | ("년", "월"))
                && rest.len() == more.len()
                && more.iter().all(|c| c == "日" || c == "일") =>
        {
            (n(y)?, n(m)?, rest.first().and_then(|d| n(d)))
        }
        ([a, b, c], []) => {
            let is_same = signs.len() == 2 && signs[0] == signs[1];
            if !is_same || !matches!(signs[0], "-" | "/" | ".") {
                return None;
            }
            match (a.len(), c.len(), order) {
                (4, 1..=2, _) => (n(a)?, n(b)?, Some(n(c)?)),
                (1..=2, 2 | 4, Order::Day) => (year_of(c)?, n(b)?, Some(n(a)?)),
                (1..=2, 2 | 4, Order::Month) => (year_of(c)?, n(a)?, Some(n(b)?)),
                _ => return None,
            }
        }
        ([y, m], []) if y.len() == 4 && m.len() == 2 && signs == ["-"] => (n(y)?, n(m)?, None),
        ([m, y], []) if y.len() == 4 && signs == ["/"] => (n(y)?, n(m)?, None),
        (numbers, words) => {
            let mut month = None;
            for word in words {
                match month_named(word) {
                    Some(found) if month.is_none() => month = Some(found),
                    None if FILLERS.contains(&word.as_str()) => {}
                    _ => return None,
                }
            }
            match numbers {
                [y] if y.len() == 4 => (n(y)?, month?, None),
                [y, d] if y.len() == 4 && d.len() <= 2 => (n(y)?, month?, Some(n(d)?)),
                [d, y] if d.len() <= 2 => (year_of(y)?, month?, Some(n(d)?)),
                _ => return None,
            }
        }
    };
    let exists = (1000..3000).contains(&year)
        && (1..=12).contains(&month)
        && day.is_none_or(|day| (1..=31).contains(&day));
    let time = time.map_or(String::new(), |time| format!(" {time}"));
    exists.then(|| match day {
        Some(day) => format!("{year:04}-{month:02}-{day:02}{time}"),
        None => format!("{year:04}-{month:02}"),
    })
}

/// The only order `text` can be a date with, if there is only one.
pub(super) fn order_of(text: &str) -> Option<Order> {
    match (date(text, Order::Day), date(text, Order::Month)) {
        (Some(_), None) => Some(Order::Day),
        (None, Some(_)) => Some(Order::Month),
        _ => None,
    }
}

/// `9:05`, `21:05:33` or `9:05 PM`, as `21:05` or `21:05:33`.
fn clock(text: &str) -> Option<String> {
    let text = text.trim().to_lowercase();
    // Parts of a second and the time zone are left out.
    let end = text.find(|c: char| !c.is_ascii_digit() && c != ':');
    let (time, after) = text.split_at(end.unwrap_or(text.len()));
    let mut parts = time.split(':').map(|part| part.parse::<u32>());
    let (Some(Ok(hour)), Some(Ok(minute))) = (parts.next(), parts.next()) else {
        return None;
    };
    let hour = match after.trim().replace('.', "").as_str() {
        "pm" if hour < 12 => hour + 12,
        "am" if hour == 12 => 0,
        _ => hour,
    };
    let second = parts.next().transpose().ok()?;
    let exists = hour < 24 && minute < 60 && second.is_none_or(|s| s < 61);
    exists.then(|| match second {
        Some(second) => format!("{hour:02}:{minute:02}:{second:02}"),
        None => format!("{hour:02}:{minute:02}"),
    })
}

/// `25` is 2025, and `97` is 1997.
fn year_of(text: &str) -> Option<u32> {
    let year = text.parse().ok()?;
    match text.len() {
        4 => Some(year),
        2 if year < 70 => Some(2000 + year),
        2 => Some(1900 + year),
        _ => None,
    }
}

/// Words that can stand in a date beside the month.
const FILLERS: &[&str] = &["st", "nd", "rd", "th", "of", "de", "del", "den", "le", "er"];

/// How the names of the months begin in English, German, French, Spanish,
/// Italian, Portuguese and Dutch.
const MONTHS: [&[&str]; 12] = [
    &["jan", "jän", "ene", "gen"],
    &["feb", "fév", "fev"],
    &["mar", "mär", "mrt", "maa"],
    &["apr", "avr", "abr"],
    &["may", "mai", "mei", "mag"],
    &["jun", "juin", "giu"],
    &["jul", "juil", "lug"],
    &["aug", "aoû", "aou", "ago"],
    &["sep", "set"],
    &["oct", "okt", "ott", "out"],
    &["nov"],
    &["dec", "déc", "dez", "dic"],
];

fn month_named(word: &str) -> Option<u32> {
    if word.chars().count() > 10 {
        return None;
    }
    let is_it = |begins: &&[&str]| begins.iter().any(|begin| word.starts_with(begin));
    MONTHS
        .iter()
        .position(|m| is_it(&m))
        .map(|at| at as u32 + 1)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn read(text: &str, decimals: Decimals) -> Option<(f64, String)> {
        number(text, decimals).map(|n| (n.value, n.unit))
    }

    #[test]
    fn numbers_as_they_are_written_in_many_places() {
        use Decimals::{Comma, Point};
        for (text, decimals, value, unit) in [
            ("18400", Point, 18400.0, ""),
            ("1,234,567.89", Point, 1234567.89, ""),
            ("1.234.567,89", Comma, 1234567.89, ""),
            ("1 234 567,89", Comma, 1234567.89, ""),
            ("1\u{202F}234", Point, 1234.0, ""),
            ("1'234.50", Point, 1234.5, ""),
            ("1’234", Point, 1234.0, ""),
            ("12,34,567", Point, 1234567.0, ""),
            ("1,234", Point, 1234.0, ""),
            ("1,234", Comma, 1.234, ""),
            (".5", Point, 0.5, ""),
            ("-.5", Point, -0.5, ""),
            ("1.2E+05", Point, 120000.0, ""),
            ("$1,200", Point, 1200.0, "$"),
            ("-$1,200.50", Point, -1200.5, "$"),
            ("($1,200)", Point, -1200.0, "$"),
            ("$(1,200)", Point, -1200.0, "$"),
            ("1.200,00 €", Comma, 1200.0, "€"),
            ("R$ 1.200,00", Comma, 1200.0, "R$"),
            ("EUR 12", Point, 12.0, "EUR"),
            ("Fr. 20.-", Point, 20.0, "Fr."),
            ("20,-", Comma, 20.0, ""),
            ("350-", Point, -350.0, ""),
            ("−7", Point, -7.0, ""),
            ("+7", Point, 7.0, ""),
            ("12.5%", Point, 12.5, "%"),
            ("12,5 %", Comma, 12.5, "%"),
            ("1,75 m", Comma, 1.75, "m"),
            ("120 m²", Point, 120.0, "m²"),
            ("٣٫٥", Point, 3.5, ""),
            ("๑,๒๓๔", Point, 1234.0, ""),
            ("１２３", Point, 123.0, ""),
            ("฿1,500", Point, 1500.0, "฿"),
        ] {
            let found = read(text, decimals);
            assert_eq!(found, Some((value, unit.into())), "{text}");
        }
    }

    #[test]
    fn what_is_no_number() {
        for text in [
            "",
            "-",
            "n/a",
            "Lyon",
            "Q1",
            "FY2025",
            "Room 204",
            "<5",
            "~20",
            "12:30",
            "3-5",
            "10/2025",
            "2025-03-14",
            "14.03.2025",
            "1,23,4",
            "12 34",
            "1.2.3",
            "--5",
            "5 (estimated by hand)",
            "1e999",
            "#DIV/0!",
            "+49 30 1234 567",
        ] {
            assert_eq!(read(text, Decimals::Point), None, "{text}");
            assert_eq!(read(text, Decimals::Comma), None, "{text}");
        }
    }

    #[test]
    fn some_numbers_say_which_sign_their_decimals_have() {
        for (text, only) in [
            ("3,5", Some(Decimals::Comma)),
            ("1.234,5", Some(Decimals::Comma)),
            ("1.234.567", Some(Decimals::Comma)),
            ("3.5", Some(Decimals::Point)),
            ("1,234.5", Some(Decimals::Point)),
            ("1,234,567", Some(Decimals::Point)),
            ("1,234", None),
            ("1.234", None),
            ("17", None),
            ("Lyon", None),
        ] {
            assert_eq!(decimals_of(text), only, "{text}");
        }
    }

    #[test]
    fn dates_as_they_are_written_in_many_places() {
        for (text, order, iso) in [
            ("2025-03-04", Order::Month, "2025-03-04"),
            ("2025/3/4", Order::Month, "2025-03-04"),
            ("04.03.2025", Order::Day, "2025-03-04"),
            ("4/3/25", Order::Day, "2025-03-04"),
            ("3/4/2025", Order::Month, "2025-03-04"),
            ("4/3/97", Order::Day, "1997-03-04"),
            ("2025-03-04T09:05:07Z", Order::Day, "2025-03-04 09:05:07"),
            ("2025-03-04 09:05", Order::Day, "2025-03-04 09:05"),
            ("3/4/2025 9:05 PM", Order::Month, "2025-03-04 21:05"),
            ("2025年3月4日", Order::Day, "2025-03-04"),
            ("2025년 3월 4일", Order::Day, "2025-03-04"),
            ("4 March 2025", Order::Month, "2025-03-04"),
            ("March 4th, 2025", Order::Day, "2025-03-04"),
            ("4-Mar-25", Order::Day, "2025-03-04"),
            ("4. März 2025", Order::Day, "2025-03-04"),
            ("4 de marzo de 2025", Order::Day, "2025-03-04"),
            ("4 juin 2025", Order::Day, "2025-06-04"),
            ("4 juil. 2025", Order::Day, "2025-07-04"),
            ("Mar 2025", Order::Day, "2025-03"),
            ("2025-03", Order::Day, "2025-03"),
            ("03/2025", Order::Day, "2025-03"),
            ("2025年3月", Order::Day, "2025-03"),
        ] {
            assert_eq!(date(text, order).as_deref(), Some(iso), "{text}");
        }
        for text in [
            "",
            "2025",
            "20250304",
            "1.2.3",
            "2025-13-01",
            "2025-03-32",
            "2025-26",
            "Lyon",
            "12:30",
            "31 rooms 2025",
            "3.2025",
            "10.0.19045",
            "Marchioness 4 2025",
            "1/2",
            "4 Mar",
        ] {
            assert_eq!(date(text, Order::Day), None, "{text}");
        }
        assert_eq!(order_of("14/3/2025"), Some(Order::Day));
        assert_eq!(order_of("3/14/2025"), Some(Order::Month));
        assert_eq!(order_of("3/4/2025"), None);
        assert_eq!(order_of("2025-03-14"), None);
    }
}
