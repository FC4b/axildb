//! What is read of whole files, with the place of everything they say. The
//! files are in `fixtures/files/`; its `make.py` shows what is in them.

#![cfg(feature = "files")]

use std::io::{Cursor, Read, Write};
use std::path::{Path, PathBuf};

use axildb::files::{read, Content, Document, FileKind, Limits, Place, ReadError};

fn fixture(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/files")
        .join(name)
}

fn doc(name: &str) -> Document {
    read(&fixture(name), &Limits::default()).unwrap()
}

/// Each block on lines of its own: `place: content`, with `#` before a heading
/// and the number before a row.
fn lines(doc: &Document) -> Vec<String> {
    let mut lines = Vec::new();
    for block in &doc.blocks {
        let place = match &block.place {
            Some(Place::Page(n)) => format!("page {n}: "),
            Some(Place::Slide(n)) => format!("slide {n}: "),
            Some(Place::Sheet(name)) => format!("{name}: "),
            Some(Place::Line(n)) => format!("line {n}: "),
            None => String::new(),
        };
        match &block.content {
            Content::Heading { level, text } => {
                lines.push(format!("{place}{} {text}", "#".repeat((*level).into())))
            }
            Content::Text(text) => lines.push(format!("{place}{text}")),
            Content::Table(table) => lines.extend(
                table
                    .rows
                    .iter()
                    .map(|row| format!("{place}{}) {}", row.number, row.cells.join(" | "))),
            ),
        }
    }
    lines
}

const TIDES: [&str; 4] = [
    "page 1: Tide report 2026\n\nSpring tide\n\
     The highest water at Port Elna was 6.4 metres on 21 March.\n\
     The harbour master closed the low quay for two days and\n\
     moved nine boats to the inner basin.\n\n11 of 15",
    "page 2: Repairs of the low quay\n\nWork Firm Cost\nPumps Odile Marine 18,400\n\
     Lamps Brandt 2,150",
    "page 4: 港は毎朝七時に開きます。",
    "page 5: Neap tide\n\
     The lowest water was 0.3 metres on 12 September. Boats of the northwest pier lay dry.",
];

#[test]
fn pdf() {
    let doc = doc("tides.pdf");
    assert_eq!(doc.kind, FileKind::Pdf);
    assert_eq!(lines(&doc), TIDES);
    assert_eq!(
        doc.warnings,
        ["page 3: mostly a picture (a scan?), and text in it was not read"]
    );
}

/// A mark on every page, an icon, and a scan with its text laid over it are no
/// pictures that somebody misses. A map beside the text is one.
#[test]
fn a_picture_beside_text_is_told() {
    let doc = doc("pier-map.pdf");
    let said = "The pier has three berths. The map shows the depth";
    assert!(lines(&doc)[0].contains(said), "{:?}", lines(&doc));
    let scan = "Nobody may swim or fish within fifty metres of the pier.";
    assert!(lines(&doc)[2].contains(scan), "{:?}", lines(&doc));
    assert_eq!(
        doc.warnings,
        ["page 1: with pictures beside the text, and text in these was not read"]
    );
}

#[test]
fn a_pdf_locked_only_against_printing_is_read() {
    assert_eq!(lines(&doc("tides-no-printing.pdf")), TIDES);
}

#[test]
fn a_pdf_with_a_password_says_so() {
    let locked = read(&fixture("tides-locked.pdf"), &Limits::default());
    assert!(matches!(locked, Err(ReadError::Password)));
}

#[test]
fn word() {
    let doc = doc("harbor.docx");
    assert_eq!(doc.kind, FileKind::Document);
    assert_eq!(doc.title.as_deref(), Some("Harbor report"));
    assert_eq!(
        lines(&doc),
        [
            "Confidential draft",
            "Harbor report",
            "# Cranes",
            "Crane seven lifts 41 tons since the repair.",
            "- Open the north gate first.\n- Then call Mirela.",
            "## Fees",
            "1) Berth | Ship | Fee",
            "2) B1 | Aurora | 1,250",
            "3) B2 | Kormoran | 980",
            "Crews of the quays",
            "1) Quay | Shift | Crew",
            "2) North | Early | 4",
            "3)  | Late | 6",
            "# ภาษาไทย",
            "ท่าเรือเปิดเวลาเจ็ดโมงเช้า",
            "Der Hafenmeister heißt Jörg Brandt.",
        ]
    );
    assert!(doc.warnings.is_empty());
}

