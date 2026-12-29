//! PDF, by the page.

use std::collections::{HashMap, HashSet};
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use pdf_oxide::converters::ConversionOptions;
use pdf_oxide::extractors::auto::PageKind;
use pdf_oxide::extractors::warnings::WarningCategory;
use pdf_oxide::rendering::{render_page_fit, render_page_region, RenderOptions};
use pdf_oxide::PdfDocument;
use serde::{Deserialize, Serialize};

use super::{guarded, Collector, Place, ReadError, BLOCK};

/// The most lines at the top, and at the bottom, that can be running heads.
const EDGE: usize = 3;

/// The longest line that is taken for a running head.
const HEAD: usize = 200;

/// A page that has something only an eye can read.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub(super) struct Unread {
    pub(super) page: u32,
    pub(super) what: What,
    /// The part of the page it is in: the place of its lower left corner, its
    /// width and its height, in points. `None` is the whole page.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) part: Option<(f32, f32, f32, f32)>,
}

/// What [`Unread`] there is to see.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum What {
    /// A page that is a picture, as a scan is.
    Page,
    /// Pictures on a page whose text was read.
    Beside,
    /// Letters of a font that doesn't tell which they are, or damage.
    Letters,
}

/// What to tell a person who has files with such pages.
pub(super) fn warnings<'a>(unread: impl Iterator<Item = &'a Unread> + Clone) -> Vec<String> {
    let all = [
        (
            What::Page,
            "mostly a picture (a scan?), and text in it was not read",
        ),
        (
            What::Beside,
            "with pictures beside the text, and text in these was not read",
        ),
        (
            What::Letters,
            "not read, damaged or in a font that doesn't tell its letters",
        ),
    ];
    let all = all.into_iter().filter_map(|(what, why)| {
        let pages = unread.clone().filter(|own| own.what == what);
        let pages: Vec<u32> = pages.map(|own| own.page).collect();
        (!pages.is_empty()).then(|| format!("{}: {why}", named(&pages)))
    });
    all.collect()
}

fn damaged(e: pdf_oxide::Error) -> ReadError {
    match e {
        pdf_oxide::Error::EncryptedPdf => ReadError::Password,
        other => ReadError::Damaged(other.to_string()),
    }
}

fn open(path: &Path) -> Result<PdfDocument, ReadError> {
    let pdf = PdfDocument::open(path).map_err(damaged)?;
    // Many files are encrypted with an empty password, to forbid printing.
    match pdf.is_encrypted() && !pdf.authenticate(b"").map_err(damaged)? {
        true => Err(ReadError::Password),
        false => Ok(pdf),
    }
}

/// The long side of a drawn page, in pixels. Models take a picture of this
/// size as it is, and shrink larger ones. Letters of 7 points on a page of
/// paper are 14 pixels high in it, which was enough in a test.
const SIDE: u32 = 1568;

/// The most dots per inch: a small picture isn't blown up to the full size.
const DOTS: f32 = 300.0;

/// Draws the pages of one file.
pub(super) struct Painter {
    pdf: Arc<PdfDocument>,
    time: Duration,
}

/// A drawn page.
pub(super) struct Drawn {
    pub(super) jpeg: Vec<u8>,
    pub(super) width: u32,
    pub(super) height: u32,
}

impl Painter {
    /// `time` is the most that opening the file, and drawing a page, may take.
    pub(super) fn of(path: &Path, time: Duration) -> Result<Self, ReadError> {
        let path = path.to_owned();
        let pdf = guarded(time, move || open(&path))?;
        Ok(Self {
            pdf: Arc::new(pdf),
            time,
        })
    }

