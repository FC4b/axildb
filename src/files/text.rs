//! Plain text, Markdown and CSV, in any encoding that is still in use.

use super::{Collector, Place, ReadError, Rows};

/// `bytes` as text: by its byte order mark, as UTF-8 or UTF-16, or in the old
/// encoding its letters look like most.
pub(super) fn decode(bytes: &[u8]) -> Result<String, ReadError> {
    decode_as(bytes, None)
}

/// Like [`decode`], with the encoding the file itself declares, which counts
/// when the bytes don't settle it.
pub(super) fn decode_as(
    bytes: &[u8],
    declared: Option<&'static encoding_rs::Encoding>,
) -> Result<String, ReadError> {
    if let Some((encoding, mark)) = encoding_rs::Encoding::for_bom(bytes) {
        return Ok(encoding
            .decode_without_bom_handling(&bytes[mark..])
            .0
            .into_owned());
    }
    if let Some(encoding) = utf16_without_mark(bytes) {
        return Ok(encoding.decode_without_bom_handling(bytes).0.into_owned());
    }
    // No text in a one-byte encoding or in UTF-8 has a zero in it.
    if bytes.contains(&0) {
        return Err(ReadError::Damaged("it is not text".into()));
    }
    // ISO-2022-JP is all ASCII too, and shifts with escapes.
    if !bytes.contains(&0x1B) {
        if let Ok(text) = std::str::from_utf8(bytes) {
            return Ok(text.to_owned());
        }
    }
    let encoding = declared.unwrap_or_else(|| {
        let mut detector = chardetng::EncodingDetector::new(chardetng::Iso2022JpDetection::Allow);
        detector.feed(bytes, true);
        detector.guess(None, chardetng::Utf8Detection::Allow)
    });
    Ok(encoding.decode_without_bom_handling(bytes).0.into_owned())
}

/// UTF-16 written without a byte order mark: of its spaces, digits and line
/// ends one byte is zero, always the same one of the two. Of other letters it
/// is seldom the other one, as in U+4E00.
fn utf16_without_mark(bytes: &[u8]) -> Option<&'static encoding_rs::Encoding> {
    let head = &bytes[..bytes.len().min(4096) & !1];
    if head.is_empty() || !bytes.len().is_multiple_of(2) || head.chunks(2).any(|c| c == [0, 0]) {
        return None;
    }
    let zeros = |first: usize| {
        let lane = head.iter().skip(first).step_by(2);
        lane.filter(|b| **b == 0).count()
    };
    let (even, odd) = (zeros(0), zeros(1));
    let some = head.len() / 2 / 20 + 1;
    if odd >= some && odd >= even * 4 {
        Some(encoding_rs::UTF_16LE)
    } else if even >= some && even >= odd * 4 {
        Some(encoding_rs::UTF_16BE)
    } else {
        None
    }
}

/// Paragraphs, as empty lines part them.
pub(super) fn plain(text: &str, out: &mut Collector) {
    let mut part = Paragraphs::default();
    for (at, line) in text.lines().enumerate() {
        part.line(at as u32 + 1, line, out);
    }
    part.end(out);
}

/// Like [`plain`], with the `#` headings as headings.
pub(super) fn markdown(text: &str, out: &mut Collector) {
    let mut part = Paragraphs::default();
    // The sign that opened a block of code, where `#` begins a comment.
    let mut fence: Option<String> = None;
    for (at, line) in text.lines().enumerate() {
        let number = at as u32 + 1;
        let start = line.trim_start();
        let mark: String = start
            .chars()
            .take_while(|c| *c == start.chars().next().unwrap_or(' '))
            .collect();
        // Three backticks with more of them in the line are code within it.
        let is_fence = mark.len() >= 3
            && (mark.starts_with('~')
                || (mark.starts_with('`') && !start[mark.len()..].contains('`')));
        match &fence {
            Some(open) => {
                part.keep(number, line);
                if mark.starts_with(open.as_str()) && start.trim_end() == mark {
                    fence = None;
                }
                continue;
            }
            None if is_fence => {
                fence = Some(mark);
                part.keep(number, line);
                continue;
            }
            None => {}
        }
        let level = mark.len();
        let after = &start[if mark.starts_with('#') { level } else { 0 }..];
        if mark.starts_with('#')
            && level <= 6
            && (after.is_empty() || after.starts_with([' ', '\t']))
        {
            part.end(out);
            // Signs at the end close the heading only behind a space: `# C#`.
            let text = after.trim();
            let open = text.trim_end_matches('#');
            let is_closed = open.is_empty() || open.ends_with([' ', '\t']);
            let text = if is_closed { open.trim_end() } else { text };
            out.heading(Some(Place::Line(number)), level as u8, text);
        } else {
            part.line(number, line, out);
        }
    }
    part.end(out);
}