#[test]
fn powerpoint() {
    let doc = doc("budget.pptx");
    assert_eq!(doc.kind, FileKind::Slides);
    assert_eq!(
        lines(&doc),
        [
            "slide 1: ## Budget 2027",
            "slide 1: - Travel gets 14,000 euros",
            "slide 1: Speaker notes: Mention the train discount.",
            "slide 2: ## 売上",
            "slide 2: 1) 地域 | 金額",
            "slide 2: 2) 大阪 | 3200",
        ]
    );
}

#[test]
fn excel_shows_what_excel_shows() {
    let doc = doc("sales.xlsx");
    assert_eq!(doc.kind, FileKind::Spreadsheet);
    assert_eq!(
        lines(&doc),
        [
            "Sales: 1) Date | City | Units | Price | Share | Paid",
            "Sales: 2) 2026-03-14 | Lyon | 12 | 19.50 | 25% | TRUE",
            "Sales: 3) 2026-03-15 | Osaka | 7 | 1,200.00 | 50% | FALSE",
            "Sales: 4) 2026-03-16 | Łódź | 31 | 4.25 | 25% | TRUE",
            "Staff: 2) Name | Room",
            "Staff: 3) Mirela | 204",
        ]
    );
    let Content::Table(staff) = &doc.blocks[1].content else {
        panic!("a table");
    };
    assert_eq!(staff.first_column, 2);
}

#[test]
fn excel_of_before_2007() {
    assert_eq!(
        lines(&doc("tolls.xls")),
        [
            "Tolls: 3) Gate | Since | Toll",
            "Tolls: 4) Süd | 1999-05-04 | 7.5"
        ]
    );
}

#[test]
fn excel_has_times_as_a_clock_shows_them() {
    let new = [
        "Hours: 1) Shift | Start | Worked | Day",
        "Hours: 2) Early | 8:30 | 7:30 | 2026-03-02 08:30:00",
        "Hours: 3) Late | 14:15 | 8:15 | 2026-03-03 08:30:00",
        "Hours: 4) Week | 9:00 | 26:00 | 2026-03-04 08:30:00",
    ];
    assert_eq!(lines(&doc("hours.xlsx")), new);
    let old = [
        "Hours: 1) Shift | Start | Worked",
        "Hours: 2) Early | 8:30 | 7:30",
        "Hours: 3) Late | 14:15 | 8:15",
        "Hours: 4) Week | 9:00 | 26:00",
    ];
    assert_eq!(lines(&doc("hours.xls")), old);
}

#[test]
fn open_document() {
    let mill = doc("mill.odt");
    assert_eq!(mill.kind, FileKind::Document);
    assert_eq!(mill.title.as_deref(), Some("Mill & weir"));
    assert_eq!(
        lines(&mill),
        [
            "# The mill",
            "Measured in May.",
            "The wheel turns   nine times a minute.",
            "- Oil the axle\n  - every week\n- Clean the grate",
            "1) Part | Age",
            "2) Axle | 12",
        ]
    );

    let weir = doc("weir.ods");
    assert_eq!(weir.kind, FileKind::Spreadsheet);
    assert_eq!(
        lines(&weir),
        [
            "Wasser: 1) Tag | Pegel",
            "Wasser: 2) 2026-05-04 |  |  | 1,75 m",
            "Wasser: 6) gleich",
            "Wasser: 7) gleich",
        ]
    );

    let plan = doc("weir-plan.odp");
    assert_eq!(plan.kind, FileKind::Slides);
    assert_eq!(
        lines(&plan),
        [
            "slide 1: ## Weir plan",
            "slide 1: Raise the gate by 20 cm",
            "slide 1: Speaker notes: Ask Tomas first.",
            "slide 2: ## Kosten",
            "slide 2: 4.100 Euro",
        ]
    );
}