    pub(super) fn draw(&self, unread: &Unread) -> Result<Drawn, ReadError> {
        let (pdf, part) = (self.pdf.clone(), unread.part);
        let page = (unread.page as usize).saturating_sub(1);
        let image = guarded(self.time, move || {
            let mut options = RenderOptions::default().as_jpeg(85);
            let dots = |side: f32| (SIDE as f32 * 72.0 / side.max(1.0)).min(DOTS);
            let image = match part {
                Some(part) => {
                    options.dpi = (dots(part.2.max(part.3)) as u32).max(1);
                    render_page_region(&pdf, page, part, &options)
                }
                None => {
                    let (left, low, right, top) = pdf.get_page_media_box(page).map_err(damaged)?;
                    let side = (right - left).max(top - low);
                    let side = (side * dots(side) / 72.0).ceil().max(1.0) as u32;
                    render_page_fit(&pdf, page, side, side, &options)
                }
            };
            image.map_err(damaged)
        })?;
        Ok(Drawn {
            width: image.width,
            height: image.height,
            jpeg: image.data,
        })
    }
}

pub(super) fn read(path: &Path, out: &mut Collector) -> Result<Option<String>, ReadError> {
    // Letters without a meaning are left out by default, and a page of them
    // would look empty. See `letters`.
    pdf_oxide::extractors::text::set_preserve_unmapped_glyphs(true);
    let pdf = open(path)?;
    let options = ConversionOptions {
        extract_tables: true,
        expand_ligatures: true,
        ..Default::default()
    };

    let mut pages = Vec::new();
    let mut unread = Vec::new();
    let mut in_part = Vec::new();
    let mut taken = 0;
    let mut has_more = false;
    let count = pdf.page_count().map_err(damaged)?;
    for page in 0..count {
        let number = page as u32 + 1;
        taken += BLOCK;
        match pdf.extract_text_with_options(page, &options) {
            Ok(text) => {
                taken += text.len();
                let told = letters(&text);
                if told == Letters::Some {
                    in_part.push(number);
                }
                if told == Letters::None {
                    unread.push(number);
                } else {
                    pages.push((number, text.replace(UNKNOWN, "")));
                }
            }
            Err(pdf_oxide::Error::EncryptedPdf) => return Err(ReadError::Password),
            Err(_) => unread.push(number),
        }
        if taken > out.left && page + 1 < count {
            has_more = true;
            break;
        }
    }

    drop_running_heads(&mut pages);
    for page in damaged_pages(&pdf, &mut out.warnings) {
        // The library looks ahead, further than was read.
        match pages.iter().find(|(number, _)| *number == page) {
            Some((_, text)) if text.trim().is_empty() => unread.push(page),
            Some(_) => in_part.push(page),
            None => {}
        }
    }
    for list in [&mut unread, &mut in_part] {
        list.sort_unstable();
        list.dedup();
    }
    in_part.retain(|page| !unread.contains(page));
    let mut pictures = Vec::new();
    // What else is on the pages with text, and on how many each of it is.
    let mut beside: Vec<(u32, Vec<Picture>)> = Vec::new();
    let mut times: HashMap<Seen, usize> = HashMap::new();
    for (number, text) in &pages {
        if out.full() {
            break;
        }
        // A scanned page can still have a head or a stamp of real letters.
        if text.trim().len() < 100 && is_picture(&pdf, *number as usize - 1) {
            pictures.push(*number);
        } else {
            let own = pictures_on(&pdf, *number as usize - 1);
            let seen: HashSet<Seen> = own.iter().map(|picture| picture.seen).collect();
            seen.into_iter()
                .for_each(|seen| *times.entry(seen).or_default() += 1);
            beside.extend((!own.is_empty()).then_some((*number, own)));
        }
        out.text(Some(Place::Page(*number)), &without_gaps(text));
    }
    if has_more {
        out.cut();
    }
    // A page that is damaged can have pictures as well, and is shown whole.
    for (pages, what) in [(pictures, What::Page), (unread, What::Letters)] {
        for page in pages {
            if out.unread.iter().all(|own| own.page != page) {
                out.unread.push(Unread {
                    page,
                    what,
                    part: None,
                });
            }
        }
    }
    let whole: HashSet<u32> = out.unread.iter().map(|own| own.page).collect();
    for (number, mut own) in beside {
        // On page after page, it is a logo or a background.
        own.retain(|own| times[&own.seen] <= SAME);
        let page = number as usize - 1;
        if whole.contains(&number) {
            continue;
        }
        if own.iter().map(|own| own.area).sum::<f32>() >= LEAST && !is_read(&pdf, page) {
            out.unread.push(Unread {
                page: number,
                what: What::Beside,
                part: part_with(&own, pdf.get_page_media_box(page).ok()),
            });
        }
    }
    out.unread.sort_unstable_by_key(|own| own.page);
    if !in_part.is_empty() {
        out.warnings.push(format!(
            "{}: not all read, part is damaged or in a font that doesn't tell its letters",
            named(&in_part)
        ));
    }
    Ok(None)
}

