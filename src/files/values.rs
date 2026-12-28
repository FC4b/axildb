//! Numbers and dates as people write them in tables.
//!
//! `1.234` is a thousand and more in one country and little more than one in
//! the next, and `03/04/2025` is in April or in March. One cell can't say
//! which; the others of its column mostly can. So each is read in a given way,
//! and the column decides which.

use std::borrow::Cow;
use std::collections::HashMap;
use std::sync::OnceLock;

use unicode_normalization::char::is_combining_mark;
use unicode_normalization::UnicodeNormalization;

/// The sign before the decimals. The other one can part thousands.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Decimals {
    Point,
    Comma,
}

impl Decimals {
    pub(super) fn sign(self) -> char {
        match self {
            Self::Point => '.',
            Self::Comma => ',',
        }
    }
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
    "руб.", "s/", "s/.", "tk", "sfr", "sfr.", "bs", "bs.", "b/.", "lei", "грн",
];

/// The codes of currencies. Without those that are English words: `TOP 10`.
const CODES: &str = "AED AFN AMD ANG AOA ARS ATS AUD AWG AZN BAM BBD BDT BEF BGN BHD BIF BMD BND \
    BOB BRL BSD BTC BTN BWP BYN BZD CAD CDF CHF CLP CNH CNY COP CRC CVE CZK DEM DJF DKK DOP DZD \
    EGP ERN ESP ETB ETH EUR FIM FJD FKP FRF GBP GEL GHS GIP GMD GNF GRD GTQ GYD HKD HNL HRK HTG \
    HUF IDR IEP ILS INR IQD IRR ISK ITL JMD JOD JPY KES KGS KHR KMF KPW KRW KWD KYD KZT LAK LBP \
    LKR LRD LSL LTL LVL LYD MAD MDL MGA MKD MMK MNT MRU MUR MVR MWK MXN MYR MZN NAD NGN NIO NLG \
    NOK NPR NTD NZD OMR PAB PEN PGK PHP PKR PLN PTE PYG QAR RMB RON RSD RUB RWF SAR SBD SCR SDG \
    SEK SGD SHP SKK SLE SRD SSP STN SVC SYP SZL THB TJS TMT TND TRY TTD TWD TZS UAH UGX USD UYU \
    UZS VES VND VUV WST XAF XCD XOF XPF YER ZAR ZMW ZWG ZWL";

/// The unit of times, which are counted in hours.
pub(super) const TIME: &str = "h:mm";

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

/// Whether `text` is a name made of digits: `01067` is not 1067, and of more
/// than 15 digits a number would lose the last ones.
pub(super) fn is_code(text: &str) -> bool {
    let is_long = text.len() > 15 || (text.len() > 1 && text.starts_with('0'));
    is_long && text.bytes().all(|b| b.is_ascii_digit())
}

/// Whether `cell`, which has the number `n` and no unit, shows it as the name of
/// something, with more than its digits: `01067`, `A-1234`, `2025-0007` or
/// `555-0134`.
pub(super) fn is_name_of(cell: &str, n: f64) -> bool {
    if is_code(cell) {
        return true;
    }
    let is_digit = |c: char| c.is_ascii_digit();
    let (Some(first), Some(last)) = (cell.find(is_digit), cell.rfind(is_digit)) else {
        return false;
    };
    let (before, own, after) = (&cell[..first], &cell[first..=last], &cell[last + 1..]);
    if n.fract() != 0.0 || own.contains(['.', ',', '\'']) {
        return false;
    }
    let has_words = |part: &str| part.contains(char::is_alphanumeric);
    // `1234 567` is a number with blanks.
    let is_plain = own.chars().all(|c| c.is_ascii_digit() || c.is_whitespace());
    let has_more = !is_plain
        || (own.len() > 1 && own.starts_with('0'))
        || has_words(before)
        || before.ends_with('-')
        || has_words(after);
    if !has_more {
        return false;
    }
    let digits: String = own.chars().filter(|c| is_digit(*c)).collect();
    // `2025-0007` has more before its number.
    let is_all = digits.parse() == Ok(n) || digits.ends_with(&n.to_string());
    let is_it = |decimals| number(cell, decimals).is_some_and(|own| own.value == n);
    is_all && !is_it(Decimals::Point) && !is_it(Decimals::Comma)
}