/// The kind of a file with this name and content, and its lines.
fn written(name: &str, content: &[u8]) -> Result<(FileKind, Vec<String>), ReadError> {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join(name);
    std::fs::write(&path, content).unwrap();
    read(&path, &Limits::default()).map(|doc| (doc.kind, lines(&doc)))
}

#[test]
fn text_kinds() {
    let markdown = written("a.MD", b"# Port\n\nOpens at 7.\n").unwrap();
    let expected = ["line 1: # Port", "line 3: Opens at 7."].map(String::from);
    assert_eq!(markdown, (FileKind::Markdown, expected.to_vec()));

    let csv = written("a.csv", b"Name;Fee\nAnna;1,5\n").unwrap();
    let expected = ["1) Name | Fee", "2) Anna | 1,5"].map(String::from);
    assert_eq!(csv, (FileKind::Csv, expected.to_vec()));
}

#[test]
fn a_file_is_read_as_what_it_is() {
    let page = b"<html><body><table><tr><td>Lyon<td>12</table></body></html>";
    let expected = (FileKind::Html, vec!["1) Lyon | 12".to_string()]);
    assert_eq!(written("export.xls", page).unwrap(), expected);

    let expected = (FileKind::Csv, vec!["1) Lyon | 12".to_string()]);
    assert_eq!(written("export.xls", b"Lyon\t12\n").unwrap(), expected);

    // What a PDF begins with, within a text.
    let expected = (FileKind::Csv, vec!["1) say %PDF-1.7 | 12".to_string()]);
    let quoted = b"say %PDF-1.7\t12\n";
    assert_eq!(written("export.xls", quoted).unwrap(), expected);

    let new_as_old = std::fs::read(fixture("sales.xlsx")).unwrap();
    assert_eq!(written("sales.xls", &new_as_old).unwrap().1.len(), 6);
}

#[test]
fn what_cannot_be_read_says_why() {
    let why = |name: &str, content: &[u8]| written(name, content).unwrap_err().to_string();
    assert!(why("a.rtf", b"PK").contains(".rtf"));
    assert!(why("noending", b"x").contains("no ending"));
    assert!(why("a.pdf", b"hello").contains("no PDF in it"));
    assert!(why("a.pdf", b"PK\x03\x04").contains("Office file"));
    assert!(why("a.docx", b"PK\x03\x04 broken").contains("damaged"));
    assert!(why("a.pdf", b"%PDF-1.7\nbroken").contains("damaged"));
    assert!(why("a.txt", b"MZ\x90\0\x03\0\0\0\x04\0").contains("not text"));

    let small = Limits {
        file_bytes: 100,
        ..Limits::default()
    };
    let big = read(&fixture("tides.pdf"), &small);
    assert!(matches!(big, Err(ReadError::TooBig { limit: 100, .. })));
    assert!(matches!(
        read(Path::new("no/such.pdf"), &Limits::default()),
        Err(ReadError::Io(_))
    ));
}

#[test]
fn files_without_text_warn() {
    let dir = tempfile::tempdir().unwrap();
    for content in ["", " \n\n"] {
        let path = dir.path().join("a.txt");
        std::fs::write(&path, content).unwrap();
        let doc = read(&path, &Limits::default()).unwrap();
        assert!(doc.blocks.is_empty());
        assert_eq!(doc.warnings.len(), 1, "{content:?}");
    }
}

/// Whatever the limit, a file is read whole or says that it wasn't.
#[test]
fn a_text_limit_is_never_silent() {
    for name in [
        "tides.pdf",
        "harbor.docx",
        "budget.pptx",
        "sales.xlsx",
        "tolls.xls",
        "mill.odt",
        "weir.ods",
        "weir-plan.odp",
    ] {
        let whole = lines(&doc(name));
        let mut cut = 0;
        for text_bytes in (0..3000).step_by(37) {
            let limits = Limits {
                text_bytes,
                ..Limits::default()
            };
            let doc = read(&fixture(name), &limits).unwrap();
            let says_so = doc.warnings.iter().any(|w| w.contains("too long"));
            assert_eq!(says_so, lines(&doc) != whole, "{name} at {text_bytes}");
            cut += says_so as usize;
        }
        assert!((5..80).contains(&cut), "{name}: {cut}");
    }
}