/// The part of a page that the pictures `own` are in, with a little around
/// them, where a title or the names of an axis can be. `page` is the lower left
/// corner of the page and its upper right one.
fn part_with(own: &[Picture], page: Option<(f32, f32, f32, f32)>) -> Option<(f32, f32, f32, f32)> {
    const AROUND: f32 = 18.0;
    let page = page?;
    let corners = own.iter().map(|own| {
        let (x, y, width, height) = own.at;
        let (right, top) = (x + width, y + height);
        (x.min(right), y.min(top), x.max(right), y.max(top))
    });
    let all = corners.reduce(|a, b| (a.0.min(b.0), a.1.min(b.1), a.2.max(b.2), a.3.max(b.3)))?;
    let (left, low) = ((all.0 - AROUND).max(page.0), (all.1 - AROUND).max(page.1));
    let right = (all.2 + AROUND).min(page.2);
    let top = (all.3 + AROUND).min(page.3);
    let part = (left, low, right - left, top - low);
    // What is nowhere on the page is looked for on all of it.
    (part.2 > 1.0 && part.3 > 1.0).then_some(part)
}

/// What the library says when text is lost. It has the same category for
/// pictures and links it leaves out, and for tables it doesn't look for.
const LOSSES: &[&str] = &[
    "rest is lost",
    "content is lost",
    "could not be decoded",
    "operators, truncating",
    "text is incomplete",
    "missing from this document's page count",
];

/// The pages of which the library left something out. What it can't tell the
/// page of goes to `warnings`.
fn damaged_pages(pdf: &PdfDocument, warnings: &mut Vec<String>) -> Vec<u32> {
    let mut pages = Vec::new();
    for warning in pdf.take_structured_warnings() {
        let is_font = matches!(
            warning.category,
            WarningCategory::FontLoadFailed | WarningCategory::ResourcesUnresolved
        );
        if !is_font && !LOSSES.iter().any(|loss| warning.message.contains(loss)) {
            continue;
        }
        match warning.page {
            Some(page) => pages.push(page as u32 + 1),
            None => {
                let text = "a part of it is damaged, so some text may be missing".to_owned();
                if !warnings.contains(&text) {
                    warnings.push(text);
                }
            }
        }
    }
    pages
}

/// Whether what a page shows is a picture, or letters drawn as shapes.
fn is_picture(pdf: &PdfDocument, page: usize) -> bool {
    pdf.classify_page(page).is_ok_and(|class| {
        class.kind == PageKind::Scanned
            || class.signals.image_area_ratio >= 0.5
            || class.signals.vector_path_count >= 500
    })
}

/// A picture as its page has it, without what it shows.
struct Picture {
    seen: Seen,
    /// Its place, its width and its height, in points.
    at: (f32, f32, f32, f32),
    /// In square points, of which a page has some 500,000.
    area: f32,
}

/// What tells a picture from others: its width, its height and its bytes.
type Seen = (u32, u32, u64);

/// The most pages one that is there to be read is on.
const SAME: usize = 2;

/// The least area that is more than an icon: 1.4 by 0.7 inches.
const LEAST: f32 = 5_000.0;

fn pictures_on(pdf: &PdfDocument, page: usize) -> Vec<Picture> {
    let own = pdf.page_image_handles(page).unwrap_or_default();
    let own = own.iter().map(|own| Picture {
        seen: (own.width, own.height, own.byte_size_compressed),
        at: (own.bbox.x, own.bbox.y, own.bbox.width, own.bbox.height),
        area: (own.bbox.width * own.bbox.height).abs(),
    });
    own.collect()
}