/// The number `text` is.
pub(super) fn number(text: &str, decimals: Decimals) -> Option<Number> {
    if !has_digits(text) {
        return None;
    }
    let text = plain(text);
    if is_code(&text) {
        return None;
    }
    if text.contains(':') {
        return hours(&text).map(|value| Number {
            value,
            unit: TIME.into(),
        });
    }
    let is_digit = |c: char| c.is_ascii_digit();
    let (mut first, last) = (text.find(is_digit)?, text.rfind(is_digit)? + 1);
    // `.5` and `$.50`, but not the point of `Fr.5`.
    let lead = text[..first].trim_end_matches(['.', ',']);
    let is_abbreviated = lead.ends_with(char::is_alphabetic) || is_money(text[..first].trim());
    if lead.len() + 1 == first && !is_abbreviated {
        first -= 1;
    }
    let (before, body, after) = (&text[..first], &text[first..last], &text[last..]);
    // `20,-` is no cents, and `20-` less than nothing.
    let point = decimals.sign();
    let no_cents = after.strip_prefix(point).and_then(|end| {
        let end = end.strip_prefix("--").or_else(|| end.strip_prefix('-'));
        end.filter(|_| !body.contains(point))
    });
    let after = no_cents.unwrap_or(after);

    let in_brackets = before.contains('(') && after.contains(')');
    let (before, sign) = without_sign(before.trim())?;
    // After a number, a sign belongs to it only right behind it or its unit:
    // `3-day` and `5 - late` are no numbers.
    let after = after.trim_end();
    let (after, is_less_after) = match after.strip_prefix('-') {
        Some("") => ("", true),
        Some(rest) if rest.starts_with(' ') && is_money(rest.trim()) => (rest.trim(), true),
        _ => match after.strip_suffix('-') {
            Some(rest) if is_money(rest.trim()) => (rest.trim(), true),
            _ => (after.trim(), false),
        },
    };
    // `(+5%)` is more to some and less to others.
    let signs = [in_brackets, sign.is_some(), is_less_after];
    if after.contains(['-', '+']) || signs.iter().filter(|is| **is).count() > 1 {
        return None;
    }
    let around = |part: &str| match in_brackets {
        true => part.replacen(['(', ')'], "", 1).trim().to_owned(),
        false => part.to_owned(),
    };
    let unit = match (around(before), around(after)) {
        // `%50` in Turkey.
        (unit, none) if none.is_empty() && (matches!(&unit[..], "" | "%") || is_money(&unit)) => {
            unit
        }
        (none, unit) if none.is_empty() && is_unit(&unit) => unit,
        // `$3.20/kg`
        (unit, per) if per.starts_with('/') && is_money(&format!("{unit}{per}")) => unit + &per,
        _ => return None,
    };
    let value = digits(body, decimals)?;
    let is_less = in_brackets || is_less_after || sign == Some('-');
    Some(Number {
        value: if is_less { -value } else { value },
        unit,
    })
}

/// What stands before a number without the sign for more or less, which comes
/// first or last, and that sign.
fn without_sign(before: &str) -> Option<(&str, Option<char>)> {
    let first = before.strip_prefix(['-', '+']);
    let rest = first.or_else(|| before.strip_suffix(['-', '+']));
    let rest = rest.unwrap_or(before);
    let sign = before.chars().find(|c| matches!(c, '-' | '+'));
    (!rest.contains(['-', '+'])).then_some((rest.trim(), sign))
}

/// The number that `cell` shows, where `value` is known to be what it means:
/// of the two ways to read it the nearer one.
pub(super) fn shown(cell: &str, value: f64) -> Option<(Number, Decimals)> {
    let ways = [Decimals::Point, Decimals::Comma].into_iter();
    let read = ways.filter_map(|decimals| Some((number(cell, decimals)?, decimals)));
    read.min_by(|(a, _), (b, _)| {
        let far = |n: &Number| (n.value - value).abs();
        far(a).total_cmp(&far(b))
    })
}

/// `8:30`, `26:00:15` or `9:05 PM` in hours.
fn hours(text: &str) -> Option<f64> {
    let rest = text.strip_prefix('-').unwrap_or(text);
    let end = rest.find(|c: char| !c.is_ascii_digit() && !matches!(c, ':' | '.'));
    let (time, after) = rest.split_at(end.unwrap_or(rest.len()));
    let mut parts = time.split(':');
    let (hour, minute) = (parts.next()?, parts.next()?);
    let second = parts.next().unwrap_or("0");
    let is_whole = |part: &str| part.bytes().all(|b| b.is_ascii_digit());
    if !(1..=8).contains(&hour.len()) || !is_whole(hour) || minute.len() != 2 || !is_whole(minute) {
        return None;
    }
    let (minute, second): (u32, f64) = (minute.parse().ok()?, second.parse().ok()?);
    if minute > 59 || second >= 60.0 || parts.next().is_some() {
        return None;
    }
    let hour = match half_of_day(after) {
        _ if after.trim().is_empty() => hour.parse().ok()?,
        // `9:00 AM - 5:00 PM` is no time, and `-9:00 AM` neither.
        Some((half, "")) if rest.len() == text.len() => in_day(hour.parse().ok()?, half)?,
        _ => return None,
    };
    let hours = f64::from(hour) + f64::from(minute) / 60.0 + second / 3600.0;
    Some(if rest.len() < text.len() {
        -hours
    } else {
        hours
    })
}