/// Gathers the lines of a paragraph.
#[derive(Default)]
struct Paragraphs {
    text: String,
    first: u32,
}

impl Paragraphs {
    fn line(&mut self, number: u32, line: &str, out: &mut Collector) {
        match line.trim().is_empty() {
            true => self.end(out),
            false => self.keep(number, line),
        }
    }

    fn keep(&mut self, number: u32, line: &str) {
        if self.text.is_empty() {
            self.first = number;
        } else {
            self.text.push('\n');
        }
        self.text.push_str(line.trim_end());
    }

    fn end(&mut self, out: &mut Collector) {
        out.text(Some(Place::Line(self.first)), &self.text);
        self.text.clear();
    }
}

/// Rows of values, parted by whatever sign this file uses.
pub(super) fn csv(text: &str, out: &mut Collector) {
    let mut values = Values::new(text, separator(text));
    let mut rows = Rows::new();
    // A value can go over several lines, so a gap between the numbers of two
    // rows doesn't mean that an empty one is between them.
    let mut is_apart = false;
    while let Some(line) = values.next_row() {
        is_apart |= values.is_apart;
        let before = rows.len();
        let goes_on = out.row(&mut rows, line, (1..).zip(&mut values));
        match rows.get_mut(before) {
            Some((_, own, _)) => *own = std::mem::take(&mut is_apart),
            // It had nothing in it.
            None => is_apart = true,
        }
        if !goes_on {
            break;
        }
    }
    out.table(None, rows, Vec::new());
}

/// The values of a CSV text, one after the other: a row can have as many of
/// them as the text has bytes. As an iterator, those of the row begun last.
struct Values<'a> {
    reader: csv_core::Reader,
    left: &'a [u8],
    /// The line `left` begins in, and the byte before it.
    line: u32,
    last: u8,
    in_row: bool,
    /// Whether there are empty lines above the row begun last.
    is_apart: bool,
}

impl<'a> Values<'a> {
    fn new(text: &'a str, separator: u8) -> Self {
        Self {
            reader: csv_core::ReaderBuilder::new().delimiter(separator).build(),
            left: text.as_bytes(),
            line: 1,
            last: 0,
            in_row: false,
            is_apart: false,
        }
    }

    /// Begin the next row that isn't empty, and give the line it begins in.
    fn next_row(&mut self) -> Option<u32> {
        while self.in_row {
            self.next();
        }
        let ends = self.left.iter();
        let ends = ends.take_while(|b| matches!(b, b'\r' | b'\n')).count();
        let line = self.line;
        self.pass(ends);
        self.is_apart = self.line > line;
        self.in_row = !self.left.is_empty();
        self.in_row.then_some(self.line)
    }

    fn pass(&mut self, bytes: usize) {
        let (passed, left) = self.left.split_at(bytes);
        for byte in passed {
            // `\r\n` is one end, `\r` alone too.
            if *byte == b'\r' || (*byte == b'\n' && self.last != b'\r') {
                self.line = self.line.saturating_add(1);
            }
            self.last = *byte;
        }
        self.left = left;
    }
}

impl Iterator for Values<'_> {
    type Item = String;

    fn next(&mut self) -> Option<String> {
        use csv_core::ReadFieldResult::{End, Field, InputEmpty, OutputFull};
        let mut value = Vec::new();
        let mut part = [0; 1024];
        while self.in_row {
            // At the end of the text, an empty input ends the last value.
            let (result, read, written) = self.reader.read_field(self.left, &mut part);
            self.pass(read);
            value.extend_from_slice(&part[..written]);
            match result {
                InputEmpty | OutputFull => {}
                Field { record_end } => {
                    self.in_row = !record_end;
                    return Some(String::from_utf8_lossy(&value).into_owned());
                }
                End => self.in_row = false,
            }
        }
        None
    }
}