/// The library reads on over a damaged page and only notes it.
#[test]
fn a_damaged_page_is_never_silent() {
    let whole = lines(&doc("tides.pdf"));
    let good = std::fs::read(fixture("tides.pdf")).unwrap();
    let starts: Vec<usize> = good
        .windows(7)
        .enumerate()
        .filter(|(_, w)| w.starts_with(b"stream") && matches!(w[6], b'\r' | b'\n'))
        .map(|(at, _)| at + 8)
        .collect();
    let mut lost = 0;
    for start in starts {
        let mut bad = good.clone();
        let end = (start + 60).min(bad.len());
        bad[start..end].fill(b'\x07');
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("a.pdf");
        std::fs::write(&path, bad).unwrap();
        let Ok(doc) = read(&path, &Limits::default()) else {
            continue;
        };
        let missing = whole
            .iter()
            .filter(|line| !lines(&doc).contains(line))
            .count();
        if missing > 0 {
            lost += 1;
            let own = "mostly a picture";
            let told = doc.warnings.iter().any(|w| !w.contains(own));
            assert!(told, "at {start}: {missing} missing, {:?}", doc.warnings);
        }
    }
    assert!(lost > 0);
}

/// A table in a table in a table: each is read once, not once for every table
/// around it.
#[test]
fn deep_tables_take_no_longer_than_their_text() {
    let text = "Lorem ipsum dolor sit amet. ".repeat(20_000);
    let paragraph = |text: &str| format!("<w:p><w:r><w:t>{text}</w:t></w:r></w:p>");
    let body = (0..25).fold(paragraph(&text), |inner, _| {
        format!(
            "<w:tbl><w:tr><w:tc>{inner}{}</w:tc></w:tr></w:tbl>",
            paragraph("x")
        )
    });
    let mut bytes = std::fs::read(fixture("harbor.docx")).unwrap();
    let mut from = zip::ZipArchive::new(Cursor::new(&bytes)).unwrap();
    let mut to = zip::ZipWriter::new(Cursor::new(Vec::new()));
    for at in 0..from.len() {
        let mut file = from.by_index(at).unwrap();
        let name = file.name().unwrap().into_owned();
        to.start_file(&name, zip::write::SimpleFileOptions::default())
            .unwrap();
        let mut content = Vec::new();
        file.read_to_end(&mut content).unwrap();
        if name == "word/document.xml" {
            let xml = String::from_utf8(content).unwrap();
            let start = xml.find("<w:body>").unwrap() + "<w:body>".len();
            content = format!("{}{body}</w:body></w:document>", &xml[..start]).into();
        }
        to.write_all(&content).unwrap();
    }
    bytes = to.finish().unwrap().into_inner();

    let begun = std::time::Instant::now();
    let (_, lines) = written("deep.docx", &bytes).unwrap();
    assert!(lines.iter().any(|line| line.contains(text.trim())));
    assert_eq!(lines.iter().filter(|line| line.ends_with('x')).count(), 25);
    let taken = begun.elapsed();
    assert!(taken.as_secs() < 20, "{taken:?}");
}

/// Numbers that look random and are the same in every run.
struct Dice(u64);

impl Dice {
    fn below(&mut self, n: usize) -> usize {
        self.0 = self
            .0
            .wrapping_mul(6364136223846793005)
            .wrapping_add(1442695040888963407);
        ((self.0 >> 33) as usize) % n.max(1)
    }

    /// Change, repeat, cut out or cut off a few parts of `bytes`.
    fn damage(&mut self, bytes: &mut Vec<u8>) {
        for _ in 0..=self.below(8) {
            let at = self.below(bytes.len());
            let end = (at + 1 + self.below(40)).min(bytes.len());
            match self.below(5) {
                0 => bytes.truncate(at.max(1)),
                1 => drop(bytes.drain(at..end)),
                2 => {
                    let part = bytes[at..end].repeat(1 + self.below(20));
                    bytes.splice(at..at, part);
                }
                _ if at < bytes.len() => bytes[at] = self.below(256) as u8,
                _ => {}
            }
        }
    }
}