/// Hours as `8:30`, with the seconds if there are some.
pub(super) fn time(hours: f64) -> String {
    let seconds = (hours * 3600.0).round();
    let sign = if seconds < 0.0 { "-" } else { "" };
    let all = seconds.abs() as u64;
    let (hour, minute, second) = (all / 3600, all / 60 % 60, all % 60);
    match second {
        0 => format!("{sign}{hour}:{minute:02}"),
        _ => format!("{sign}{hour}:{minute:02}:{second:02}"),
    }
}

/// Whether `after` begins with `PM`, or with `AM`, and what is behind that.
fn half_of_day(after: &str) -> Option<(bool, &str)> {
    let after = after.trim();
    let (word, rest) = after.split_once(' ').unwrap_or((after, ""));
    match word.replace('.', "").to_lowercase().as_str() {
        "pm" => Some((true, rest.trim_start())),
        "am" => Some((false, rest.trim_start())),
        _ => None,
    }
}

/// Whether `after` a time there is nothing more than the name of a zone or its
/// hours, as `+05:30`. `- 17:00` is the end of something, and `(cancelled)` a
/// remark.
fn is_zone(after: &str) -> bool {
    let is_place = |name: &str| name.contains('/') && !name.contains(char::is_whitespace);
    let after = after.trim();
    // `+01:00[Europe/Paris]`, but not `[cancelled]`.
    let inner = after
        .strip_suffix(']')
        .and_then(|after| after.split_once('['));
    let after = match inner {
        Some((after, place)) if !after.is_empty() && is_place(place) => after,
        _ => after,
    };
    let sign = after.find(['+', '-']);
    let (name, hours) = after.split_at(sign.unwrap_or(after.len()));
    let digits: String = hours.chars().filter(char::is_ascii_digit).collect();
    let are_hours = hours.is_empty()
        || (hours[1..].chars().all(|c| c.is_ascii_digit() || c == ':')
            && matches!(digits.len(), 1 | 2 | 4)
            && digits[..digits.len().min(2)]
                .parse()
                .is_ok_and(|hour: u32| hour <= 14));
    let name = name.trim();
    // `CEST` and nearly all others end in it: for `time`.
    let is_short = (2..=5).contains(&name.len())
        && name.bytes().all(|b| b.is_ascii_uppercase())
        && name.ends_with('T');
    let is_known = ZONES.contains(&name.to_lowercase().as_str());
    are_hours && (name.is_empty() || is_short || is_place(name) || is_known)
}

/// Other names of zones, and what is written after a time for `o'clock`.
const ZONES: &[&str] = &[
    "z", "utc", "gmt", "msk", "wib", "wita", "h", "hrs", "uhr", "น.", "น",
];

/// The hour of the day that `hour` is in its first or second half.
fn in_day(hour: u32, is_second: bool) -> Option<u32> {
    let half = if is_second { 12 } else { 0 };
    (1..=12).contains(&hour).then_some(hour % 12 + half)
}

/// Whether a unit is one of money or a share, of which two can't be added.
pub(super) fn is_money(unit: &str) -> bool {
    let is_sign = |c: char| {
        matches!(c, '$' | '£' | '¥' | '¢' | '฿' | '؋' | '﷼' | '៛')
            || ('\u{20A0}'..='\u{20CF}').contains(&c)
    };
    // `R$`, `US$` and `€/kg`, but not `over $`.
    let (own, _) = unit.split_once('/').unwrap_or((unit, ""));
    let own = own.trim_end();
    let letters = own.chars().filter(|c| c.is_alphabetic()).count();
    let is_signed = own.chars().any(is_sign)
        && letters <= 3
        && own.chars().all(|c| is_sign(c) || c.is_alphabetic());
    (is_signed && is_measure(unit))
        || (unit.len() == 3 && !unit.contains(' ') && CODES.contains(unit))
        || MONEY.contains(&unit.to_lowercase().as_str())
}

fn is_unit(unit: &str) -> bool {
    let fits = |c: char| c.is_alphabetic() || " %‰°/.²³µ".contains(c);
    let has_one = |c: char| c.is_alphabetic() || "%‰°".contains(c);
    let is_word = is_measure(unit) && unit.chars().all(fits) && unit.contains(has_one);
    unit.is_empty() || is_money(unit) || is_word
}