/// Whether the text of a page is that of its picture: a program for scans lays
/// it over the picture, unseen.
fn is_read(pdf: &PdfDocument, page: usize) -> bool {
    let class = pdf.classify_page(page);
    class.is_ok_and(|class| class.signals.invisible_text_ratio >= 0.5)
}

/// What a letter without a meaning is read as.
const UNKNOWN: char = '\u{FFFD}';

/// How many of a page's letters could be told.
#[derive(Debug, PartialEq)]
enum Letters {
    All,
    Some,
    None,
}

/// A font that doesn't say which letters its shapes are gives characters that
/// stand for none, or signs in place of letters. Of 16,600 real pages none had
/// less than 69% letters and digits, and of the pages in such a font none more
/// than 39%.
fn letters(text: &str) -> Letters {
    let (mut unknown, mut letters, mut signs) = (0usize, 0usize, 0usize);
    let mut last = ' ';
    for c in text.chars().filter(|c| !c.is_whitespace()) {
        let private = matches!(c, '\u{E000}'..='\u{F8FF}' | '\u{F0000}'..='\u{10FFFD}');
        if c == UNKNOWN || c.is_control() || private {
            unknown += 1;
        } else if c.is_alphanumeric() {
            letters += 1;
        } else if c != last {
            // The dots that lead to a page number count once.
            signs += 1;
        }
        last = c;
    }
    let all = unknown + letters + signs;
    if unknown * 2 > all || (all >= 40 && letters * 2 < all) {
        Letters::None
    } else if unknown * 5 > all {
        Letters::Some
    } else {
        Letters::All
    }
}

/// `text` with one empty line where there are more.
fn without_gaps(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut empty = true;
    for line in text.lines().map(str::trim_end) {
        if !(empty && line.is_empty()) {
            out.push_str(line);
            out.push('\n');
        }
        empty = line.is_empty();
    }
    out
}

/// `page 3`, `pages 1-4, 9`.
pub(super) fn named(pages: &[u32]) -> String {
    let mut runs: Vec<(u32, u32)> = Vec::new();
    for &page in pages {
        match runs.last_mut() {
            Some((_, last)) if *last + 1 == page => *last = page,
            _ => runs.push((page, page)),
        }
    }
    let list: Vec<String> = runs
        .iter()
        .map(|&(a, b)| match a == b {
            true => a.to_string(),
            false => format!("{a}-{b}"),
        })
        .collect();
    let word = if pages.len() == 1 { "page" } else { "pages" };
    format!("{word} {}", list.join(", "))
}

/// Remove the lines that return at the edge of at least a third of the pages,
/// and page numbers, so that they don't stand in every passage. The first page
/// with such a line keeps it: nothing the document says is lost.
///
/// Heads that change from chapter to chapter stay. They are on fewer pages,
/// and say what the page is about. So does the line right above a row of
/// numbers: it names the columns of a table that goes on from page to page.
fn drop_running_heads(pages: &mut [(u32, String)]) {
    let mut seen: HashMap<Key, usize> = HashMap::new();
    for (number, text) in pages.iter() {
        let (top, bottom) = edges(text);
        let lines = top
            .iter()
            .map(|l| (true, l))
            .chain(bottom.iter().map(|l| (false, l)));
        let on_page: HashSet<Key> = lines
            .flat_map(|(is_top, (_, line))| keys(line, *number, is_top))
            .collect();
        for key in on_page {
            *seen.entry(key).or_default() += 1;
        }
    }
    let enough = 3.max(pages.len().div_ceil(3));
    let mut met = HashSet::new();
    for (number, text) in pages.iter_mut() {
        let (top, bottom) = edges(text);
        let mut gone = HashSet::new();
        let mut head = None;
        for (is_top, (at, line)) in top
            .iter()
            .map(|l| (true, l))
            .chain(bottom.iter().map(|l| (false, l)))
        {
            let running = keys(line, *number, is_top)
                .into_iter()
                .filter(|key| seen.get(key).is_some_and(|n| *n >= enough))
                .max_by_key(|key| (seen[key], key.is_page));
            let Some(key) = running else {
                continue;
            };
            // A bare page number says nothing even the first time.
            let is_bare = key.is_page && !key.line.contains(char::is_alphanumeric);
            if !met.insert(key) || is_bare {
                gone.insert(*at);
                if is_top && !is_bare {
                    head = Some(*at);
                }
            }
        }
        if let Some(at) = head {
            let next = text.split('\n').enumerate().skip(at + 1);
            let next = next.filter(|(n, line)| !gone.contains(n) && !line.trim().is_empty());
            let next = next
                .map(|(_, line)| line.trim_end())
                .next()
                .unwrap_or_default();
            let line = text.split('\n').nth(at).unwrap_or_default();
            if next.ends_with(|c: char| c.is_ascii_digit() || matches!(c, '%' | ')'))
                && line.split_whitespace().count() > 1
                && !line.contains(|c: char| c.is_ascii_digit())
            {
                gone.remove(&at);
            }
        }
        if !gone.is_empty() {
            let kept: Vec<&str> = text
                .split('\n')
                .enumerate()
                .filter(|(at, _)| !gone.contains(at))
                .map(|(_, line)| line)
                .collect();
            *text = kept.join("\n");
        }
    }
}