/// The package in `bytes` with one of its XML files damaged: damage to the zip
/// itself is found by its checksums, before any reader sees it.
fn with_damaged_part(bytes: &[u8], dice: &mut Dice) -> Vec<u8> {
    let mut from = zip::ZipArchive::new(Cursor::new(bytes)).unwrap();
    let texts: Vec<usize> = (0..from.len())
        .filter(|i| {
            let name = from.by_index(*i).unwrap().name().unwrap().to_string();
            [
                "document", "slide1.", "sheet1.", "styles", "shared", "content", "workbook",
            ]
            .iter()
            .any(|part| name.contains(part))
        })
        .collect();
    let chosen = texts[dice.below(texts.len())];
    let mut to = zip::ZipWriter::new(Cursor::new(Vec::new()));
    let stored =
        zip::write::SimpleFileOptions::default().compression_method(zip::CompressionMethod::Stored);
    for i in 0..from.len() {
        let mut file = from.by_index(i).unwrap();
        let mut content = Vec::new();
        file.read_to_end(&mut content).unwrap();
        if i == chosen {
            dice.damage(&mut content);
        }
        to.start_file(file.name().unwrap(), stored).unwrap();
        to.write_all(&content).unwrap();
    }
    to.finish().unwrap().into_inner()
}

/// A damaged file gives what is left of it, or an error, in good time.
/// `AXIL_FUZZ_ROUNDS` runs it for longer.
#[test]
fn damaged_files_never_stop_the_program() {
    let rounds: u64 = std::env::var("AXIL_FUZZ_ROUNDS").map_or(12, |n| n.parse().unwrap());
    let limits = Limits {
        time: std::time::Duration::from_secs(60),
        ..Limits::default()
    };
    let html = b"<html><title>T</title><body><h1>A</h1><p>b &amp; c<ul><li>d</ul><pre> e </pre>\
        <table><caption>f<tr><th colspan=2>g<td>h<tr><td><table><tr><td>i</table></table>";
    let csv = "Name;Fee\n\"An\"\"na\";1,5\n\n\"B\nen\";2\n".as_bytes();
    let own: [(&str, &[u8]); 3] = [("a.html", html), ("a.csv", csv), ("a.md", b"# A\n\n```\nb")];
    let fixtures = [
        "tides.pdf",
        "tides-no-printing.pdf",
        "tides-locked.pdf",
        "tolls.xls",
        "harbor.docx",
        "budget.pptx",
        "sales.xlsx",
        "mill.odt",
        "weir.ods",
        "weir-plan.odp",
    ];
    let dir = tempfile::tempdir().unwrap();
    let whole = |name: &str| std::fs::read(fixture(name)).unwrap();
    let files = own.map(|(name, bytes)| (name, bytes.to_vec()));
    let files = files
        .into_iter()
        .chain(fixtures.map(|name| (name, whole(name))));
    std::thread::scope(|scope| {
        for (name, bytes) in files {
            let path = dir.path().join(name);
            scope.spawn(move || {
                for round in 0..rounds {
                    let mut dice = Dice(round);
                    let damaged = if bytes.starts_with(b"PK") && round % 4 != 0 {
                        with_damaged_part(&bytes, &mut dice)
                    } else {
                        let mut copy = bytes.clone();
                        dice.damage(&mut copy);
                        copy
                    };
                    std::fs::write(&path, damaged).unwrap();
                    match read(&path, &limits) {
                        Err(ReadError::TimedOut(_)) => panic!("{name} round {round} hangs"),
                        Err(e) if e.to_string().contains("reader failed") => {
                            eprintln!("{name} round {round}: {e}");
                            // The libraries' panics are theirs; ours are bugs.
                            assert!(!name.starts_with("a.") && !name.contains(".od"), "{e}");
                        }
                        _ => {}
                    }
                }
            });
        }
    });
}