/// Whether `unit` is short enough for one.
fn is_measure(unit: &str) -> bool {
    unit.chars().count() <= 12
}

/// `text` with the digits and signs of a plain keyboard.
pub(super) fn plain(text: &str) -> String {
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
    if let Some((before, power)) = body.split_once(['e', 'E']) {
        // Programs write `1.2E+05`, `1.2E5` or `1e-05`. `4E000` is a name.
        let sign = decimals.sign();
        if !power.starts_with(['+', '-']) && !before.contains(sign) {
            return None;
        }
        // `1.234E+05` can be read as one with a point only.
        let body = match before.contains(sign) {
            true => body.replacen(sign, ".", 1),
            false if before.bytes().all(|b| b.is_ascii_digit()) => body.to_owned(),
            false => return None,
        };
        return body.parse().ok().filter(|n: &f64| n.is_finite());
    }
    let (whole, part) = body.split_once(decimals.sign()).unwrap_or((body, ""));
    let is_digits = |s: &str| s.bytes().all(|b| b.is_ascii_digit());
    if !is_digits(part) {
        return None;
    }
    let sign = whole.chars().find(|c| !c.is_ascii_digit());
    if let Some(sign) = sign {
        let groups: Vec<&str> = whole.split(sign).collect();
        let (first, rest) = groups.split_first()?;
        let (last, middle) = rest.split_last()?;
        let are_of = |len: usize| middle.iter().all(|group| group.len() == len);
        // India counts in hundreds above the thousand.
        let is_indian = sign == ',' && first.len() <= 2 && are_of(2);
        let fits = matches!(sign, ',' | '.' | ' ' | '\'' | '_')
            && groups.iter().all(|group| is_digits(group))
            && (1..=3).contains(&first.len())
            // `0.500` has no thousands.
            && !first.starts_with('0')
            && last.len() == 3
            && (are_of(3) || is_indian);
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
    // How many words are before each number, and the sign right before it.
    let mut before = Vec::new();
    let kind = |c: char| match c {
        c if c.is_ascii_digit() => 0,
        // Some languages have marks for vowels and tones.
        c if c.is_alphabetic() || is_combining_mark(c) => 1,
        _ => 2,
    };
    // A letter with a mark can be written as two.
    let day: Cow<'_, str> = match day.is_ascii() {
        true => day.into(),
        false => day.nfc().collect::<String>().into(),
    };
    let day = with_whole_month(&day);
    let mut rest = &day[..];
    while let Some(first) = rest.chars().next() {
        let end = rest.find(|c| kind(c) != kind(first)).unwrap_or(rest.len());
        let (run, after) = rest.split_at(end);
        rest = after;
        match kind(first) {
            0 => {
                before.push((words.len(), signs.last().copied()));
                numbers.push(run);
            }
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
                && rest.len() < 2
                && signs.iter().all(|sign| sign.is_empty())
                && more.iter().all(|c| c == "日" || c == "일") =>
        {
            (n(y)?, n(m)?, rest.first().and_then(|d| n(d)))
        }
        // `14 tháng 3 năm 2025`, with or without the day.
        ([day @ .., m, y], [words @ .., month, year])
            if y.len() == 4
                && (&month[..], &year[..]) == ("tháng", "năm")
                && day.len() < 2
                && words.iter().all(|word| word == "ngày")
                && signs.iter().all(|sign| sign.is_empty()) =>
        {
            (n(y)?, n(m)?, day.first().and_then(|d| n(d)))
        }
        ([a, b, c], []) => {
            let is_same = signs.len() == 2 && signs[0] == signs[1];
            if !is_same || !matches!(signs[0], "-" | "/" | ".") || b.len() > 2 {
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
        ([m, y], []) if y.len() == 4 && m.len() < 3 && signs == ["/"] => (n(y)?, n(m)?, None),
        (numbers @ ([_] | [_, _]), words) if words.len() <= 4 => {
            // `$10 / May` is a price.
            let is_date = |sign: &&str| matches!(*sign, "" | "-" | "/" | "." | "," | "'");
            if !signs.iter().all(is_date) {
                return None;
            }
            let (mut month, mut place) = (None, 0);
            for (at, word) in words.iter().enumerate() {
                match month_named(word) {
                    Some(found) if month.is_none() => (month, place) = (Some(found), at),
                    None if FILLERS.contains(&word.as_str()) => {}
                    _ => return None,
                }
            }
            match numbers {
                [y] if y.len() == 4 => (n(y)?, month?, None),
                [y, d] if y.len() == 4 && d.len() <= 2 => (n(y)?, month?, Some(n(d)?)),
                // `10-20 May` are days, `10 May 20` and `May 10, 20` have a year.
                [d, y] if d.len() <= 2 => {
                    let is_between = before[0].0 <= place && place < before[1].0;
                    if y.len() != 4 && !is_between && before[1].1 != Some(",") {
                        return None;
                    }
                    // There, `68` is 2568.
                    let is_thai = words
                        .get(place)
                        .is_some_and(|word| THAI_MONTHS[1].contains(&word[..]));
                    let year = match is_thai && y.len() == 2 {
                        true => 2500 + n(y)?,
                        false => year_of(y)?,
                    };
                    (year, month?, Some(n(d)?))
                }
                _ => return None,
            }
        }
        _ => return None,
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

/// `14 มี.ค. 2568` with the whole name of the month, which has no points in it.
fn with_whole_month(text: &str) -> Cow<'_, str> {
    if text.contains('.') && text.contains(|c| matches!(c, '\u{E01}'..='\u{E5B}')) {
        let whole = THAI_MONTHS[1].split_whitespace();
        for (short, whole) in THAI_MONTHS[0].split_whitespace().zip(whole) {
            if let Some((before, after)) = text.split_once(short.trim_end_matches('.')) {
                return format!("{before}{whole}{after}").into();
            }
        }
    }
    text.into()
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
    let text = text.trim();
    // Parts of a second and the time zone are left out.
    let end = text.find(|c: char| !c.is_ascii_digit() && c != ':');
    let (time, after) = text.split_at(end.unwrap_or(text.len()));
    let mut parts = time.split(':').map(|part| part.parse::<u32>());
    let (Some(Ok(hour)), Some(Ok(minute))) = (parts.next(), parts.next()) else {
        return None;
    };
    // `9:05:07.25 PM EST`
    let after = after.trim_start_matches(|c: char| c == '.' || c == ',' || c.is_ascii_digit());
    let (hour, zone) = match half_of_day(after) {
        Some((half, zone)) if hour <= 12 => (in_day(hour, half)?, zone),
        Some((_, zone)) => (hour, zone),
        None => (hour, after),
    };
    if !is_zone(zone) {
        return None;
    }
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
const FILLERS: &[&str] = &[
    "st",
    "nd",
    "rd",
    "th",
    "of",
    "de",
    "del",
    "den",
    "le",
    "er",
    "г",
    "года",
    "р",
    "року",
    "วันที่",
    "พ",
    "ศ",
    "ค",
];

/// The months in Thai, short and whole.
const THAI_MONTHS: [&str; 2] = [
    "ม.ค. ก.พ. มี.ค. เม.ย. พ.ค. มิ.ย. ก.ค. ส.ค. ก.ย. ต.ค. พ.ย. ธ.ค.",
    "มกราคม กุมภาพันธ์ มีนาคม เมษายน พฤษภาคม มิถุนายน กรกฎาคม สิงหาคม กันยายน ตุลาคม พฤศจิกายน ธันวาคม",
];

/// The months in English, German, French, Spanish, Italian, Portuguese, Dutch,
/// the languages of the north, Russian and Ukrainian. These can be shortened.
const MONTHS: &[&str] = &[
    "january february march april may june july august september october november december",
    "januar februar märz april mai juni juli august september oktober november dezember",
    "jänner feber maerz april mai juni juli august september oktober november dezember",
    "janvier février mars avril mai juin juillet août septembre octobre novembre décembre",
    "janvier fevrier mars avril mai juin juillet aout septembre octobre novembre decembre",
    "enero febrero marzo abril mayo junio julio agosto septiembre octubre noviembre diciembre",
    "gennaio febbraio marzo aprile maggio giugno luglio agosto settembre ottobre novembre dicembre",
    "janeiro fevereiro março abril maio junho julho agosto setembro outubro novembro dezembro",
    "januari februari maart april mei juni juli augustus september oktober november december",
    "januari februari mrt april mei juni juli augustus september oktober november december",
    "januari februari mars april maj juni juli augusti september oktober november december",
    "januar februar marts april maj juni juli august september oktober november december",
    "januar februar mars april mai juni juli august september oktober november desember",
    "января февраля марта апреля мая июня июля августа сентября октября ноября декабря",
    "январь февраль март апрель май июнь июль август сентябрь октябрь ноябрь декабрь",
    "січня лютого березня квітня травня червня липня серпня вересня жовтня листопада грудня",
    "січень лютий березень квітень травень червень липень серпень вересень жовтень листопад \
     грудень",
];

/// And in Polish, Czech, Turkish, Indonesian, Malay, Filipino, Romanian,
/// Hungarian, Finnish, Greek, Hebrew, Arabic and Hindi. Short, they would be
/// words of other languages: `led`, `pro` and `lip`.
const WHOLE_MONTHS: &[&str] = &[
    "stycznia lutego marca kwietnia maja czerwca lipca sierpnia września października listopada \
     grudnia",
    "styczeń luty marzec kwiecień maj czerwiec lipiec sierpień wrzesień październik listopad \
     grudzień",
    "ledna února března dubna května června července srpna září října listopadu prosince",
    "leden únor březen duben květen červen červenec srpen září říjen listopad prosinec",
    "ocak şubat mart nisan mayıs haziran temmuz ağustos eylül ekim kasım aralık",
    "januari februari maret april mei juni juli agustus september oktober november desember",
    "januari februari mac april mei jun julai ogos september oktober november disember",
    "enero pebrero marso abril mayo hunyo hulyo agosto setyembre oktubre nobyembre disyembre",
    "ianuarie februarie martie aprilie mai iunie iulie august septembrie octombrie noiembrie \
     decembrie",
    "január február március április május június július augusztus szeptember október november \
     december",
    "tammikuu helmikuu maaliskuu huhtikuu toukokuu kesäkuu heinäkuu elokuu syyskuu lokakuu \
     marraskuu joulukuu",
    "tammikuuta helmikuuta maaliskuuta huhtikuuta toukokuuta kesäkuuta heinäkuuta elokuuta \
     syyskuuta lokakuuta marraskuuta joulukuuta",
    "ιανουάριος φεβρουάριος μάρτιος απρίλιος μάιος ιούνιος ιούλιος αύγουστος σεπτέμβριος \
     οκτώβριος νοέμβριος δεκέμβριος",
    "ιανουαρίου φεβρουαρίου μαρτίου απριλίου μαΐου ιουνίου ιουλίου αυγούστου σεπτεμβρίου \
     οκτωβρίου νοεμβρίου δεκεμβρίου",
    "ינואר פברואר מרץ אפריל מאי יוני יולי אוגוסט ספטמבר אוקטובר נובמבר דצמבר",
    "בינואר בפברואר במרץ באפריל במאי ביוני ביולי באוגוסט בספטמבר באוקטובר בנובמבר בדצמבר",
    "يناير فبراير مارس أبريل مايو يونيو يوليو أغسطس سبتمبر أكتوبر نوفمبر ديسمبر",
    "जनवरी फरवरी मार्च अप्रैल मई जून जुलाई अगस्त सितंबर अक्टूबर नवंबर दिसंबर",
    "जनवरी फ\u{93C}रवरी मार्च अप्रैल मई जून जुलाई अगस्त सितम्बर अक्तूबर नवम्बर दिसम्बर",
];

/// The month that `word` is the name of, or the beginning of its name. Not
/// `Market`, though it begins as March does, and not `jui`, which is two.
fn month_named(word: &str) -> Option<u32> {
    static NAMES: OnceLock<HashMap<String, Option<u32>>> = OnceLock::new();
    let names = NAMES.get_or_init(|| {
        let of = |languages: &'static [&str]| {
            let months = languages.iter().map(|months| months.split_whitespace());
            months.flat_map(|months| (1..).zip(months))
        };
        let mut found: HashMap<String, Option<u32>> = HashMap::new();
        for (month, name) in of(MONTHS) {
            let ends = name.char_indices().map(|(at, _)| at).skip(3);
            for end in ends {
                let own = found.entry(name[..end].into()).or_insert(Some(month));
                *own = own.filter(|own| *own == month);
            }
        }
        // Whole, it is that month, whatever else begins with it.
        let whole = of(MONTHS)
            .chain(of(WHOLE_MONTHS))
            .chain(of(&THAI_MONTHS[1..]));
        found.extend(whole.map(|(month, name)| (name.into(), Some(month))));
        // `FEVRIER`, `ΜΑΡΤΙΟΥ` and `KASIM`: in capitals many leave the marks out.
        let mut without: HashMap<String, Option<u32>> = HashMap::new();
        for (name, month) in &found {
            let own = without.entry(bare(name)).or_insert(*month);
            *own = own.filter(|_| own == month);
        }
        without.extend(found);
        without
    });
    let found = names.get(word).copied();
    let found = found.or_else(|| names.get(&bare(word)).copied().filter(|_| !word.is_ascii()));
    found?
}

/// `word` without the marks over and under its letters, and with a point on
/// each `i`.
fn bare(word: &str) -> String {
    let is_mark = |c: &char| ('\u{300}'..='\u{36F}').contains(c);
    let own = word.nfd().filter(|c| !is_mark(c));
    own.map(|c| if c == 'ı' { 'i' } else { c }).nfc().collect()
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
            ("8:30", Comma, 8.5, "h:mm"),
            ("-26:15", Point, -26.25, "h:mm"),
            ("0:00:36", Point, 0.01, "h:mm"),
            ("9:45 p.m.", Point, 21.75, "h:mm"),
            ("$.50", Point, 0.5, "$"),
            ("($.50)", Point, -0.5, "$"),
            ("Fr. .50", Point, 0.5, "Fr."),
            ("S/.5", Point, 5.0, "S/."),
            ("$-5", Point, -5.0, "$"),
            ("+$5", Point, 5.0, "$"),
            ("100- €", Point, -100.0, "€"),
            ("100 €-", Point, -100.0, "€"),
            ("1.234,- €", Comma, 1234.0, "€"),
            ("1,234.--", Point, 1234.0, ""),
            ("0,500", Comma, 0.5, ""),
            ("50 € / month", Point, 50.0, "€ / month"),
            ("$3.20/kg", Point, 3.2, "$/kg"),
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
            "12:3",
            "12:60",
            "13:30 PM",
            "5 - late",
            "1 - High",
            "5 –",
            "ERR 500",
            "JAN 15",
            "TOP 10",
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
            "10.20.30.100",
            "1.23.456",
            "1,234,56,789",
            "<$50",
            "~$20",
            "Over $100",
            "3-day",
            "10+",
            "+-5",
            "100--",
            "100-%",
            "(+5%)",
            "4E000",
            "1.234,5E+05",
            "12E5",
            "-1 /",
            "+5-",
            "0,500.0.1",
        ] {
            assert_eq!(read(text, Decimals::Point), None, "{text}");
            assert_eq!(read(text, Decimals::Comma), None, "{text}");
        }
    }

    fn decimals_of(text: &str) -> Option<Decimals> {
        let reads = |decimals| number(text, decimals).is_some();
        match (reads(Decimals::Point), reads(Decimals::Comma)) {
            (true, false) => Some(Decimals::Point),
            (false, true) => Some(Decimals::Comma),
            _ => None,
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
            ("1.234,-", Some(Decimals::Comma)),
            ("20.-", Some(Decimals::Point)),
            ("0.500", Some(Decimals::Point)),
            ("0,500", Some(Decimals::Comma)),
            ("17", None),
            ("Lyon", None),
        ] {
            assert_eq!(decimals_of(text), only, "{text}");
        }
    }

    #[test]
    fn hours_are_written_as_a_clock_shows_them() {
        for (hours, text) in [
            (8.5, "8:30"),
            (41.75, "41:45"),
            (-0.25, "-0:15"),
            (0.01, "0:00:36"),
            (7.999_999_999, "8:00"),
        ] {
            assert_eq!(time(hours), text);
        }
    }

    #[test]
    fn the_name_of_a_month_is_that_of_no_other() {
        let mut known: HashMap<&str, usize> = HashMap::new();
        for months in MONTHS.iter().chain(WHOLE_MONTHS).chain(&THAI_MONTHS) {
            let months: Vec<&str> = months.split_whitespace().collect();
            assert_eq!(months.len(), 12, "{months:?}");
            for (at, name) in months.into_iter().enumerate() {
                assert_eq!(*known.entry(name).or_insert(at), at, "{name}");
                // Nor in capitals without its marks, of which `ม.ค.` has none.
                let own = bare(&name.to_uppercase()).to_lowercase();
                let found = month_named(&own);
                let is_short = name.contains('.');
                assert_eq!(found, (!is_short).then_some(at as u32 + 1), "{own}");
            }
        }
    }

    #[test]
    fn digits_can_be_a_name() {
        for (cell, n) in [
            ("01067", 1067.0),
            ("00000", 0.0),
            ("A-0007", 7.0),
            ("555-0134", 5_550_134.0),
            ("A-1234", 1234.0),
            ("1234-B", 1234.0),
            ("2025-0007", 7.0),
            ("K1234", 1234.0),
            ("Nr. 7", 7.0),
            // Shown so by a format for telephones.
            ("-1234", 1234.0),
            ("01 23 45 67 89", 123_456_789.0),
            ("1234567890123456", 1_234_567_890_123_456.0),
        ] {
            assert!(is_name_of(cell, n), "{cell}");
        }
        for (cell, n) in [
            ("1067", 1067.0),
            ("0", 0.0),
            ("0.00", 0.0),
            ("0.5", 0.5),
            ("1,067", 1067.0),
            ("1 067.50", 1067.5),
            ("1234 567", 1_234_567.0),
            ("\u{25B2} 5", 5.0),
            ("(5)", -5.0),
            ("5 kg", 5.0),
            ("$1.5M", 1.5e6),
            ("5.\u{2013}", 5.0),
            ("A-0007", 8.0),
            ("none", 0.0),
        ] {
            assert!(!is_name_of(cell, n), "{cell}");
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
            ("2025-03-04 9:05 PM EST", Order::Day, "2025-03-04 21:05"),
            (
                "2025-03-04T09:05:07.25+05:30",
                Order::Day,
                "2025-03-04 09:05:07",
            ),
            ("2025-03-04 09:05 UTC-3", Order::Day, "2025-03-04 09:05"),
            (
                "2025-03-04T09:05+01:00[Europe/Paris]",
                Order::Day,
                "2025-03-04 09:05",
            ),
            ("04.03.2025 9:05 Uhr", Order::Day, "2025-03-04 09:05"),
            (
                "2025-03-04 12:15:07.500 AM",
                Order::Day,
                "2025-03-04 00:15:07",
            ),
            ("2025年3月4日", Order::Day, "2025-03-04"),
            ("2025년 3월 4일", Order::Day, "2025-03-04"),
            ("4 มีนาคม 2568", Order::Day, "2568-03-04"),
            ("วันที่ 4 มี.ค. 2568", Order::Day, "2568-03-04"),
            ("4 มี.ค. 68", Order::Day, "2568-03-04"),
            ("4มี.ค.68", Order::Day, "2568-03-04"),
            ("๔ กุมภาพันธ์ พ.ศ. ๒๕๖๘", Order::Day, "2568-02-04"),
            ("เม.ย. 2568", Order::Day, "2568-04"),
            ("4 tháng 3 năm 2025", Order::Day, "2025-03-04"),
            ("Ngày 4 tháng 3 năm 2025", Order::Day, "2025-03-04"),
            ("Tháng 3 năm 2025", Order::Day, "2025-03"),
            ("4 फ़रवरी 2025", Order::Day, "2025-02-04"),
            // The same with its first letter in one sign, and others in two.
            ("4 \u{95E}रवरी 2025", Order::Day, "2025-02-04"),
            ("4 fe\u{301}vrier 2025", Order::Day, "2025-02-04"),
            ("4 tha\u{301}ng 3 na\u{306}m 2025", Order::Day, "2025-03-04"),
            ("04 NİSAN 2025", Order::Day, "2025-04-04"),
            ("04 KASIM 2025", Order::Day, "2025-11-04"),
            ("04 HAZİRAN 2025", Order::Day, "2025-06-04"),
            ("4 ΜΑΡΤΙΟΥ 2025", Order::Day, "2025-03-04"),
            ("4 AOÛT 2025", Order::Day, "2025-08-04"),
            ("4 अक्टूबर 2025", Order::Day, "2025-10-04"),
            ("٤ مارس ٢٠٢٥", Order::Day, "2025-03-04"),
            ("4 במרץ 2025", Order::Day, "2025-03-04"),
            ("4 Μαρτίου 2025", Order::Day, "2025-03-04"),
            ("4. maaliskuuta 2025", Order::Day, "2025-03-04"),
            ("2025. március 4.", Order::Day, "2025-03-04"),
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
            ("Set 2025", Order::Day, "2025-09"),
            ("May 4, 25", Order::Day, "2025-05-04"),
            ("4 de mayo de 25", Order::Day, "2025-05-04"),
            ("4 May '25", Order::Day, "2025-05-04"),
            ("4 mai 2025", Order::Day, "2025-05-04"),
            ("4 марта 2025 г.", Order::Day, "2025-03-04"),
            ("4 lipca 2025", Order::Day, "2025-07-04"),
            ("červen 2025", Order::Day, "2025-06"),
            ("4 Eylül 2025", Order::Day, "2025-09-04"),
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
            "Market 2025",
            "Margin 2025",
            "Output 2025",
            "Main 2025",
            "LED 2025",
            "jui 2025",
            "10-20 May",
            "May 10-20",
            "2025年3月1日〜31日",
            "2025년 3월 1일-31일",
            "2025-03-04 9:00 AM - 5:00 PM",
            "2025-03-04 09:00 - 2025-03-06 17:00",
            "2025-03-04 09:00 Flight to Paris",
            "2025-03-04 09:00 (cancelled)",
            "2025-03-04 09:00 late",
            "2025-03-04 09:00 [cancelled]",
            "001/2025",
            "2025/001",
            "2025-001-01",
            "15.50 € (May)",
            "$10 / May 2025",
        ] {
            assert_eq!(date(text, Order::Day), None, "{text}");
        }
        assert_eq!(order_of("14/3/2025"), Some(Order::Day));
        assert_eq!(order_of("3/14/2025"), Some(Order::Month));
        assert_eq!(order_of("3/4/2025"), None);
        assert_eq!(order_of("2025-03-14"), None);
    }
}