type Line<'a> = (usize, &'a str);

/// The first and the last lines of a page that hold text, with their index:
/// one of each for a page of a few lines, up to [`EDGE`] for a full one.
fn edges(text: &str) -> (Vec<Line<'_>>, Vec<Line<'_>>) {
    let mut lines: Vec<Line> = text
        .split('\n')
        .enumerate()
        .filter(|(_, line)| !line.trim().is_empty())
        .collect();
    let edge = lines.len().div_ceil(5).min(EDGE);
    let bottom = lines.split_off((lines.len() - edge).max(edge));
    lines.truncate(edge);
    (lines, bottom)
}

/// What a line has in common with the same line of other pages.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
struct Key {
    is_top: bool,
    /// The line, with nothing in place of its page number.
    line: String,
    is_page: bool,
    /// What the page number is ahead of the page.
    ahead: i64,
    /// Where in the line it stands.
    at: usize,
}

/// The line itself, and for each number in it the line with that number's
/// distance to the page number in its place. `Report 12 | 5` on page 7 and
/// `Report 12 | 6` on page 8 share `Report 12 | ` and -2; `Invoice 114` and
/// `Invoice 98` share nothing, so a number that means something is never taken
/// for a page number. Nor is a year, or a part of a date.
fn keys(line: &str, page: u32, is_top: bool) -> Vec<Key> {
    if line.len() > HEAD {
        return Vec::new();
    }
    let line = super::tidy(line);
    let bytes = line.as_bytes();
    let mut keys = Vec::new();
    let mut at = 0;
    while at < bytes.len() {
        let digits = bytes[at..]
            .iter()
            .take_while(|b| b.is_ascii_digit())
            .count();
        let end = at + digits;
        // In `2026-03-14`, `6.4` or `1,250` a number is a part of another.
        let joined = |sign: Option<&u8>, beyond: Option<&u8>| {
            sign.is_some_and(|b| b"-./,:".contains(b)) && beyond.is_some_and(u8::is_ascii_digit)
        };
        let before = |n: usize| at.checked_sub(n).and_then(|i| bytes.get(i));
        let is_part = joined(before(1), before(2)) || joined(bytes.get(end), bytes.get(end + 1));
        if (1..=5).contains(&digits) && !is_part {
            let number: i64 = line[at..end].parse().unwrap_or(0);
            if !(1900..=2100).contains(&number) {
                keys.push(Key {
                    is_top,
                    line: format!("{}{}", &line[..at], &line[end..]),
                    is_page: true,
                    ahead: number - i64::from(page),
                    at,
                });
            }
        }
        at = end.max(at + 1);
    }
    keys.push(Key {
        is_top,
        line,
        is_page: false,
        ahead: 0,
        at: 0,
    });
    keys
}

#[cfg(test)]
mod tests {
    use super::*;