/// The sign that cuts the first rows into the same number of values most
/// often. Between equals the comma comes last: with a decimal comma,
/// `1,5;2,5` can be cut at both.
fn separator(text: &str) -> u8 {
    let mut end = text.len().min(1 << 20);
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    let mut best = (0, b',');
    for sign in [b'\t', b';', b'|', b','] {
        let mut lengths = std::collections::HashMap::new();
        let mut values = Values::new(&text[..end], sign);
        for _ in 0..50 {
            if values.next_row().is_none() {
                break;
            }
            *lengths.entry(values.by_ref().count()).or_insert(0usize) += 1;
        }
        lengths.remove(&1);
        let agree = lengths.into_values().max().unwrap_or(0);
        if agree > best.0 {
            best = (agree, sign);
        }
    }
    best.1
}

#[cfg(test)]
mod tests {
    use super::super::{Block, Content, Limits, Table};
    use super::*;

    fn blocks(read: impl Fn(&str, &mut Collector), text: &str) -> Vec<Block> {
        let mut out = Collector::new(&Limits::default());
        read(text, &mut out);
        assert!(out.warnings.is_empty());
        out.blocks
    }

    fn table(text: &str) -> Table {
        match blocks(csv, text).remove(0).content {
            Content::Table(table) => table,
            other => panic!("not a table: {other:?}"),
        }
    }

    #[test]
    fn old_encodings_are_recognized() {
        let long = |text: &str| format!("{text} ").repeat(4);
        for (encoding, text) in [
            (
                encoding_rs::WINDOWS_874,
                long("ท่าเรือเปิดเวลาเจ็ดโมงเช้าทุกวันยกเว้นวันอาทิตย์"),
            ),
            (
                encoding_rs::SHIFT_JIS,
                long("港は毎朝七時に開きます。クレーンは四十一トンです。"),
            ),
            (
                encoding_rs::GBK,
                long("港口每天早上七点开放，起重机可以吊起四十一吨。"),
            ),
            (
                encoding_rs::WINDOWS_1251,
                long("Порт открывается каждый день в семь часов утра."),
            ),
            (
                encoding_rs::WINDOWS_1252,
                long("Der Hafenmeister heißt Jörg, das Büro öffnet um sieben."),
            ),
        ] {
            let (bytes, _, lossy) = encoding.encode(&text);
            assert!(!lossy, "{} can't write the sample", encoding.name());
            assert_eq!(decode(&bytes).unwrap(), text, "{}", encoding.name());
        }
    }

    #[test]
    fn utf16_is_read_with_and_without_a_mark() {
        let text = "Crane 7\r\nท่าเรือ 41";
        let little: Vec<u8> = text.encode_utf16().flat_map(u16::to_le_bytes).collect();
        let big: Vec<u8> = text.encode_utf16().flat_map(u16::to_be_bytes).collect();
        assert_eq!(decode(&little).unwrap(), text);
        assert_eq!(decode(&big).unwrap(), text);
        assert_eq!(
            decode(&[&[0xFF, 0xFE], &little[..]].concat()).unwrap(),
            text
        );
        let mixed = "Crane 7 at 第一埠頭\u{3000}\r\n";
        let little: Vec<u8> = mixed.encode_utf16().flat_map(u16::to_le_bytes).collect();
        let big: Vec<u8> = mixed.encode_utf16().flat_map(u16::to_be_bytes).collect();
        assert_eq!(decode(&little).unwrap(), mixed);
        assert_eq!(decode(&big).unwrap(), mixed);
        assert_eq!(decode("\u{FEFF}Fee".as_bytes()).unwrap(), "Fee");
    }

    #[test]
    fn japanese_mail_is_read() {
        let bytes = b"\x1b$B9A\x1b(B 7\r\n\x1b$B9A$OKhD+\x1b(B";
        assert_eq!(decode(bytes).unwrap(), "港 7\r\n港は毎朝");
        assert_eq!(decode(b"\x1b[1mbold\x1b[0m").unwrap(), "\x1b[1mbold\x1b[0m");
    }

    #[test]
    fn a_program_is_not_text() {
        assert!(decode(b"MZ\x90\0\x03\0\0\0\x04\0\0\0\xFF\xFF\0\0").is_err());
    }

    #[test]
    fn paragraphs_know_their_line() {
        let found = blocks(plain, "\nOne\ntwo\n\n\nThree\r\n");
        let text = |line, text: &str| Block {
            place: Some(Place::Line(line)),
            content: Content::Text(text.into()),
        };
        assert_eq!(found, [text(2, "One\ntwo"), text(6, "Three")]);
    }

    #[test]
    fn markdown_headings_are_not_looked_for_in_code() {
        let text = "Intro\n# Port ##\nText\n#hashtag\n```sh\n# comment\n\n```\n### Fees\n#######";
        let found = blocks(markdown, text);
        let heading = |line, level, text: &str| Block {
            place: Some(Place::Line(line)),
            content: Content::Heading {
                level,
                text: text.into(),
            },
        };
        assert_eq!(found[1], heading(2, 1, "Port"));
        assert_eq!(
            found[2].content,
            Content::Text("Text\n#hashtag\n```sh\n# comment\n\n```".into())
        );
        assert_eq!(found[3], heading(9, 3, "Fees"));
        assert_eq!(found.len(), 5);
    }

    #[test]
    fn backticks_within_a_line_open_no_block() {
        let found = blocks(markdown, "```a`b``` is code.\n\n# Next\n~~~a`b\n# c\n~~~");
        assert!(matches!(&found[1].content, Content::Heading { text, .. } if text == "Next"));
        assert_eq!(found[2].content, Content::Text("~~~a`b\n# c\n~~~".into()));
    }

    #[test]
    fn a_heading_may_end_with_its_sign() {
        for (line, text) in [("# C#", "C#"), ("# C # ##", "C #"), ("## a\t#", "a")] {
            let found = blocks(markdown, line);
            assert!(matches!(&found[0].content, Content::Heading { text: t, .. } if t == text));
        }
    }

    #[test]
    fn the_separator_is_found() {
        for (text, sign) in [
            ("a,b\n1,2\n", b','),
            ("Name;Betrag\nAnna;1,5\nBen;2,5\n", b';'),
            ("1,5;2,5\n3,5;4,5\n", b';'),
            ("a\tb, c\n1\t2\n", b'\t'),
            ("a|b\n1|2\n", b'|'),
            ("just words\nand more\n", b','),
        ] {
            assert_eq!(separator(text) as char, sign as char, "{text}");
        }
    }

    #[test]
    fn rows_know_their_line() {
        let table = table("City,Note\nLyon,\"two\nlines\"\n\nOsaka,\"a \"\"b\"\"\"\n");
        let rows: Vec<(u32, &[String])> = table
            .rows
            .iter()
            .map(|r| (r.number, &r.cells[..]))
            .collect();
        assert_eq!(rows[0].0, 1);
        assert_eq!(rows[1], (2, &["Lyon".to_string(), "two lines".into()][..]));
        assert_eq!(rows[2], (5, &["Osaka".to_string(), "a \"b\"".into()][..]));
    }

    #[test]
    fn every_kind_of_line_end_ends_a_row() {
        for end in ["\n", "\r\n", "\r"] {
            for last in ["", end] {
                let text = format!("a,b,{end}{end}\"c\",{},e{last}", "d".repeat(3000));
                let table = table(&text);
                assert_eq!(table.rows.len(), 2, "{text:?}");
                assert_eq!(table.rows[0].cells, ["a", "b"]);
                assert_eq!(table.rows[1].cells[1].len(), 3000);
                assert_eq!(table.rows[1].cells[2], "e");
                assert_eq!(table.rows[1].number, 3);
            }
        }
        assert_eq!(table("a,\"open\nb,c").rows[0].cells, ["a", "open b,c"]);
    }

    #[test]
    fn a_row_of_nothing_but_commas_is_no_table() {
        let mut out = Collector::new(&Limits::default());
        csv(&format!("{}\n,x", ",".repeat(10_000_000)), &mut out);
        assert_eq!((out.blocks.len(), out.warnings.len()), (1, 0));
        let far = format!("a{}b", ",".repeat(20_000));
        csv(&far, &mut out);
        assert_eq!(out.warnings, ["cells after column 16384 were left out"]);
    }
}