    fn without_heads(pages: &[&str]) -> Vec<String> {
        let mut pages: Vec<(u32, String)> = pages
            .iter()
            .enumerate()
            .map(|(i, text)| (i as u32 + 1, text.to_string()))
            .collect();
        drop_running_heads(&mut pages);
        pages.into_iter().map(|(_, text)| text).collect()
    }

    /// Lines enough for a page whose edges are two lines each.
    fn body(name: &str) -> String {
        (1..=6).map(|n| format!("{name} line {n}.\n")).collect()
    }

    #[test]
    fn heads_and_page_numbers_go_and_the_first_head_stays() {
        let page = |name: &str, n: u32| {
            let printed = n + 2;
            format!("Port report 2026\n{}{n}\nPage {printed} of 90", body(name))
        };
        let pages = [page("Crane", 1), page("Gate", 2), page("Ship", 3)];
        let pages = without_heads(&pages.each_ref().map(String::as_str));
        assert_eq!(
            pages,
            [
                format!("Port report 2026\n{}Page 3 of 90", body("Crane")),
                body("Gate").trim_end().to_string(),
                body("Ship").trim_end().to_string(),
            ]
        );
    }

    #[test]
    fn what_means_something_stays() {
        for pages in [
            [
                "Invoice 114\nBolts",
                "Invoice 98\nNuts",
                "Invoice 230\nTape",
            ],
            // Neither days nor years are page numbers, though they count up.
            ["2024-01-01\na", "2024-01-02\nb", "2024-01-03\nc"],
            ["2024\na", "2025\nb", "2026\nc"],
            // The same words deep in the page are text, not a head.
            [
                "1a\n2b\n3c\nTotal\n4d\n5e\n6f",
                "a\nb\nc\nTotal\nd\ne\nf",
                "k\nl\nm\nTotal\nn\no\np",
            ],
            // The names of the columns, above their numbers.
            [
                "a\nItem Price\nBolt 1.50\nb\nc\nd",
                "Item Price\nNut 0.80\ne\nf\ng",
                "Item Price\nTape 3.20\nh\ni\nj",
            ],
        ] {
            assert_eq!(without_heads(&pages), pages);
        }
        // A date or an amount that returns is said once.
        let dated = ["2026-03-14\na\nb", "2026-03-14\nc\nd", "2026-03-14\ne\nf"];
        assert_eq!(without_heads(&dated), ["2026-03-14\na\nb", "c\nd", "e\nf"]);
    }

    #[test]
    fn heads_of_a_chapter_stay() {
        let pages: Vec<String> = (0..20)
            .map(|p| format!("Chapter {}\ntext {}", ["A", "B", "C", "D"][p / 5], p * 7))
            .collect();
        let pages: Vec<&str> = pages.iter().map(String::as_str).collect();
        assert_eq!(without_heads(&pages), pages);
    }

    #[test]
    fn a_line_of_many_numbers_is_no_head() {
        assert!(keys(&"1 ".repeat(50_000), 1, true).is_empty());
    }

    #[test]
    fn pages_are_named_in_runs() {
        assert_eq!(named(&[3]), "page 3");
        assert_eq!(named(&[1, 2, 3, 4, 9]), "pages 1-4, 9");
    }

    #[test]
    fn shapes_without_letters_are_noticed() {
        let all = [
            "Fee: 1,250 \u{E001}",
            " \n",
            &"Pumps (18,400) $ 2,150 - 3.5 %\n".repeat(9),
            &"Fees ................................ 7\n".repeat(9),
        ];
        assert!(all.iter().all(|text| letters(text) == Letters::All));
        assert_eq!(
            letters("\u{FFFD}\u{FFFD}\u{FFFD} \u{E001}ab"),
            Letters::None
        );
        assert_eq!(letters("Fees \u{FFFD}\u{FFFD}\u{FFFD}"), Letters::Some);
        // Signs for letters, as a font without names for its shapes gives them.
        let signs =
            "\u{2019}.+435?.!4+?@?- ..-+?\u{2019}3233\u{2019}4-?-?-<3 ! \"\\ #$%& ! \"\\ (%";
        assert_eq!(letters(&signs.repeat(2)), Letters::None);
    }
}
