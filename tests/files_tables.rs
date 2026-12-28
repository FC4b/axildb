//! Calculating with tables: each result here was worked out by hand.

#![cfg(feature = "files")]

use std::path::{Path, PathBuf};

use axildb::files::{calculate, describe, Calculated, Calculation, ColumnInfo, Description};
use serde_json::{json, Value};

struct Files(tempfile::TempDir);

impl Files {
    fn new() -> Self {
        Self(tempfile::tempdir().unwrap())
    }

    fn write(&self, name: &str, text: &str) -> PathBuf {
        let path = self.0.path().join(name);
        std::fs::write(&path, text).unwrap();
        path
    }
}

fn fixture(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/files")
        .join(name)
}

/// A calculation as `sum=Units; where=City = Lyon; by=City`.
fn what(written: &str) -> Calculation {
    let mut what = Calculation {
        limit: 100,
        ..Calculation::default()
    };
    for part in written.split(';').filter(|part| !part.trim().is_empty()) {
        let (name, value) = part.split_once('=').unwrap();
        let value = value.trim().to_string();
        match name.trim() {
            "sum" => what.sum.push(value),
            "average" => what.average.push(value),
            "min" => what.min.push(value),
            "max" => what.max.push(value),
            "by" => what.by.push(value),
            "where" => what.filter.push(value),
            "sheet" => what.sheet = Some(value),
            "header" => what.header = value.parse().ok(),
            "fill" => what.fill.push(value),
            "limit" => what.limit = value.parse().unwrap(),
            other => panic!("{other}"),
        }
    }
    what
}

fn run(files: &[PathBuf], written: &str) -> Calculated {
    calculate(files, &what(written)).unwrap_or_else(|e| panic!("{written}: {e}"))
}

fn fails(files: &[PathBuf], written: &str) -> String {
    calculate(files, &what(written)).unwrap_err().to_string()
}

fn one(file: &Path) -> Description {
    let mut found = describe(&[file.to_owned()], &Calculation::default()).unwrap();
    assert_eq!(found.len(), 1, "{found:?}");
    found.remove(0)
}

fn column<'a>(table: &'a Description, name: &str) -> &'a ColumnInfo {
    let found = table.columns.iter().find(|column| column.name == name);
    found.unwrap_or_else(|| panic!("{name} in {table:?}"))
}

/// `[group, rows, value...]` for each result.
fn values(done: &Calculated) -> Value {
    let rows = done.results.iter().map(|result| {
        let mut row: Vec<Value> = result.by.values().cloned().collect();
        row.push(json!(result.rows));
        for of in [&result.sum, &result.average, &result.min, &result.max] {
            row.extend(of.values().cloned());
        }
        Value::Array(row)
    });
    rows.collect()
}

fn has(notes: &[String], part: &str) -> bool {
    notes.iter().any(|note| note.contains(part))
}

const SALES: &str = "\
Date,City,Unit price (EUR),Units,Note
2025-01-14,Lyon,10.50,12,
2025-01-20,Osaka,8,7,late
2025-02-03,lyon,9.25,n/a,
2025-02-03,Łódź,11,31,
2025-03-01,Osaka,,5,late
2024-12-30,Lyon,10,100,
";

#[test]
fn every_operation_gives_what_a_person_gets() {
    let files = Files::new();
    let sales = [files.write("sales.csv", SALES)];
    let all = run(&sales, "sum=Units; average=Units; min=Units; max=Units");
    // 12 + 7 + 31 + 5 + 100, of five numbers.
    assert_eq!(values(&all), json!([[6, 155, 31, 5, 100]]));
    assert_eq!(all.from[0].rows, "2-7");
    assert!(has(&all.notes, "no number: row 4 (\"n/a\")"), "{all:?}");

    let price = run(&sales, "average=Unit price (EUR); min=Date; max=Date");
    // (10.5 + 8 + 9.25 + 11 + 10) / 5
    assert_eq!(
        values(&price),
        json!([[6, 9.75, "2024-12-30", "2025-03-01"]])
    );
    assert!(has(&price.notes, "1 empty cell not counted"), "{price:?}");

    // The largest first; the same name in another case is the same.
    let cities = run(&sales, "sum=units; by=City");
    assert_eq!(
        values(&cities),
        json!([["Lyon", 3, 112], ["Łódź", 1, 31], ["Osaka", 2, 12]])
    );
    // Months in their order.
    let months = run(&sales, "sum=Units; by=Date:month");
    assert_eq!(
        values(&months),
        json!([
            ["2024-12", 1, 100],
            ["2025-01", 2, 19],
            ["2025-02", 2, 31],
            ["2025-03", 1, 5]
        ])
    );
    let years = run(&sales, "by=Date:year");
    assert_eq!(values(&years), json!([["2024", 1], ["2025", 5]]));
    let two = run(&sales, "sum=Units; by=Date:year; by=City; limit=2");
    assert_eq!(two.groups, Some(4));
    assert_eq!(two.results.len(), 2);
}

#[test]
fn conditions_choose_the_rows() {
    let files = Files::new();
    let sales = [files.write("sales.csv", SALES)];
    for (condition, rows) in [
        ("City = LYON", "2, 4, 7"),
        ("City != Lyon", "3, 5-6"),
        ("City contains o", "2-4, 6-7"),
        ("Unit price (EUR) >= 10", "2, 5, 7"),
        ("\"Unit price (EUR)\" < 9.25", "3"),
        ("C = 9.25", "4"),
        ("unit_price_eur <= 8", "3"),
        ("Date = 2025", "2-6"),
        ("Date = 2025-02", "4-5"),
        ("Date > 2025-01", "4-6"),
        ("Date <= 2025-01-20", "2-3, 7"),
        ("Date >= 20/01/2025", "3-6"),
        ("Note = late", "3, 6"),
        ("Note = 'late'", "3, 6"),
        ("Note =", "2, 4-5, 7"),
        ("Note != late", "2, 4-5, 7"),
        ("Unit price (EUR) =", "6"),
        ("Date = 2025 AND City = Osaka and Units > 5", "3"),
    ] {
        let found = run(&sales, &format!("where={condition}"));
        assert_eq!(found.from[0].rows, rows, "{condition}");
    }
    // Text has no place in an order.
    let found = run(&sales, "where=Units > 6");
    assert_eq!(found.from[0].rows, "2-3, 5, 7");
    assert!(has(&found.notes, "can't be compared"), "{found:?}");

    let rows = run(&sales, "where=City = Osaka; limit=1");
    assert_eq!((rows.rows, rows.matching.len()), (2, 1));
    assert_eq!(rows.matching[0].source, "sales.csv, line 3");
    assert_eq!(
        rows.matching[0].text,
        "Date: 2025-01-20 | City: Osaka | Unit price (EUR): 8 | Units: 7 | Note: late"
    );

    // Nothing found says what there is.
    let none = run(&sales, "sum=Units; where=City = Berlin; where=Units > 1");
    assert_eq!((none.rows, none.results.len()), (0, 0));
    assert!(has(&none.notes, "Lyon, Osaka"), "{none:?}");
    let none = run(&sales, "where=Date > 2030");
    assert!(
        has(&none.notes, "from 2024-12-30 to 2025-03-01"),
        "{none:?}"
    );

    let why = fails(&sales, "sum=Total; where=City = Lyon");
    assert!(
        why.contains("\"Total\"") && why.contains("Unit price (EUR), Units"),
        "{why}"
    );
    assert!(fails(&sales, "where=Citty = Lyon").contains("\"Citty\""));
    assert!(fails(&sales, "where=Lyon").contains("no condition"));
    assert!(fails(&sales, "by=Date:week").contains("Date:week"));
}

#[test]
fn a_value_may_have_and_in_it() {
    let files = Files::new();
    let staff = "Dept,Pay\nResearch and Development,5\nSales,7\n";
    let staff = [files.write("staff.csv", staff)];
    let found = run(
        &staff,
        "sum=Pay; where=Dept = Research and Development AND Pay > 1",
    );
    assert_eq!(values(&found), json!([[1, 5]]));
}

#[test]
fn numbers_are_read_as_their_country_writes_them() {
    let files = Files::new();
    let powers = "Was;Menge\na;1,23E+08\nb;2,5E-04\nc;0,5\n";
    let found = run(&[files.write("powers.csv", powers)], "max=Menge; min=Menge");
    assert_eq!(values(&found), json!([[3, 0.00025, 123000000]]));
    // A cell that is no number raises no question about its decimals.
    let odd = "Item,Units\nA,10\nB,20\nC,\"1,234 pending\"\n";
    let found = run(&[files.write("odd.csv", odd)], "sum=Units");
    assert_eq!(values(&found), json!([[3, 30]]));
    assert!(!has(&found.notes, "nothing tells"), "{found:?}");
    let german = "Ort;Umsatz;Anteil;Datum\n\
                  Kiel;1.234,50 €;12,5 %;03.04.2025\n\
                  Bonn;2.000;7,5 %;14.04.2025\n\
                  Jena;(100,25) €;80 %;01.05.2025\n";
    let german = [files.write("umsatz.csv", german)];
    let found = run(
        &german,
        "sum=Umsatz; average=Anteil; max=Datum; where=Datum <= 2025-12",
    );
    // 1234.5 + 2000 - 100.25, and 100 / 3.
    assert_eq!(
        values(&found),
        json!([[3, 3134.25, 33.3333333333333, "2025-05-01"]])
    );
    assert_eq!(found.units["Umsatz"], "€");
    assert_eq!(found.units["Anteil"], "%");
    let april = run(&german, "sum=Umsatz; where=Datum = 2025-04");
    assert_eq!(values(&april), json!([[2, 3234.5]]));

    let american = "Day,Paid\n4/3/2025,\"$1,234.50\"\n4/14/2025,-$34.50\n";
    let american = [files.write("paid.csv", american)];
    let found = run(&american, "sum=Paid; min=Day");
    assert_eq!(values(&found), json!([[2, 1200, "2025-04-03"]]));

    // Where nothing tells, it is said how it was read.
    let unsure = "Day,Paid\n4/3/2025,\"1,234\"\n5/3/2025,\"2,000\"\n";
    let unsure = [files.write("unsure.csv", unsure)];
    let found = run(&unsure, "sum=Paid; min=Day");
    assert_eq!(values(&found), json!([[2, 3234, "2025-03-04"]]));
    assert!(
        has(&found.notes, "1,234") && has(&found.notes, "4/3/2025"),
        "{found:?}"
    );
    assert!(run(&unsure, "by=Day").notes.len() == 1);

    let thai = "เมือง,ยอดขาย\nเชียงใหม่,\"๑,๒๓๔.๕\"\nกรุงเทพ,๑๐\nรวม,\"๑,๒๔๔.๕\"\n";
    let found = run(&[files.write("thai.csv", thai)], "sum=ยอดขาย");
    assert_eq!(values(&found), json!([[2, 1244.5]]));
}

#[test]
fn small_errors_do_not_add_up() {
    let files = Files::new();
    let rows: String = (0..1000).map(|_| "0.1\n").collect();
    let found = run(
        &[files.write("a.csv", &format!("Fee\n{rows}"))],
        "sum=Fee; average=Fee",
    );
    assert_eq!(values(&found), json!([[1000, 100, 0.1]]));
    let found = run(&[files.write("b.csv", "Fee\n0.1\n0.2\n")], "sum=Fee");
    assert_eq!(values(&found), json!([[2, 0.3]]));
    let found = run(
        &[files.write("c.csv", "N\n1e+16\n1\n-1e+16\n")],
        "sum=N; average=N",
    );
    assert_eq!(values(&found), json!([[3, 1, 0.333333333333333]]));
}

#[test]
fn a_line_end_in_a_cell_parts_no_table() {
    let files = Files::new();
    let broken = "\"City\nName\",Units,Note\nLyon,10,\"a\n\nb\"\nOsaka,n/a,pending\nKiel,5,\n";
    let broken = [files.write("broken.csv", broken)];
    let found = run(&broken, "sum=Units");
    assert_eq!(values(&found), json!([[3, 15]]));
    assert_eq!(found.from[0].rows, "3, 6-7");
    // A firm called Total, with a remark of two lines.
    let firms = "Firm,Litres,Note\nShell,10,x\nTotal,70,\"a\nb\"\nAral,20,x\n";
    let found = run(&[files.write("firms.csv", firms)], "sum=Litres");
    assert_eq!(values(&found), json!([[3, 100]]));
}

#[test]
fn an_empty_row_can_be_anywhere() {
    let files = Files::new();
    for (name, text, units) in [
        (
            "below.csv",
            "City,Units\n\nKiel,3\nLund,4\n",
            json!([[2, 7]]),
        ),
        (
            "title.csv",
            "Boats of 2025,\n,\nCity,Units\n,\nKiel,3\n\nLund,4\n",
            json!([[2, 7]]),
        ),
        // Two tables, both with the names of their columns.
        (
            "two.csv",
            "City,Units\nKiel,3\n\nCity,Units\n\nLund,4\n",
            json!([[2, 7]]),
        ),
        // A total after an empty row, and what is no total.
        (
            "total.csv",
            "City,Units\nKiel,3\nLund,4\n\nTotal,7\n",
            json!([[2, 7]]),
        ),
        // A title of two lines above it.
        (
            "titles.csv",
            "Boats of 2025\nSource: harbour\n\nCity,Units\nKiel,3\nLund,4\n",
            json!([[2, 7]]),
        ),
        // The second one has a line above it that belongs to it.
        (
            "rates.csv",
            "Rate:,1.15\n\nCity,Units\nKiel,3\nLund,4\n\nRate:,1.25\n\n\
             City,Units\nNice,5\nBari,6\n",
            json!([[4, 18]]),
        ),
        // And here a title.
        (
            "named.csv",
            "North\n\nCity,Units\nKiel,3\nLund,4\n\nSouth\n\n\
             City,Units\nNice,5\nBari,6\n",
            json!([[4, 18]]),
        ),
        // A line below the others, or between them, is none of them.
        (
            "below.csv",
            "City,Units\nKiel,3\nLund,4\n\nRate:,1.15\n\nPrices without tax\n",
            json!([[2, 7]]),
        ),
        (
            "between.csv",
            "City,Units\nKiel,3\n\nRate:,1.15\n\nNorth\n\nLund,4\n\nRate:,1.25\nNice,5\n",
            json!([[3, 12]]),
        ),
        (
            "lines.csv",
            "City,Units\nKiel:,3\nLund:,4\n\nNice:,5\n",
            json!([[3, 12]]),
        ),
        // Only what stands apart is a remark.
        (
            "first.csv",
            "City,Units\n\nItem A:,3\nItem B:,4\nOther,5\n",
            json!([[3, 12]]),
        ),
        (
            "after.csv",
            "City,Units\nKiel,3\n\nLund,4\nRate:,1.15\n",
            json!([[3, 8.15]]),
        ),
        // `2000` is no name, though it could be a year.
        (
            "groups.csv",
            "City,Units\nKiel,3\nBonn,5\n\nLund,2000\nNice,15\n",
            json!([[4, 2023]]),
        ),
    ] {
        let found = run(&[files.write(name, text)], "sum=Units");
        assert_eq!(values(&found), units, "{name}: {found:?}");
        assert!(!has(&found.notes, "no number"), "{name}: {found:?}");
        let is_doubtful = has(&found.notes, "could be the names of another table");
        assert_eq!(is_doubtful, name == "groups.csv", "{found:?}");
    }
    let years = "Financial Summary\n\nMetric,2023,2024\nSales,10,20\nCosts,5,6\n";
    let years = files.write("years.csv", years);
    assert_eq!(values(&run(&[years], "sum=2023")), json!([[2, 15]]));
    let offices = "Office Locations\n\nCity,Country\nLyon,France\nOsaka,Japan\n";
    let table = one(&files.write("offices.csv", offices));
    assert_eq!((table.header, table.count), (Some(3), 2));
    let offices = "Company Directory\n\nEurope Offices\n\nCity,Country\nLyon,France\nOsaka,Japan\n";
    let table = one(&files.write("offices.csv", offices));
    assert_eq!((table.header, table.count), (Some(5), 2));
    let list = one(&files.write("list.csv", "City\n\nKiel\nLund\n"));
    assert_eq!((list.header, list.count), (Some(1), 2));
    // No part of a list goes without a word.
    for (list, header, count) in [
        ("City\nKiel\nLund\n\nNice\nBari\n", Some(1), 4),
        ("City\nKiel\n\nLund\n\nNice\n", Some(1), 3),
        ("Made:,today\n\nCity\nKiel\nLund\n", Some(3), 2),
        ("City\nKiel\nLund\n\nSource:,harbour\n", Some(1), 2),
        ("2025-03-01\n\nCity\nKiel\n\nNice\nBari\n", Some(3), 3),
        ("2025-03-01\nCity\nKiel\n\nNice\nBari\n", Some(2), 3),
        (
            "2025-03-01\n\nCity\nKiel\nLund\n\nSource:,harbour\n",
            Some(3),
            2,
        ),
        ("City\nKiel\nLund\n\n2025-03-01\n", Some(1), 3),
        ("Day\n2025-03-01\n2025-03-02\n\n2025-03-05\n", Some(1), 3),
    ] {
        let found = one(&files.write("list.csv", list));
        assert_eq!((found.header, found.count), (header, count), "{list}");
    }
    let list = "City\nKiel\nLund\nNice\n\nBoat,Units\nAda,3\n";
    let found = run(&[files.write("list.csv", list)], "sum=Units");
    let note = "rows 1, 2, 3, 4 left out: above the names";
    assert!(has(&found.notes, note), "{found:?}");
    let titled = files.write("titled.csv", "Boats of 2025\n\nKiel,3\nLund,4\n");
    let found = run(&[titled], "sum=B");
    assert_eq!(values(&found), json!([[2, 7]]), "{found:?}");
    // Right below the others it can be one, or not.
    let near = "City,Units\nKiel,3\nLund,4\nRate:,1.15\n";
    let found = run(&[files.write("near.csv", near)], "sum=Units");
    assert_eq!(values(&found), json!([[3, 8.15]]));
    assert!(has(&found.notes, "row 4 counted"), "{found:?}");
    let total = "City,Units\nKiel,3\nLund,4\n\nTotal:,9\n";
    let found = run(&[files.write("total.csv", total)], "sum=Units");
    assert_eq!(values(&found), json!([[2, 7]]));
    assert!(has(&found.notes, "called a total, but not"), "{found:?}");
}

#[test]
fn one_wide_row_costs_no_more_than_it_has() {
    let files = Files::new();
    let wide = ",".repeat(16_383);
    let rows = "7\n".repeat(200_000);
    let wide = files.write("wide.csv", &format!("Units{wide}Far\n{rows}"));
    let begun = std::time::Instant::now();
    let found = run(&[wide], "sum=Units");
    assert_eq!(values(&found), json!([[200_000, 1_400_000]]));
    assert!(begun.elapsed().as_secs() < 60, "{:?}", begun.elapsed());

    // Nor many lines of the same kind.
    let lines = "Boats:,1\n".repeat(200_000);
    let begun = std::time::Instant::now();
    let found = run(&[files.write("lines.csv", &lines)], "sum=B");
    assert_eq!(values(&found), json!([[200_000, 200_000]]));
    assert!(begun.elapsed().as_secs() < 60, "{:?}", begun.elapsed());

    // Nor do many wide ones, with a total to leave out.
    let names: Vec<String> = (0..2_000).map(|at| format!("N{at}")).collect();
    let mut rows = names.join(",");
    let one = |at: usize, n: usize| format!("\n{}{n}{}", ",".repeat(at), ",".repeat(1_999 - at));
    for at in 0..4_000 {
        rows += &one(at % 1_999 + 1, 1);
    }
    let units = (1..2_000)
        .map(|at| 2 + usize::from(at < 3))
        .map(|n| n.to_string());
    rows += &format!("\nTotal,{}\n", units.collect::<Vec<_>>().join(","));
    let begun = std::time::Instant::now();
    let found = run(&[files.write("many.csv", &rows)], "sum=N1");
    assert_eq!(found.results[0].sum["N1"], json!(3), "{:?}", found.notes);
    assert!(begun.elapsed().as_secs() < 60, "{:?}", begun.elapsed());
}

#[test]
fn different_units_are_not_added() {
    let files = Files::new();
    let mixed = "What,Price\nRope,$5\nNet,€7\nBuoy,€3\n";
    let mixed = [files.write("mixed.csv", mixed)];
    let why = fails(&mixed, "sum=Price");
    assert!(
        why.contains("$, €") && why.contains("Price contains"),
        "{why}"
    );
    let found = run(&mixed, "sum=Price; where=Price contains €");
    assert_eq!(
        (values(&found), &found.units["Price"][..]),
        (json!([[2, 10]]), "€")
    );
    let shares = "What,Share\nRope,0.5\nNet,50%\n";
    assert!(fails(&[files.write("s.csv", shares)], "sum=Share").contains('%'));
    // Nor is one without `K` one of thousands.
    let pay = [files.write("pay.csv", "Name,Pay\nAnna,120K\nBo,150K\nCy,50000\n")];
    assert!(fails(&pay, "sum=Pay").contains("K, none"));
    assert_eq!(
        values(&run(&pay, "where=Pay > 100K; sum=Pay")),
        json!([[2, 270]])
    );
    let paid = |rows: &str| [files.write("paid.csv", &format!("City,Paid\n{rows}"))];
    for rows in ["Kiel,1.5 M€\nLund,500000\n", "Kiel,900 k€\nLund,€500\n"] {
        assert!(fails(&paid(rows), "sum=Paid").contains("different units"));
    }
    // Nor is it more than a billion.
    let billions = paid("Kiel,2B\nLund,500000000\n");
    let found = run(&billions, "where=Paid > 1B");
    assert_eq!(found.from[0].rows, "2");
    assert!(has(&found.notes, "can't be compared"), "{found:?}");
    let bare = run(&paid("Kiel,120\nLund,500\n"), "where=Paid > 100K");
    assert_eq!(bare.rows, 0);
    assert!(!has(&bare.notes, "were taken as"), "{bare:?}");
    // Lengths and weights in one column are no numbers of it.
    let sizes = "What,Size\nRope,5 m\nNet,7 kg\n";
    let found = run(&[files.write("sizes.csv", sizes)], "sum=Size");
    assert_eq!(values(&found), json!([[2, null]]));

    // But one without a sign is with those that have the only one.
    let some = "Item,Price,Units\nA,€10,5\nB,10,7\nC,€20,3\n";
    let found = run(&[files.write("some.csv", some)], "sum=Units; by=Price");
    assert_eq!(values(&found), json!([["10 €", 2, 12], ["20 €", 1, 3]]));
    // Nor are they in one group, or as large as each other.
    let same = "What,Price,Units\nRope,$5,10\nNet,€5,20\n";
    let same = [files.write("same.csv", same)];
    let found = run(&same, "sum=Units; by=Price");
    assert_eq!(values(&found), json!([["5 €", 1, 20], ["5 $", 1, 10]]));
    let found = run(&same, "sum=Units; where=Price = €5");
    assert_eq!(values(&found), json!([[1, 20]]));
    let found = run(&same, "sum=Units; where=Price >= €4");
    assert_eq!(values(&found), json!([[1, 20]]));
    assert!(has(&found.notes, "can't be compared"), "{found:?}");
    let found = run(&same, "sum=Units; where=Price >= 4");
    assert_eq!(values(&found), json!([[2, 30]]));

    // Shares and other numbers don't go together, whatever is with them.
    let growth = "City,Growth\nKiel,12.5% YoY\nLund,0.07\n";
    let why = fails(&[files.write("growth.csv", growth)], "sum=Growth");
    assert!(why.contains("different units"), "{why}");

    // Without a sign it can be of any, if there are two.
    let bare = "What,Price\nRope,$5\nNet,€7\nBuoy,10\n";
    let found = run(
        &[files.write("bare.csv", bare)],
        "sum=Price; where=Price >= €4",
    );
    assert_eq!(values(&found), json!([[1, 7]]));
    let bare = "What,Price\nNet,€7\nBuoy,10\n";
    let bare = files.write("bare.csv", bare);
    let found = run(std::slice::from_ref(&bare), "sum=Price; where=Price >= €4");
    assert_eq!(values(&found), json!([[2, 17]]));
    assert_eq!(found.notes, [""; 0]);
    // Nothing says what those of a table without any are.
    let none = files.write("none.csv", "What,Price\nOar,1000\n");
    let found = run(std::slice::from_ref(&none), "where=Price >= €4");
    assert_eq!(found.rows, 1);
    assert!(has(&found.notes, "were taken as €"), "{found:?}");
    let found = run(std::slice::from_ref(&none), "where=Price < €1,500");
    assert!(has(&found.notes, "was read as 1500"), "{found:?}");
    assert!(has(&found.notes, "were taken as €"), "{found:?}");
    let found = run(&[bare, none], "sum=Price");
    assert_eq!(values(&found), json!([[3, 1017]]));
    // One among euros is no dollar, and one among both can be either.
    let among = "Region,Price\nEU,€7\nUS,10\n";
    let dollars = "Region,Price\nUS,$5\n";
    let both = [files.write("eu.csv", among), files.write("us.csv", dollars)];
    let why = fails(&both, "sum=Price; where=Region = US");
    assert!(why.contains("€, $"), "{why}");
    let among = "Region,Price\nUS,$5\nEU,€7\nEU,10\n";
    let eu = run(
        &[files.write("two.csv", among)],
        "sum=Price; where=Region = EU",
    );
    assert_eq!(values(&eu), json!([[2, 17]]));
    assert!(has(&eu.notes, "were taken as €, in two.csv"), "{eu:?}");
    let note = "\"Price\": numbers without a unit were taken as €, in none.csv";
    assert!(has(&found.notes, note), "{found:?}");

    // A number with a word is none among numbers without.
    for odd in ["5 - pending", "5 pending", "ERR 500", "EST 50"] {
        let odd = format!("Item,Units\nA,10\nB,20\nC,{odd}\n");
        let found = run(&[files.write("odd.csv", &odd)], "sum=Units");
        assert_eq!(values(&found), json!([[3, 30]]), "{odd}");
        assert!(has(&found.notes, "no number: row 4"), "{odd}: {found:?}");
    }
    for (prices, right) in [
        ("Item,Price\nA,€10\nB,€20\nC,5 pending\n", json!(30)),
        ("Item,Price\nA,7:30\nB,8:15\nC,5 pending\n", json!("15:45")),
        ("Item,Price\nA,10%\nB,20%\nC,5 pending\n", json!(30)),
    ] {
        let prices = [files.write("prices.csv", prices)];
        let found = run(&prices, "sum=Price");
        assert_eq!(values(&found), json!([[3, right]]));
        assert!(has(&found.notes, "no number: row 4"), "{found:?}");
        let found = run(&prices, "where=Price >= 4");
        assert_eq!(found.rows, 2, "{found:?}");
        assert_eq!(column(&one(&prices[0]), "Price").units.len(), 1);
    }
    // Where they are not fewer, the word can be a unit.
    let boxes = "Item,Units\nA,10\nB,5 boxes\nC,3 boxes\n";
    let found = run(&[files.write("boxes.csv", boxes)], "sum=Units");
    assert_eq!(values(&found), json!([[3, 18]]));
    assert!(has(&found.notes, "were taken as boxes"), "{found:?}");
}

#[test]
fn a_condition_is_read_as_its_column_is() {
    let files = Files::new();
    let german = "Ort;Umsatz\nKiel;1.234,50 €\nBonn;2.000\nJena;999,5\n";
    let german = [files.write("umsatz.csv", german)];
    for (condition, rows) in [
        ("Umsatz = 2.000", "3"),
        ("Umsatz >= 1.500", "3"),
        ("Umsatz >= 1234.5", "2-3"),
        ("Umsatz < 1.234,5", "4"),
    ] {
        let found = run(&german, &format!("where={condition}"));
        assert_eq!(found.from[0].rows, rows, "{condition}");
        // Read in the other way it would be another number.
        let is_open = condition.ends_with("00");
        assert_eq!(has(&found.notes, "was read as"), is_open, "{condition}");
    }
}

#[test]
fn a_missing_column_is_never_a_part_of_a_value() {
    let files = Files::new();
    let sales = files.write("sales.csv", "City,Units,Year\nLyon,1,2025\nKiel,2,2025\n");
    let old = files.write("old.csv", "City,Units\nLyon,10\nKiel,20\n");
    let asked = "sum=Units; where=City != Lyon AND Year = 2025";
    let found = run(&[sales.clone(), old], asked);
    assert_eq!(values(&found), json!([[1, 2]]));
    let note = "old.csv was not used (rows 2-3): it has no column \"Year\", but City, Units";
    assert!(has(&found.notes, note), "{found:?}");
    let sales = [sales];
    let why = fails(&sales, "where=City != Lyon AND Unitz > 5");
    assert!(why.contains("\"Unitz\""), "{why}");
    let why = fails(&sales, "where=City != \"Lyon\" AND Unitz = \"5\"");
    assert!(why.contains("\"Unitz\""), "{why}");

    // In quotes it is one, whatever it says.
    let names = "Rock and Roll,Units\nsalt and Units > 5,1\nsalt,2\n";
    let names = [files.write("names.csv", names)];
    for (condition, rows) in [
        ("Rock and Roll = \"salt and Units > 5\"", "2"),
        ("Rock and Roll contains 'and Units > 5' AND Units < 2", "2"),
        ("Rock and Roll = \"salt\" AND Units = \"2\"", "3"),
        ("Rock and Roll = salt AND Units > 1", "3"),
        ("Units > 1 and Rock and Roll = salt", "3"),
    ] {
        let found = run(&names, &format!("where={condition}"));
        assert_eq!(found.from[0].rows, rows, "{condition}");
    }
}

#[test]
fn dates_and_what_only_looks_like_one() {
    let files = Files::new();
    // More than a date is no date.
    let plans = "Event,Cost\n2025-03-04 09:00 Flight to Paris,400\n\
                 2025-03-04 09:00 Hotel deposit,200\n";
    let found = run(&[files.write("plans.csv", plans)], "sum=Cost; by=Event");
    assert_eq!(found.results.len(), 2, "{found:?}");
    let lines = "Line,Amount\nMarket 2025,100\nMargin 2025,200\nMart 2025,1\n";
    let codes = "Code\nMart 2025\nSet 2025\n1200\nShop A\nShop B\n";
    let found = run(&[files.write("codes.csv", codes)], "sum=Code; min=Code");
    assert_eq!(values(&found), json!([[5, 1200, 1200]]));
    let found = run(&[files.write("lines.csv", lines)], "sum=Amount; by=Line");
    assert_eq!(found.results.len(), 3, "{found:?}");
    assert_eq!(found.results[0].by["Line"], json!("Margin 2025"));

    // A year between days is one, and what is no date is said.
    let days = "Day,Paid\n2025-01-14,1\n2024,2\nTBD,4\n2025-03-01,8\n,16\n";
    let days = [files.write("days.csv", days)];
    let found = run(&days, "min=Day; max=Day");
    assert_eq!(values(&found), json!([[5, "2024", "2025-03-01"]]));
    assert!(has(&found.notes, "no date: row 4 (\"TBD\")"), "{found:?}");
    let found = run(&days, "sum=Paid; by=Day:month");
    assert_eq!(found.results[0].by["Day:month"], Value::Null);
    assert_eq!((found.results[0].rows, found.rows), (2, 5));
    assert!(has(&found.notes, "no date, and counted together"));
    // A date among numbers isn't passed over in silence.
    let mixed = [files.write("mixed.csv", "N\n10\n20\n2025-01-01\n")];
    let found = run(&mixed, "min=N; max=N");
    assert_eq!(values(&found), json!([[3, 10, 20]]));
    assert!(has(&found.notes, "no number: row 4"), "{found:?}");

    // March as a whole is neither before nor after its 15th.
    let months = "Month,Units\nFeb 2025,1\nMar 2025,2\nApr 2025,4\n";
    let months = [files.write("months.csv", months)];
    for (condition, rows) in [
        ("Month >= 2025-03-15", "4"),
        ("Month != 2025-03-15", "2-4"),
        ("Month = 2025-03", "3"),
        ("Month <= 2025", "2-4"),
    ] {
        let found = run(&months, &format!("where={condition}"));
        assert_eq!(found.from[0].rows, rows, "{condition}");
    }
    // A day in a condition can be written in any order that is one.
    let isos = "Day,Units\n2025-03-04,1\n2025-04-03,2\n2025-03-20,4\n";
    let isos = [files.write("isos.csv", isos)];
    let found = run(&isos, "sum=Units; where=Day = 3/20/2025");
    assert_eq!(values(&found), json!([[1, 4]]));
    let found = run(&isos, "sum=Units; where=Day = 3/4/2025");
    assert_eq!(values(&found), json!([[1, 2]]));
    assert!(has(&found.notes, "was read as 2025-04-03"), "{found:?}");
    let found = run(&months, "where=Month >= 2025-03-15");
    assert!(has(&found.notes, "can't be compared"), "{found:?}");
}

#[test]
fn a_table_without_a_match_says_how_it_was_read() {
    let files = Files::new();
    let first = files.write("first.csv", "Day,Paid\n4/15/2025,100\n");
    let second = files.write("second.csv", "Day,Paid\n4/3/2025,200\n");
    let found = run(&[first, second.clone()], "sum=Paid; where=Day = 2025-04");
    assert_eq!(values(&found), json!([[1, 100]]));
    assert!(
        has(&found.notes, "second.csv: Day: nothing tells"),
        "{found:?}"
    );
    // A cell that can't be compared is named with its table.
    let may = files.write("may.csv", "City,Units\nLyon,10\n");
    let june = files.write("june.csv", "City,Units\nOsaka,n/a\n");
    let found = run(&[may, june], "sum=Units; where=Units > 5");
    assert!(has(&found.notes, "june.csv, row 2"), "{found:?}");
    let two = files.write("two.csv", "City,Units\nKiel,1\nLund,2\n");
    let found = run(&[two], "where=City = Kiel; where=Units = 2");
    assert!(has(&found.notes, "none has all"), "{found:?}");
}

/// Postcodes, orders and cards are named with digits.
#[test]
fn a_name_made_of_digits_keeps_all_of_them() {
    let files = Files::new();
    let codes = "Zip,Units\n01067,5\n10115,7\n1067,3\n01067,4\n";
    let codes = [files.write("codes.csv", codes)];
    let found = run(&codes, "sum=Units; by=Zip");
    let right = json!([["01067", 2, 9], [10115, 1, 7], [1067, 1, 3]]);
    assert_eq!(values(&found), right, "{found:?}");
    for (condition, units) in [("Zip = 01067", 9), ("Zip = 1067", 3), ("Zip != 01067", 10)] {
        let found = run(&codes, &format!("sum=Units; where={condition}"));
        assert_eq!(found.results[0].sum["Units"], json!(units), "{condition}");
    }
    for (one, other) in [
        ("100000000000000001", "100000000000000002"),
        ("4111111111111111", "4111111111111112"),
    ] {
        let orders = format!("Order,Paid\n{one},50\n{other},80\n");
        let orders = [files.write("orders.csv", &orders)];
        let found = run(&orders, &format!("sum=Paid; where=Order = {one}"));
        assert_eq!(values(&found), json!([[1, 50]]), "{found:?}");
        let found = run(&orders, "sum=Paid; by=Order");
        assert_eq!(values(&found), json!([[other, 1, 80], [one, 1, 50]]));
    }
    // After an empty row they are no names of columns either.
    let parted = "City,Zip,Units\nKiel,24103,5\n\nPirna,01796,7\nBonn,53111,3\n";
    let found = run(&[files.write("parted.csv", parted)], "sum=Units");
    assert_eq!(values(&found), json!([[3, 15]]), "{found:?}");
}

#[test]
fn addresses_and_versions_are_no_numbers() {
    let files = Files::new();
    let hosts = "IP,Amount\n10.20.30.40,\"1,234\"\n192.168.100.101,\"2,500\"\n10.0.0.1,\"3,000\"\n";
    let found = run(&[files.write("hosts.csv", hosts)], "sum=Amount");
    assert_eq!(values(&found), json!([[3, 6734]]));
    // A column of a hundred thousand streets takes no longer than others.
    let streets: String = (0..100_000)
        .map(|n| {
            let letter = |n: usize| char::from(b'a' + (n % 26) as u8);
            let name = [n, n / 26, n / 676, n / 17_576].map(letter);
            format!("{n} {},1\n", name.iter().collect::<String>())
        })
        .collect();
    let streets = files.write("streets.csv", &format!("Street,Units\n{streets}"));
    let begun = std::time::Instant::now();
    assert_eq!(
        values(&run(&[streets], "sum=Units")),
        json!([[100_000, 100_000]])
    );
    assert!(begun.elapsed().as_secs() < 60, "{:?}", begun.elapsed());
}

#[test]
fn totals_are_not_counted_twice() {
    let files = Files::new();
    let table = "Region,City,Units,Price\n\
                 North,Kiel,10,2.5\n\
                 North,Lund,20,3.5\n\
                 North total,,30,\n\
                 South,Nice,5,1\n\
                 South,Bari,6,2\n\
                 South,Faro,7,3\n\
                 South total,,18,\n\
                 Total,,48,\n";
    let table = [files.write("t.csv", table)];
    let found = run(&table, "sum=Units; max=Units; by=Region");
    assert_eq!(
        values(&found),
        json!([["North", 2, 30, 20], ["South", 3, 18, 7]])
    );
    assert!(
        has(&found.notes, "rows 4, 8, 9 left out: a total"),
        "{found:?}"
    );

    // Without a name for it, but with fewer cells and the sum of the others.
    let bare = "City,Units,Boats\nKiel,10,1\nLund,20,2\nNice,5,4\n,35,7\n";
    let found = run(&[files.write("bare.csv", bare)], "sum=Units");
    assert_eq!(values(&found), json!([[3, 35]]));

    // In any language, and with a rounded sum.
    for name in ["Summe", "Итого", "合计", "รวม", "المجموع", "Total général"]
    {
        let table = format!("Was,Betrag\na,1.25\nb,2.25\nc,3\n{name},6.5\n");
        let found = run(&[files.write("x.csv", &table)], "sum=Betrag");
        assert_eq!(values(&found), json!([[3, 6.5]]), "{name}");
    }

    // A total that isn't one is left out as well, with a word about it.
    let wrong = "What,Fee\na,1\nb,2\nTotal,4000\n";
    let found = run(&[files.write("wrong.csv", wrong)], "sum=Fee");
    assert_eq!(values(&found), json!([[2, 3]]));
    assert!(has(&found.notes, "not the sum"), "{found:?}");

    // The name can stand beside that of the group, or the total above all.
    for table in [
        "Region,City,Units\nNorth,Kiel,10\nNorth,Lund,20\nNorth,Subtotal,30\n\
         South,Nice,48\nSouth,Subtotal,48\n",
        // It can have that name in it, also for a group with a single row.
        "Region,City,Units\nNorth,Kiel,10\nNorth,Lund,20\nNorth,North Subtotal,30\n\
         South,Nice,48\nSouth,Total South,48\nAll,Grand Total,78\n",
        "Region,City,Units\nNorth,Kiel,10\nNorth,Lund,20\nNorth,Sub-total,30\n\
         South,Nice,48\nSouth,Sub-total,48\n",
        "Region,City,Units\nNorth,Kiel,10\nNorth,Lund,20\nNorth,North Average,15\n\
         South,Nice,48\n",
        // Above its rows, in capitals, or beside a number of its own.
        "Region,City,Units\nAll,Grand Total,78\nNorth,Kiel,10\nNorth,Lund,20\nSouth,Nice,48\n",
        "Region,City,Units\nNorth,Subtotal,30\nNorth,Kiel,10\nNorth,Lund,20\n\
         South,South Subtotal,48\nSouth,Nice,48\n",
        "Region,City,Units\nNorth,Kiel,10\nNorth,Lund,20\nNORTH,NORTH SUBTOTAL,30\n\
         South,Nice,48\nSOUTH,SUBTOTAL,48\n",
        "Region,City,Units\nNorth,Kiel,10\nNorth,Lund,20\nN-1,Total of the north,30\n\
         South,Nice,48\n",
        "Region,City,Units\nNorth,Kiel,10\nNorth,Lund,20\nSouth,Nice,48\nAll,Average,26\n\
         All,Grand Total,78\n",
        "Region,City,Units\nAll,Average,26\nAll,Grand Total,78\nNorth,Kiel,10\nNorth,Lund,20\n\
         South,Nice,48\n",
        "Region,City,Units\nTotal,,78\nNorth,Kiel,10\nNorth,Lund,20\nSouth,Nice,48\n",
        "Region,City,Units\nTotal,,78\nNorth,Kiel,10\nNorth,Lund,20\nNorth,Subtotal,30\n\
         South,Nice,48\n",
        "Region,City,Units\nTotal,,78\nNorth total,,30\nNorth,Kiel,10\nNorth,Lund,20\n\
         South total,,48\nSouth,Nice,48\n",
        "Region,City,Units\nNorth total,,30\nNorth,Kiel,10\nNorth,Lund,20\n\
         South total,,48\nSouth,Nice,48\nTotal,,78\n",
        "Region,City,Units\nNorth,Kiel,10\nNorth,Lund,20\nSouth,Nice,48\nAverage,,26\n\
         Total,,78\n",
        // An average below totals that stand above their rows, and its like.
        "Region,City,Units\nNorth total,,30\nNorth,Kiel,10\nNorth,Lund,20\n\
         South total,,48\nSouth,Nice,48\nAverage,,26\nTotal,,78\n",
        "Region,City,Units\nNorth total,,30\nNorth,Kiel,10\nNorth,Lund,20\n\
         South total,,48\nSouth,Nice,48\nTotal,,78\nAverage,,26\n",
        "Region,City,Units\nNorth total,,30\nNorth,Kiel,10\nNorth,Lund,20\n\
         South total,,48\nSouth,Nice,48\nOverall average,,26\nGrand Total,,78\n",
        "Region,City,Units\nAverage,,26\nTotal,,78\nNorth,Kiel,10\nNorth,Lund,20\n\
         South,Nice,48\n",
    ] {
        let found = run(&[files.write("y.csv", table)], "sum=Units; by=Region");
        let right = json!([["South", 1, 48], ["North", 2, 30]]);
        assert_eq!(values(&found), right, "{table}: {found:?}");
        assert!(!has(&found.notes, "not the sum"), "{table}: {found:?}");
    }
    // Each level can repeat the names of those above it.
    let levels = "Land,Region,City,Units\nDE,North,Kiel,10\nDE,North,Husum,20\n\
                  DE,North,North Total,30\nDE,South,Ulm,5\nDE,South,Bonn,6\n\
                  DE,South,South Total,11\nDE,DE Total,,41\nSE,West,Lund,7\n\
                  SE,West,Mora,8\nSE,West,West Total,15\nSE,SE Total,,15\n,Grand Total,,56\n";
    let found = run(&[files.write("levels.csv", levels)], "sum=Units; by=Land");
    assert_eq!(values(&found), json!([["DE", 4, 41], ["SE", 2, 15]]));
    let above = "Land,Region,City,Units\n,Grand Total,,56\nDE,DE Total,,41\n\
                 DE,North,North Total,30\nDE,North,Kiel,10\nDE,North,Husum,20\n\
                 DE,South,South Total,11\nDE,South,Ulm,5\nDE,South,Bonn,6\nSE,SE Total,,15\n\
                 SE,West,West Total,15\nSE,West,Lund,7\nSE,West,Mora,8\n";
    let found = run(&[files.write("above.csv", above)], "sum=Units; by=Land");
    assert_eq!(values(&found), json!([["DE", 4, 41], ["SE", 2, 15]]));
    // The word can be a way to pay, a mark or a trade: these rows count.
    for (table, sum) in [
        ("City,Units,Kind\nLyon,5,partial\nLyon,8,total\n", 13),
        (
            "City,Units,Kind\nLyon,5,total\nLyon,5,total\nLund,4,part\nNice,7,total\n",
            21,
        ),
        (
            "City,Pay,Units\nKiel,total,10\nLund,part,20\nBari,total,30\nNice,part,4\n",
            64,
        ),
        (
            "City,Pay,Units\nKiel,part,10\nKiel,total,10\nKiel,total,7\nLund,part,5\n\
             Lund,total,9\nLund,total,8\n",
            49,
        ),
        (
            "City,Grade,Units\nKiel,Good,10\nLund,Average,20\nBari,Poor,30\n",
            60,
        ),
        (
            "Region,Sector,Units\nNorth,Retail,500\nNorth,Health,100\nNorth,Media,70\n",
            670,
        ),
    ] {
        let found = run(&[files.write("word.csv", table)], "sum=Units");
        let rows = table.lines().count() - 1;
        assert_eq!(values(&found), json!([[rows, sum]]), "{table}: {found:?}");
    }
    // As Excel writes a pivot table with the names in each row.
    for (one, two, all) in [
        ("Nord Ergebnis", "Süd Ergebnis", "Gesamtergebnis"),
        ("Total Nord", "Total Süd", "Total général"),
        ("Nord Итог", "Süd Итог", "Общий итог"),
        ("Nord 集計", "Süd 集計", "総計"),
        ("Nord 汇总", "Süd 汇总", "总计"),
        ("Nord Suma", "Süd Suma", "Suma końcowa"),
    ] {
        for beside in [false, true] {
            let of = |name: &str, own: &str, n: usize| match beside {
                true => format!("{name},{own},{n}\n"),
                false => format!("{own},,{n}\n"),
            };
            let table = format!(
                "Region,City,Units\nNord,Kiel,10\nNord,Husum,20\n{}Süd,Ulm,48\n{}{all},,78\n",
                of("Nord", one, 30),
                of("Süd", two, 48)
            );
            let found = run(&[files.write("pivot.csv", &table)], "sum=Units");
            assert_eq!(values(&found), json!([[3, 78]]), "{table}: {found:?}");
        }
    }
    // Another such word in the row, as a mark or a trade, hides none.
    for (table, rows, sum) in [
        (
            "Region,City,Units,Grade\nNorth,Kiel,10,Good\nNorth,Lund,20,Poor\n\
             North,North Total,30,Average\nSouth,Nice,40,Good\n",
            3,
            70,
        ),
        (
            "Region,City,Sector,Units\nNorth,Kiel,Health,10\nNorth,Lund,Media,20\n\
             North,North Total,Media,30\nSouth,Nice,Health,40\n",
            3,
            70,
        ),
        (
            "Topic,Kind,Units\nPrint,Book,10\nOnline,Ad,20\nMedia,Total,30\n",
            2,
            30,
        ),
    ] {
        let found = run(&[files.write("two.csv", table)], "sum=Units");
        assert_eq!(values(&found), json!([[rows, sum]]), "{table}: {found:?}");
        assert!(has(&found.notes, "left out: a total"), "{found:?}");
    }
    // `Total Station` is a thing to sell, and other words stand in a remark.
    let things = "Shop,Item,Units,Remark\nA,Lamp,10,\nA,Total Station,10,\nA,Pump,30,paid\n\
                  B,Lamp,5,\nC,Lamp,45,paid in total\nB,Total Station,5,\n";
    let found = run(&[files.write("things.csv", things)], "sum=Units");
    assert_eq!(values(&found), json!([[6, 105]]), "{found:?}");
    let is_told = has(&found.notes, "rows 3, 7 counted, though called a total");
    assert!(is_told, "{found:?}");
    // One at the end that isn't right is told as well.
    let last = "Region,City,Units\nNorth,Kiel,10\nNorth,Lund,20\nAll,Grand Total,35\n";
    let found = run(&[files.write("last.csv", last)], "sum=Units");
    assert!(has(&found.notes, "row 4 counted"), "{found:?}");
    // An average for each group.
    let groups = "Region,City,Units\nNorth,Kiel,10\nNorth,Lund,20\nAverage,,15\n\
                  South,Nice,40\nSouth,Bari,60\nAverage,,50\n\
                  West,Brest,2\nWest,Faro,4\nAverage,,3\nTotal,,136\n";
    let found = run(&[files.write("groups.csv", groups)], "sum=Units");
    assert_eq!(values(&found), json!([[6, 136]]), "{found:?}");
    // Also with a name of its own, and only one of them.
    let year = "Month,City,Units\n2025-01,Kiel,10\n2025-02,Lund,20\n2025-03,Bonn,30\n\
                Q1,Average,20\n2025-04,Nice,40\n2025-05,Bari,50\n2025-06,Faro,60\n";
    let found = run(&[files.write("year.csv", year)], "sum=Units");
    assert_eq!(values(&found), json!([[6, 210]]), "{found:?}");
    let found = run(
        &[files.write("year.csv", &format!("{year}Q2,Average,50\n"))],
        "sum=Units",
    );
    assert_eq!(values(&found), json!([[6, 210]]), "{found:?}");
    let wrong = year.replace("Average,20", "Average,25");
    let found = run(&[files.write("year.csv", &wrong)], "sum=Units");
    assert!(
        has(&found.notes, "row 5 counted, though called an average"),
        "{found:?}"
    );
    // `Media` is an average in Rome, beside a name as well.
    let italian = "Regione,Citta,Unita\nNord,Milano,10\nNord,Torino,21\nNord,Media,16\n\
                   Sud,Roma,40\nSud,Bari,60\nSud,Media,50\nEst,Udine,3\nEst,Media,3\n";
    let found = run(&[files.write("italian.csv", italian)], "sum=Unita");
    assert_eq!(values(&found), json!([[5, 134]]), "{found:?}");
    let above = "Regione,Citta,Unita\nNord,Media,15\nNord,Milano,10\nNord,Torino,20\n\
                 Sud,Media,50\nSud,Roma,40\nSud,Bari,60\n";
    let found = run(&[files.write("italian.csv", above)], "sum=Unita");
    assert_eq!(values(&found), json!([[4, 130]]), "{found:?}");
    let first = "Regione,Citta,Unita\nMedia,,26\nNord,Milano,10\nNord,Torino,20\n\
                 Nord,Totale,30\nSud,Roma,48\n";
    let found = run(&[files.write("italian.csv", first)], "sum=Unita");
    assert_eq!(values(&found), json!([[3, 78]]), "{found:?}");
    // Other texts with the word change nothing.
    let mut others = "Regione,Citta,Unita\n".to_string();
    others.extend((0..40).map(|n| format!("R{n},Media {n},{}\n", n * n)));
    others.push_str(above.split_once('\n').unwrap().1);
    let found = run(&[files.write("italian.csv", &others)], "sum=Unita");
    assert_eq!(values(&found), json!([[44, 20_670]]), "{found:?}");
    let both = "Regione,Citta,Unita\nNord,Milano,10\nNord,Torino,20\nNord,Totale,30\n\
                Nord,Media,15\nSud,Roma,40\nSud,Bari,60\nSud,Totale,100\nSud,Media,50\n";
    let found = run(&[files.write("both.csv", both)], "sum=Unita");
    assert_eq!(values(&found), json!([[4, 130]]), "{found:?}");
    // One above the rows it is of.
    let above = "Region,City,Units\nNorth,Average,15\nNorth,Kiel,10\nNorth,Lund,20\n";
    let found = run(&[files.write("above.csv", above)], "sum=Units");
    assert_eq!(values(&found), json!([[2, 30]]), "{found:?}");
    // One that is wrong is left out as well, and harms no other.
    let wrong = "Region,City,Units\nNorth,Kiel,10\nNorth,Lund,20\nAverage,,15\n\
                 South,Nice,40\nSouth,Bari,60\nAverage,,99\nWest,Brest,2\nWest,Faro,4\n\
                 Average,,3\nEast,Riga,8\nEast,Oulu,12\nAverage,,10\nGrand Total,,156\n";
    let found = run(&[files.write("wrong.csv", wrong)], "sum=Units");
    assert_eq!(values(&found), json!([[8, 156]]), "{found:?}");
    assert!(
        has(&found.notes, "row 7 left out: called an average, but"),
        "{found:?}"
    );
    // The point of `Rs.` is no sign of decimals.
    let rupees = "Region,Item,Price\nNorth,A,Rs.10.4\nNorth,B,Rs.10.4\nNorth total,,Rs.21\n\
                  South,C,Rs.5.0\n";
    let found = run(&[files.write("rupees.csv", rupees)], "sum=Price");
    assert_eq!(values(&found), json!([[3, 25.8]]), "{found:?}");
    // Half a minute is lost where the seconds are not shown.
    let minutes = "Shift,Worked\nMon,7:30\nTue,7:31\nAverage,7:31\nTotal,15:01\n";
    let found = run(&[files.write("minutes.csv", minutes)], "sum=Worked");
    assert_eq!(values(&found), json!([[2, "15:01"]]), "{found:?}");
    // But a mark that people give is no summary, even if it fits now and then.
    for (marks, right) in [
        (
            "Name,Mark,Score\nAnn,Good,4\nBob,Average,3\nCid,Poor,2\nDan,Average,3\nEva,Good,4\n",
            json!([[5, 16]]),
        ),
        (
            "Mark,Score\nGood,4\nPoor,2\nAverage,3\nAverage,3\nGood,5\nAverage,3\nPoor,1\n",
            json!([[7, 21]]),
        ),
        (
            "Mark,Score\nPoor,3\nFair,10\nAverage,7\nGood,20\n",
            json!([[4, 40]]),
        ),
        (
            "Mark,Score\nAverage,3\nAverage,3\nAverage,3\nAverage,3\nGood,5\nPoor,1\n",
            json!([[6, 18]]),
        ),
        // Where all count once, each of them is the average.
        (
            "Day,Mark,Score\n2025-01-01,Good,1\n2025-01-02,Average,1\n2025-01-03,Poor,1\n\
             2025-01-04,Good,1\n2025-01-05,Average,1\n",
            json!([[5, 5]]),
        ),
        (
            "Name,Mark,Score\nAnn,Good,1\nBob,Good,1\nCid,Average,1\n",
            json!([[3, 3]]),
        ),
        (
            "Region,Sector,Score\nNorth,Health,1\nNorth,Retail,1\nNorth,Media,1\n\
             South,Health,1\nSouth,Retail,1\nSouth,Media,1\n",
            json!([[6, 6]]),
        ),
        (
            "Region,Sector,Score\nNorth,Health,5\nNorth,Media,8\nSouth,Health,7\n\
             South,Media,7\n",
            json!([[4, 27]]),
        ),
    ] {
        let found = run(&[files.write("marks.csv", marks)], "sum=Score");
        assert_eq!(values(&found), right, "{marks}: {found:?}");
    }
    // A column with the same everywhere tells nothing about an average.
    for (table, right) in [
        (
            "Sector,Year,Sales\nRetail,2025,500\nHealth,2025,100\nMedia,2025,70\n",
            json!([[3, 670]]),
        ),
        (
            "Year,Sector,Sales\n2025,Retail,500\n2025,Health,100\n2025,Average,300\n",
            json!([[2, 600]]),
        ),
    ] {
        let found = run(&[files.write("same.csv", table)], "sum=Sales");
        assert_eq!(values(&found), right, "{table}: {found:?}");
    }
    // The price beside a total can be an average.
    let prices = "City,Units,Price\nKiel,10,2\nLund,20,4\nTotal,30,3\nNice,5,1\n";
    let found = run(&[files.write("prices.csv", prices)], "sum=Units");
    assert_eq!(values(&found), json!([[3, 35]]));
    // Shares add up as well, if there is nothing else.
    let shares = "Category,Share\nRent,40%\nFood,60%\nTotal,100%\n";
    let found = run(&[files.write("shares.csv", shares)], "sum=Share; max=Share");
    assert_eq!(values(&found), json!([[2, 100, 60]]));

    // What only looks like one stays: a row without a remark, a way to pay,
    // numbers in a row, and a firm of that name.
    let paid = "Day,City,Paid,Note\n2025-01-01,Lyon,10,late\n2025-01-02,Osaka,20,late\n\
                2025-01-03,Kiel,30,\n";
    let found = run(&[files.write("paid.csv", paid)], "sum=Paid");
    assert_eq!(values(&found), json!([[3, 60]]));
    let ways = "City,Paid,Kind\nLyon,5,total\nKiel,5,total\nLund,4,partial\nNice,7,total\n";
    let found = run(&[files.write("ways.csv", ways)], "sum=Paid");
    assert_eq!(values(&found), json!([[4, 21]]));
    let rows = "No,Units\n1,1\n2,2\n3,3\n6,6\n";
    let found = run(&[files.write("rows.csv", rows)], "sum=Units");
    assert_eq!(values(&found), json!([[4, 12]]));
    for firms in [
        "Firm,Litres\nShell,10\nTotal,70\nAral,20\n",
        "Firm,Year,Returned,Litres\nShell,2025,0,10\nTotal,2025,0,70\nAral,2025,0,20\n",
        "No,Firm,Litres\n1,Shell,10\n2,BP,10\n3,Total Energies,70\n4,Aral,10\n",
    ] {
        let found = run(&[files.write("firms.csv", firms)], "sum=Litres");
        assert_eq!(found.results[0].sum["Litres"], json!(100), "{found:?}");
        assert!(
            has(&found.notes, "counted, though called a total"),
            "{found:?}"
        );
    }
}

#[test]
fn a_header_is_found_where_it_is() {
    let files = Files::new();
    let titled = "Boats of 2025,,\nSource: harbour,,\nCity,Boats,Fee\nKiel,3,1\nLund,4,2\n";
    let titled = files.write("titled.csv", titled);
    let table = one(&titled);
    assert_eq!(
        (table.header, table.rows, table.count),
        (Some(3), Some((4, 5)), 2)
    );

    // Years are names, and the first name can be missing.
    let years = files.write("years.csv", ",2023,2024\nSales,10,20\nCosts,5,6\n");
    let table = one(&years);
    assert_eq!(table.header, Some(1));
    let found = run(&[years], "sum=2024; where=A = Sales");
    assert_eq!(values(&found), json!([[1, 20]]));

    // But a year among years is one of them.
    let years = "Kiel,2023\nLund,2024\nNice,2025\n";
    let found = run(&[files.write("since.csv", years)], "max=B");
    assert_eq!(values(&found), json!([[3, 2025]]));

    // A remark makes a row of values the widest, and not a row of names.
    for (name, text, count) in [
        (
            "people.csv",
            "Name,City\nAlice,Lyon\nBob,Kiel\nCarol,Nice,moved\nDave,Paris\n",
            4,
        ),
        (
            "units.csv",
            "City,Units\nLyon,10\nKiel,20,note\nNice,30\n",
            3,
        ),
        ("na.csv", "City,Units\nLyon,n/a\nKiel,20,note\nNice,30\n", 3),
    ] {
        let table = one(&files.write(name, text));
        assert_eq!((table.header, table.count), (Some(1), count), "{table:?}");
    }
    let made = "Made:,2025-01-01\nCity,Boats,Fee\nKiel,3,1\nLund,4,2\n";
    let table = one(&files.write("made.csv", made));
    assert_eq!((table.header, table.count), (Some(2), 2));
    assert!(has(&table.notes, "row 1 left out: above the names"));

    for (text, header, right) in [
        (
            "Report:,Harbour\nCount:,2\nCity,Units\nKiel,3\nLund,4\n",
            3,
            7,
        ),
        ("Rate:,1.15\nCity,Units\nKiel,3\nLund,4\n", 2, 7),
        ("Made:,2025-01-01\nCity,Units\nKiel,3\nLund,4\n", 2, 7),
        ("Made:,2025-01-01\nCity,Units\n,\nKiel,3\nLund,4\n", 2, 7),
        ("Boats,\nRate:,1.15\nCity,Units\n,\nKiel,3\nLund,4\n", 3, 7),
        ("City:,Units\nKiel,3\nLund,4\n", 1, 7),
        ("City:,Units:\nKiel,3\nLund,4\n", 1, 7),
    ] {
        let file = [files.write("key.csv", text)];
        assert_eq!(one(&file[0]).header, Some(header), "{text}");
        assert_eq!(values(&run(&file, "sum=B")), json!([[2, right]]), "{text}");
    }
    // They can stand apart from it, also from one with nothing but texts.
    let apart = "Rate:,1.15\n\nCity,Units\nKiel,3\nLund,4\n";
    let apart = files.write("apart.csv", apart);
    let table = one(&apart);
    assert_eq!((table.header, table.count), (Some(3), 2));
    assert!(has(&table.notes, "row 1 left out: above the names"));
    let texts = "Report:,Harbour\n\nCity,Country\nLyon,France\nOsaka,Japan\n";
    let table = one(&files.write("texts.csv", texts));
    assert_eq!((table.header, table.count), (Some(3), 2));
    let keys = files.write("two.csv", "Boats:,3\n\nCrew:,5\n");
    assert_eq!(values(&run(&[keys], "sum=B")), json!([[2, 8]]));
    // Nothing with a number goes without a word.
    let above = files.write("above.csv", "Data\n7\n3\nCity,Units\nKiel,3\nLund,4\n");
    let table = one(&above);
    assert!(
        has(&table.notes, "rows 2, 3 left out: above the names"),
        "{table:?}"
    );
    // A name goes before a letter.
    let named = files.write("named.csv", "City,Units,B\nKiel,3,\nLund,4,\n");
    let found = run(&[named], "sum=B");
    let note = "B was taken as the name of column C; column B is \"Units\"";
    assert!(has(&found.notes, note), "{found:?}");
    // Nothing but these has no names.
    let keys = files.write("keys.csv", "Name:,Kiel\nBoats:,3\nLength:,12.5\n");
    assert_eq!(values(&run(&[keys], "sum=B")), json!([[3, 15.5]]));

    // Without one, columns go by their letters.
    let bare = files.write("bare.csv", "Kiel,3,1.5\nLund,4,2.5\n");
    let table = one(&bare);
    assert_eq!(table.header, None);
    assert_eq!(table.columns[2].name, "C");
    assert_eq!(
        values(&run(std::slice::from_ref(&bare), "sum=C")),
        json!([[2, 4]])
    );
    // A person can say better.
    let found = run(&[bare], "sum=3; header=1");
    assert_eq!(values(&found), json!([[1, 4]]));

    // The same name twice.
    let twice = files.write("twice.csv", "City,Units,Units\nKiel,1,2\nLund,3,4\n");
    assert!(fails(std::slice::from_ref(&twice), "sum=Units").contains("Units (B), Units (C)"));
    assert_eq!(values(&run(&[twice], "sum=Units (C)")), json!([[2, 6]]));
}

/// Names with numbers in them, and rows that only look like names.
#[test]
fn names_can_have_numbers() {
    let files = Files::new();
    for names in [
        "Company,2024 Revenue,2025 Revenue",
        "Fund,1Y Return,5Y Return",
        "Fund,1M,3M,1Y",
        "City,30 days,60 days",
        "City,30d,60d",
        "City,1. Quartal,2. Quartal",
        "City,1st,2nd",
        "City,24h Change",
        "City,2024 Revenue",
        "City,2024 A,2025 E",
        "City,2024年,2025年",
        "City,1月,2月",
        "City,Units,30 days",
        "City,2024 год",
        "City,2024 €,2025 €",
        "City,2025,2024",
        "City,2024 total",
        "Item,5 kg,10 kg",
        "Room,8:00,9:00",
        "City,10%,20%",
        "Day,1,2,3",
        "City,01,02,03",
        ",1,2,3",
        "Hour,8,9,10,11",
        "City,Q1,Q2",
        ",Units",
        ",0.25,0.5,0.75",
        "City,#,%",
        "City,№,€",
        "City,2024/25,2025/26",
        "City,Jan 2024,Feb 2024",
        "City,2024-01,2024-02",
    ] {
        let width = names.matches(',').count();
        let row = |name: &str, n: usize| format!("{name}{}\n", format!(",{n}").repeat(width));
        let text = format!(
            "{names}\n{}{}{}",
            row("Kiel", 700),
            row("Lund", 14),
            row("Bari", 6)
        );
        let table = one(&files.write("names.csv", &text));
        assert_eq!((table.header, table.count), (Some(1), 3), "{text}{table:?}");
        assert_eq!(table.notes, [""; 0], "{text}");
    }
    let query = "0,Year,Sold,Paid\n1,2024,300,40\n2,2025,500,60\n";
    let table = one(&files.write("query.csv", query));
    assert_eq!((table.header, table.count), (Some(1), 2));
    assert!(has(
        &table.notes,
        "row 1 has the names of the columns, but also the number 0"
    ));
    // Without one it is said, as the row can be both.
    let note = "no names of columns found: if row 1 has them, say so with `header`";
    for rows in [
        "Kiel,3,1.5\nLund,4,2.5\n",
        "Rope,5 kg\nNet,7 kg\n",
        "Flour,500 g\nMilk,2 l\nEggs,3 pcs\n",
        "Kiel,$10\nLund,20\nNice,30\n",
        "Kiel,$2000,$1950\nLund,1800,1700\n",
        "Kiel,12%\nLund,5\nNice,7\n",
        "Kiel,5K\nLund,900\nNice,800\n",
        "Kiel,8:30\nLund,9\nNice,10\n",
        "A,1,2,3\nB,2,3,4\nC,3,4,5\n",
        "1,2,3,4\n6,5,9,8\n7,9,1,2\n",
        "Kiel,n/a\nLund,4\nNice,5\n",
        "Kiel,---\nLund,4\nNice,5\n",
        "City,1,2\nKiel,30,4\nLund,5,6\n",
        "Kiel,sold out,3\nLund,4,5\nNice,5,6\n",
        "Kiel,5 pending\nLund,10\nNice,20\n",
    ] {
        let table = one(&files.write("bare.csv", rows));
        let count = rows.lines().count();
        assert_eq!(
            (table.header, table.count),
            (None, count),
            "{rows}{table:?}"
        );
        assert!(has(&table.notes, note), "{rows}{table:?}");
    }
    let bare = files.write("bare.csv", "Kiel,3,1.5\nLund,4,2.5\n");
    let found = run(&[bare], "max=B");
    assert!(has(&found.notes, note), "{found:?}");
    // What stands above them, with an empty row between.
    for (above, first) in [
        ("2025 Summary\n\n", 3),
        ("2025\n\n", 3),
        ("2025-03-01\n\n", 3),
        ("Company,Acme Corp\n\n", 3),
        ("Company,Acme Corp\nMade by,Anna\n\n", 4),
        ("Date,2025-01-01\n\n", 3),
        ("Date,2025-01-01\n", 2),
        ("Rate,1.5\n\n", 3),
    ] {
        let text = format!("{above}City,Units\nKiel,3\nLund,4\n");
        let found = run(&[files.write("above.csv", &text)], "sum=Units");
        assert_eq!(values(&found), json!([[2, 7]]), "{text}");
        let rows = format!("{}-{}", first + 1, first + 2);
        assert_eq!(found.from[0].rows, rows, "{text}");
        let texts = format!("{above}City,Country\nLyon,France\nOsaka,Japan\n");
        if above.starts_with("2025") {
            let table = one(&files.write("texts.csv", &texts));
            assert_eq!((table.header, table.count), (Some(first), 2), "{texts}");
        }
    }
    for text in [
        "Company,Acme Corp\n\nCity,Units\n\nKiel,3\nLund,4\n",
        "City,Units,Sold\nKiel,3,1\n\nLund,4,2\n\nRate:,1.15\n",
        "Company,Acme Corp\n\nCity,Units,2024,2025\n\nKiel,3,1,2\nLund,4,3,5\n",
        "City,Units\n\nKiel,3 boats\nLund,4\n",
        "Item,Units\nBoats:,3\nCrew:,4\n",
    ] {
        let found = run(&[files.write("one.csv", text)], "sum=Units");
        assert_eq!(values(&found), json!([[2, 7]]), "{text}{found:?}");
    }
    // A row after an empty one that could have names is told.
    let odd = "City,Units\nKiel,3\nLund,4\n\nNice,sold out\nBari,5\n";
    let found = run(&[files.write("odd.csv", odd)], "sum=Units");
    assert!(has(&found.notes, "(row 6): it has no column"), "{found:?}");
    let year = "Company,Acme Corp\n\nCity,2024\nKiel,3\nLund,4\n";
    let found = run(&[files.write("year.csv", year)], "sum=B");
    assert!(
        has(&found.notes, "row 3 counted as one of the rows, but"),
        "{found:?}"
    );
    let pending = "Region,City,Units\nNorth,Oslo,1\n\nSouth,Kiel,5 pending\nSouth,Lund,4\n";
    let found = run(&[files.write("pending.csv", pending)], "sum=Units");
    assert_eq!(values(&found), json!([[3, 5]]), "{found:?}");
    for text in [
        ",Sales Report\nCity,2024,2025\nKiel,3,5\nLund,4,6\n",
        ",Sales Report\nCity,2024,2024 Units\nKiel,3,5\nLund,4,6\n",
        "Company,Acme Corp,Q1\n\nCity,2024,2025\nKiel,3,5\nLund,4,6\n",
        "Period,2025-01-01,2025-03-31\nCity,2024,2025\nKiel,3,5\nLund,4,6\n",
        "Period,2025-01-01,2025-03-31\nMade,2025-04-01\nCity,2024,2025\nKiel,3,5\nLund,4,6\n",
    ] {
        let found = run(&[files.write("one.csv", text)], "sum=2024");
        assert_eq!(values(&found), json!([[2, 7]]), "{text}{found:?}");
    }
    let days = "Holidays 2025\n\nDate\n2025-01-01\n2025-05-01\n";
    let table = one(&files.write("days.csv", days));
    assert_eq!((table.header, table.count), (Some(3), 2));
    let list = one(&files.write("list.csv", "2025-03-01\n\nCity\nKiel\nLund\n"));
    assert_eq!((list.header, list.count), (Some(3), 2));
    let one_column = files.write("one.csv", "Sales 2025\n\nUnits\n10\n20\n");
    assert_eq!(values(&run(&[one_column], "sum=Units")), json!([[2, 30]]));
    let goals = "Name,2024 Goal,2025 Goal\nAnna,Learn French,Write\nBo,Run,Sing\n";
    let table = one(&files.write("goals.csv", goals));
    assert_eq!((table.header, table.count), (Some(1), 2));
}

#[test]
fn rows_that_are_none_are_left_out() {
    let files = Files::new();
    let long = "City,Boats,Fee\nKiel,3,1\nCity,Boats,Fee\nLund,4,2\nPrices without tax,,\n";
    let long = files.write("long.csv", long);
    let found = run(std::slice::from_ref(&long), "sum=Boats");
    assert_eq!(values(&found), json!([[2, 7]]));
    assert!(has(&found.notes, "row 5 left out"), "{found:?}");
    let table = one(&long);
    assert_eq!(column(&table, "City").texts, ["Kiel", "Lund"]);
}

#[test]
fn a_description_says_what_can_be_asked() {
    let files = Files::new();
    let table = one(&files.write("sales.csv", SALES));
    assert_eq!((table.source.as_str(), table.count), ("sales.csv", 6));
    let units = column(&table, "Units");
    assert_eq!(
        (units.holds, units.range.clone()),
        ("numbers", Some((json!(5), json!(100))))
    );
    assert_eq!(units.texts, ["n/a"]);
    let date = column(&table, "Date");
    assert_eq!(date.holds, "dates");
    assert_eq!(date.range, Some((json!("2024-12-30"), json!("2025-03-01"))));
    let city = column(&table, "City");
    assert_eq!((city.holds, city.texts.len()), ("text", 4));
    assert_eq!(column(&table, "Note").empty, 4);

    let many: String = (0..20).map(|n| format!("name {n},x\n")).collect();
    let table = one(&files.write("many.csv", &format!("Name,Kind\n{many}")));
    let name = column(&table, "Name");
    assert_eq!((name.texts.len(), name.different), (5, Some(20)));

    // The units are those of its numbers, and no words of other cells.
    let sizes = "Item,Weight,Worked\nRope,5 kg,7:30\nNet,7 kg,8:15\nBuoy,n/a,5 pending\n\
                 Oar,6 kg,6 late\n";
    let table = one(&files.write("sizes.csv", sizes));
    assert_eq!(column(&table, "Weight").units, ["kg"]);
    let worked = column(&table, "Worked");
    assert_eq!(worked.units, ["h:mm"]);
    assert_eq!(worked.range, Some((json!("7:30"), json!("8:15"))));
}

#[test]
fn sheets_give_the_numbers_behind_what_they_show() {
    let sales = [fixture("sales.xlsx")];
    let tables = describe(&sales, &Calculation::default()).unwrap();
    assert_eq!(tables[0].source, "sales.xlsx, sheet Sales");
    let found = run(
        &sales,
        "sheet=sales; sum=Units; sum=Price; average=Share; min=Date",
    );
    // 12 + 7 + 31, 19.5 + 1200 + 4.25, (25 + 50 + 25) / 3
    assert_eq!(
        values(&found),
        json!([[3, 1223.75, 50, 33.3333333333333, "2026-03-14"]])
    );
    assert_eq!(found.units["Share"], "%");
    assert_eq!(found.from[0].rows, "2-4");
    let found = run(&sales, "sum=Units; where=Share = 25%");
    assert_eq!(values(&found), json!([[2, 43]]));
    // The other sheet has no such column, and says so.
    assert!(has(&found.notes, "sheet Staff was not used"), "{found:?}");
    let why = fails(&sales, "sheet=Nowhere; sum=Units");
    assert!(why.contains("Sales, Staff"), "{why}");

    // What is shown in millions is only found in full.
    for (condition, rows) in [("Sold = 1.5", 0), ("Sold = 1500000", 1), ("Sold != 1.5", 2)] {
        let found = run(&[fixture("parts.xlsx")], &format!("where={condition}"));
        assert_eq!(found.rows, rows, "{condition}");
    }
    let found = run(&[fixture("parts.xlsx")], "sum=Sold");
    assert_eq!(values(&found), json!([[2, 1500400]]));
    assert!(found.units.is_empty(), "{found:?}");
    // A number that is a text there is counted, and named.
    let found = run(&[fixture("parts.xlsx")], "sum=Boats");
    assert_eq!(values(&found), json!([[2, 12]]));
    let note = "Boats: row 3 counted, though text in the sheet, as 7";
    assert!(has(&found.notes, note), "{found:?}");

    // So is one that is shown as a fraction.
    let found = run(&[fixture("parts.xlsx")], "sum=Depth");
    assert_eq!(values(&found), json!([[2, 3.6]]), "{found:?}");

    let old = run(&[fixture("tolls.xls")], "sum=Toll; max=Since");
    assert_eq!(values(&old), json!([[1, 7.5, "1999-05-04"]]));
    let why = fails(&[fixture("tides.pdf")], "sum=Units");
    assert!(why.contains("PDF"), "{why}");
}

#[test]
fn a_cell_over_several_rows_is_for_each_of_them() {
    let files = Files::new();
    let page =
        "<table><tr><th rowspan=2>Quay<th rowspan=2>Berth<th colspan=2>2025<th colspan=2>2026\
        <tr><th>Ships<th>Fee<th>Ships<th>Fee\
        <tr><td rowspan=2>North<td>B1<td>3<td rowspan=2>500<td>5<td>700\
        <tr><td>B2<td>4<td>6<td>80\
        <tr><td rowspan=2>South<td>B3<td>5<td>60<td>7<td>90\
        <tr><td>B4<td>6<td>70<td>8<td>100</table>";
    let page = files.write("berths.html", page);
    let sheets = ["xlsx", "xls", "ods", "docx"].map(|kind| fixture(&format!("berths.{kind}")));
    for file in sheets.into_iter().chain([page]) {
        // The names are in two rows, and those of the first are for two columns.
        let table = one(&file);
        let names: Vec<&str> = table.columns.iter().map(|c| c.name.as_str()).collect();
        let wanted = [
            "Quay",
            "Berth",
            "2025 Ships",
            "2025 Fee",
            "2026 Ships",
            "2026 Fee",
        ];
        assert_eq!(names, wanted, "{file:?}");
        assert!(table.notes.is_empty(), "{table:?}");
        let file = [file];
        let ships = run(&file, "sum=2025 Ships; by=Quay");
        assert_eq!(values(&ships), json!([["South", 2, 11], ["North", 2, 7]]));
        assert!(ships.notes.is_empty(), "{ships:?}");
        let north = run(&file, "where=Quay = North");
        assert_eq!(north.from[0].rows, "3-4", "{file:?}");
        assert!(north.matching[1]
            .text
            .starts_with("Quay: North | Berth: B2"));
        // One fee for two berths: 500 and not 1,000.
        let fees = run(&file, "sum=2025 Fee; average=2025 Fee");
        assert_eq!(values(&fees), json!([[4, 630, 210]]), "{file:?}");
        assert!(has(&fees.notes, "1 cell not counted"), "{fees:?}");
        let second = run(&file, "sum=2025 Fee; max=2025 Fee; where=Berth = B2");
        assert_eq!(values(&second), json!([[1, null, 500]]), "{file:?}");
        assert!(has(&second.notes, "1 cell not counted"), "{second:?}");
    }
}

/// A program can write two merged cells beside each other as one that repeats.
#[test]
fn merged_cells_that_repeat_are_for_each_row() {
    let file = [fixture("twice.ods")];
    for name in ["Quay", "Side"] {
        let ships = run(&file, &format!("sum=Ships; where={name} = North"));
        assert_eq!(values(&ships), json!([[2, 7]]), "{name}");
    }
}

/// A sheet shows 1067 as `01067` if its format says so.
#[test]
fn zeros_in_front_are_a_part_of_the_name() {
    let file = [fixture("codes.xlsx")];
    let of = |condition: &str| run(&file, &format!("sum=Units; where={condition}"));
    assert_eq!(values(&of("Zip = 01067")), json!([[1, 5]]));
    assert_eq!(values(&of("Zip != 01067")), json!([[2, 5]]));
    assert_eq!(values(&of("Zip > 1000")), json!([[3, 10]]));
    // They are numbers all the same.
    let all = run(&file, "sheet=Codes; sum=Zip; max=Bill");
    assert_eq!(values(&all), json!([[3, 82_465, 1234]]));
    assert_eq!(values(&of("Bill = A-0007")), json!([[1, 5]]));
    // The other one is 1067 as well, but isn't shown so.
    for (condition, sum) in [("Zip = 1067", 3), ("Zip != 1067", 2)] {
        let found = of(condition);
        assert_eq!(values(&found), json!([[1, sum]]), "{condition}");
        let is_told = has(&found.notes, "can't be compared, and left out: row 2");
        assert!(is_told, "{found:?}");
    }
    let by = run(&file, "sum=Units; by=Zip");
    assert_eq!(
        values(&by),
        json!([["01067", 1, 5], [1067, 1, 3], [80331, 1, 2]])
    );
    let by = run(&file, "sum=Units; by=Bill");
    assert_eq!(
        values(&by),
        json!([["A-0007", 1, 5], ["A-0008", 1, 3], ["A-1234", 1, 2]])
    );
}

#[test]
fn an_amount_in_millions_is_no_other_beside_it() {
    let file = [fixture("codes.xlsx")];
    // `$0.5M` for 0.5, beside `$2.5M` for 2,500,000.
    let why = fails(&file, "sheet=Half; sum=Sold");
    assert!(why.contains("different units"), "{why}");
    let none = run(&file, "sheet=None; sum=Sold");
    assert_eq!(values(&none), json!([[3, 3_500_000]]));
    // `EUR 1.5M` for 1.5, and a remark that is no number.
    let word = run(&file, "sheet=Word; sum=Sold");
    assert_eq!(values(&word), json!([[4, 8.5]]));
    assert_eq!(word.units["Sold"], "M EUR");
    assert!(has(&word.notes, "5 pending"), "{word:?}");
    // Values as those below are no names.
    let files = Files::new();
    let costs = files.write("costs.csv", "Kiel,12 TEUR\nLund,20\nNice,30\n");
    assert_eq!(one(&costs).header, None);
    let years = files.write("years.csv", "City,2024 TEUR\nLund,20\nNice,30\n");
    assert_eq!(one(&years).header, Some(1));
}

#[test]
fn names_in_two_rows_can_have_an_empty_corner() {
    let files = Files::new();
    let text = ",2025,,Total,Notes\nQuay,Ships,Fee,,\nNorth,3,30,33,ok\nSouth,5,50,55,ok\n";
    let file = files.write("corner.csv", text);
    let table = one(&file);
    let names: Vec<&str> = table.columns.iter().map(|c| c.name.as_str()).collect();
    assert_eq!(names, ["Quay", "Ships", "Fee", "Total", "Notes"]);
    let total = run(&[file], "sum=Total; by=Quay");
    assert_eq!(values(&total), json!([["South", 1, 55], ["North", 1, 33]]));
    // Below names there can be numbers and days.
    for names in [
        "1,2,3",
        "01,02,03",
        "2025-01,2025-02,2025-03",
        "8:00,9:00,10:00",
    ] {
        let text = format!(
            "Account,Name,Q1,,,YTD,Notes\n,,{names},,\n1001,Rent,500,500,500,1500,paid\n\
             1002,Power,120,110,130,360,paid\n"
        );
        let file = files.write("quarter.csv", &text);
        assert_eq!(one(&file).header, Some(2), "{names}");
        let year = run(&[file], "sum=YTD");
        assert_eq!(values(&year), json!([[2, 1860]]), "{names}");
    }
    let apart = "Region,Q1,,\nCity,1,2,3\n\nKiel,10,20,30\nLund,40,50,60\n";
    assert_eq!(one(&files.write("apart.csv", apart)).header, Some(2));
    // With a name above each, the second row could have values.
    let text = ",Q1,Q2\nNorth,pending,pending\nSouth,5,50\nWest,6,60\n";
    let file = files.write("quarters.csv", text);
    let is_told = has(&one(&file).notes, "if it has values, say `header` 1");
    assert!(is_told, "{:?}", one(&file));
    let found = run(&[file], "header=1; sum=Q1");
    assert_eq!(values(&found), json!([[3, 11]]));
}

#[test]
fn a_day_in_an_unknown_language_is_told() {
    let files = Files::new();
    let days = "Date,Units\n4 May 2025,1\n5 May 2025,2\n6 May 2025,4\n4 Machi 2025,8\n";
    let file = [files.write("days.csv", days)];
    for (condition, rows, is_told) in [
        ("Date = 2025", 3, true),
        ("Date != 2025-05-04", 2, true),
        ("Date >= 2025", 3, true),
        ("Date = 4 Machi 2025", 1, false),
    ] {
        let found = run(&file, &format!("where={condition}"));
        assert_eq!(found.rows, rows, "{condition}");
        assert_eq!(has(&found.notes, "4 Machi 2025"), is_told, "{found:?}");
    }
}

#[test]
fn an_error_names_not_all_of_many_columns() {
    let names: Vec<String> = (0..2000).map(|n| format!("Item {n}x")).collect();
    let row = vec!["7"; 2000].join(",");
    let files = Files::new();
    let wide = [files.write("wide.csv", &format!("{}\n{row}\n{row}\n", names.join(",")))];
    let why = fails(&wide, "sum=Units");
    assert!(why.contains("there is no column \"Units\""), "{why}");
    assert!(why.contains("Item 1x") && why.contains(" more"), "{why}");
    assert!(why.len() < 2000, "{}", why.len());
}

#[test]
fn a_condition_that_leaves_nothing_out_is_told() {
    let files = Files::new();
    let cities = [files.write("c.csv", "City,Units\nLyon,12\nKiel,60\nLund,5\n")];
    for condition in [
        "City != Lyon OR Units > 50",
        "City = Lyon or City = Kiel",
        "City != Lyon || Units > 50",
        "City = \"Lyon\" OR City = \"Kiel\"",
        "City = 'Lyon' or City = 'Kiel'",
    ] {
        let why = fails(&cities, &format!("sum=Units; where={condition}"));
        assert!(why.contains("there is no OR"), "{why}");
    }
    for (condition, sum, is_told) in [
        ("City != Lyon", 65, false),
        ("City != Lion", 77, true),
        ("City != Lyon or Kiel", 77, true),
        ("City != \"Lyon or Units > 5\"", 77, true),
    ] {
        let found = run(&cities, &format!("sum=Units; where={condition}"));
        assert_eq!(found.results[0].sum["Units"], json!(sum), "{condition}");
        let told = has(&found.notes, "leaves nothing out");
        assert_eq!(told, is_told, "{condition}: {found:?}");
    }
}

#[test]
fn groups_with_the_latest_days_come_first() {
    let files = Files::new();
    let days = "City,Day\nAarhus,2024-01-01\nBergen,2026-12-01\nCork,2026-11-01\n";
    let file = [files.write("days.csv", days)];
    let found = run(&file, "max=Day; by=City; limit=2");
    assert_eq!(
        values(&found),
        json!([["Bergen", 1, "2026-12-01"], ["Cork", 1, "2026-11-01"]])
    );
}

#[test]
fn a_cell_over_several_rows_changes_nothing_else() {
    let files = Files::new();
    // Beside a merged title, the last row is the total of all, and the first
    // one has the names.
    let page = "<table><tr><th>Title<th>Berth<th>Ships\
        <tr><td rowspan=4>All berths<td>B1<td>3<tr><td>B2<td>4<tr><td>B3<td>5\
        <tr><td>Total<td>12</table>";
    let found = run(&[files.write("total.html", page)], "sum=Ships");
    assert_eq!(values(&found), json!([[3, 12]]));
    assert!(has(&found.notes, "row 5 left out: a total"), "{found:?}");
    let page = "<table><tr><td>Income<td><td>Spent\
        <tr><td>Item<td>Amount<td rowspan=2>2336\
        <tr><td>Rent<td>2500<tr><td>Fees<td>1000<tr><td>Other<td>250</table>";
    let table = one(&files.write("budget.html", page));
    assert_eq!((table.header, table.count), (Some(2), 3), "{table:?}");
}

#[test]
fn a_row_with_one_cell_of_its_own_is_still_one() {
    let files = Files::new();
    let page = "<table><tr><th>Quay<th>Shift<th>Name<tr><td rowspan=3>North<td rowspan=2>Early\
        <td>Anna<tr><td>Bo<tr><td>Late<td>Cy<tr><td>South<td>Early<td>Dan</table>";
    let once = "Quay,Shift,Name\nNorth,Early,Anna\n,,Bo\n,Late,Cy\nSouth,Early,Dan\n";
    for (file, fill) in [
        (files.write("crew.html", page), ""),
        (files.write("crew.csv", once), "; fill=Quay; fill=Shift"),
    ] {
        let file = [file];
        let found = run(&file, &format!("by=Quay{fill}"));
        assert_eq!(values(&found), json!([["North", 3], ["South", 1]]));
        let found = run(&file, &format!("where=Name = Bo{fill}"));
        let row = "Quay: North | Shift: Early | Name: Bo";
        assert_eq!(found.matching[0].text, row);
    }
}

#[test]
fn a_name_that_is_written_once_can_be_for_the_rows_below() {
    let files = Files::new();
    let once = "Quay,Berth,Ships\nNorth,B1,3\n,B2,4\nSouth,B3,5\n,B4,6\n";
    let once = [files.write("once.csv", once)];
    // Nothing in the file says so. But it is told, and can be asked for.
    for asked in ["sum=Ships; by=Quay", "sum=Ships; where=Quay = North"] {
        let found = run(&once, asked);
        assert!(has(&found.notes, "Quay: empty in rows 3, 5"), "{found:?}");
    }
    let found = run(&once, "sum=Ships; by=Quay; fill=Quay");
    assert_eq!(values(&found), json!([["South", 2, 11], ["North", 2, 7]]));
    assert!(found.notes.is_empty(), "{found:?}");
    let found = run(&once, "sum=Ships; where=quay = north; fill=A");
    assert_eq!(values(&found), json!([[2, 7]]));
    assert!(fails(&once, "fill=Key; sum=Ships").contains("no column \"Key\""));
    let described = describe(&once, &what("fill=Key")).unwrap_err();
    assert!(described.to_string().contains("no column \"Key\""));

    // Totals stay what they are, and a row without a name below one is of none.
    let totals = "Quay,Berth,Ships\nNorth,B1,3\n,B2,4\nNorth total,,7\nSouth,B3,5\n,B4,6\n\
        South total,,11\n,,18\n";
    let totals = [files.write("totals.csv", totals)];
    let found = run(&totals, "sum=Ships; by=Quay; fill=Quay");
    assert_eq!(values(&found), json!([["South", 2, 11], ["North", 2, 7]]));
    assert!(has(&found.notes, "rows 4, 7, 8 left out: a total"));

    let averages = "Quay,Berth,Ships\nNorth,B1,3\n,B2,5\nNorth,Average,4\nSouth,B3,5\n,B4,7\n\
        South,Average,6\n";
    let averages = [files.write("averages.csv", averages)];
    for asked in ["sum=Ships", "sum=Ships; fill=Quay"] {
        let found = run(&averages, asked);
        assert_eq!(values(&found), json!([[4, 20]]), "{asked}");
        assert!(has(&found.notes, "rows 4, 7 left out: an average"));
    }

    // The names on each page, and a remark between empty rows, are no quays.
    let pages = "Quay,Berth,Ships\nNorth,B1,3\nQuay,Berth,Ships\n,B2,4\n,,\nRate:,1.15,\n,,\n\
        ,B5,1\nSouth,B3,5\n,B4,6\n";
    let pages = [files.write("pages.csv", pages)];
    let found = run(&pages, "sum=Ships; by=Quay; fill=Quay");
    assert_eq!(values(&found), json!([["South", 2, 11], ["North", 3, 8]]));

    // The year of an outline stands in a row of its own.
    let years = "Year,Quarter,Ships\n2024,,\n,Q1,3\n,Q2,4\n2025,,\n,Q1,5\n";
    let years = [files.write("years.csv", years)];
    let found = run(&years, "sum=Ships; where=Year = 2024");
    assert!(has(&found.notes, "Year: empty in rows 3, 4, 6"));
    let found = run(&years, "sum=Ships; where=Year = 2024; fill=Year");
    assert_eq!(values(&found), json!([[3, 7]]));

    // A remark on some rows, a price that is missing, and a name in each row
    // but one are none of that.
    let others = "Berth,Price,Quay,Remark\nB1,5,North,\nB2,,North,late\nB3,7,,\nB4,8,South,late\n";
    let others = [files.write("others.csv", others)];
    for asked in ["by=Remark", "by=Quay", "where=Price > 5"] {
        let found = run(&others, asked);
        assert!(!has(&found.notes, "`fill`"), "{asked}: {found:?}");
    }
}

#[test]
fn names_can_be_in_two_rows() {
    let files = Files::new();
    let names = |text: &str| -> Vec<String> {
        let table = one(&files.write("names.csv", text));
        table
            .columns
            .into_iter()
            .map(|column| column.name)
            .collect()
    };
    let rows = "North,3,30,4,40\nSouth,5,50,6,60\n";
    // The name of the first column is in the upper row.
    let plan = names(&format!("Quay,Plan,,Actual,\n,Ships,Fee,Ships,Fee\n{rows}"));
    let wanted = [
        "Quay",
        "Plan Ships",
        "Plan Fee",
        "Actual Ships",
        "Actual Fee",
    ];
    assert_eq!(plan, wanted);
    let three = names(&format!(
        ",2025,,,\n,May,,June,\nQuay,Ships,Fee,Ships,Fee\n{rows}"
    ));
    let wanted = ["Quay", "May Ships", "May Fee", "June Ships", "June Fee"];
    assert_eq!(three, wanted);
    // One name over two rows is no part of itself.
    let page = "<table><tr><th rowspan=3>Berth<th colspan=3>Quays<th colspan=3>Gates\
        <tr><th rowspan=2>Ships<th colspan=2>Shift<th rowspan=2>Ships<th colspan=2>Shift\
        <tr><th>Early<th>Late<th>Early<th>Late\
        <tr><td>B1<td>3<td>1<td>2<td>4<td>3<td>1<tr><td>B2<td>5<td>2<td>3<td>6<td>2<td>4</table>";
    let table = one(&files.write("names.html", page));
    let found: Vec<&str> = table.columns.iter().map(|c| c.name.as_str()).collect();
    let wanted = [
        "Berth",
        "Quays Ships",
        "Quays Shift Early",
        "Quays Shift Late",
        "Gates Ships",
        "Gates Shift Early",
        "Gates Shift Late",
    ];
    assert_eq!((table.header, table.count), (Some(3), 2), "{table:?}");
    assert_eq!(found, wanted);
    assert!(table.notes.is_empty(), "{table:?}");
    // Those that are written once are in one place only, and for no other.
    let three = names(
        ",Quays,,,Gates,,\n,Ships,Shift,,Ships,Shift,\nBerth,,Early,Late,,Early,Late\n\
        B1,3,1,2,4,3,1\nB2,5,2,3,6,2,4\n",
    );
    assert_eq!(three, wanted);
    let some = names("Quay,Berth,,2025,\n,,Units,Units,Fee\nNorth,B1,1,2,30\nSouth,B2,4,5,60\n");
    assert_eq!(some, ["Quay", "Berth", "Units (C)", "Units (D)", "Fee"]);
    // Columns that are empty until later make the first row the widest.
    let wide = "Quay,Plan,,Actual,,Notes,Status\n,Ships,Fee,Ships,Fee,,\nNorth,3,30,4,40,,\n\
        South,5,50,6,60,,\n";
    let table = one(&files.write("wide.csv", wide));
    assert_eq!((table.header, table.count), (Some(2), 2), "{table:?}");
    let found: Vec<&str> = table.columns.iter().map(|c| c.name.as_str()).collect();
    assert_eq!(found[..3], ["Quay", "Plan Ships", "Plan Fee"]);
    assert_eq!(found[5..], ["Notes", "Status"]);
    // But a remark in a column without a name is none.
    let table = one(&files.write(
        "late.csv",
        "City,Units,\nKiel,n/a,see mail\nLund,3,\nNice,5,\n",
    ));
    assert_eq!((table.header, table.count), (Some(1), 3), "{table:?}");
    // An empty row can be below them.
    let apart = names(&format!(
        "Rate:,1.15,,,\n,Plan,,Actual,\nQuay,Ships,Fee,Ships,Fee\n,,,,\n{rows}"
    ));
    assert_eq!(apart, plan);
    // What tells none apart is no part of the names.
    let title = names(&format!(
        "Harbour,2025,,,\nQuay,Ships,Fee,Ships,Fee\n{rows}"
    ));
    let wanted = ["Quay", "Ships (B)", "Fee (C)", "Ships (D)", "Fee (E)"];
    assert_eq!(title, wanted);
}

#[test]
fn what_the_file_does_not_have_is_said() {
    // Made by a program that leaves the results to Excel.
    let fees = [fixture("formulas.xlsx")];
    let found = run(&fees, "sum=Paid; sum=Ships");
    assert_eq!(values(&found), json!([[2, null, 7]]));
    let note = "every formula in it (2) has the result 0 or none";
    assert!(has(&found.notes, note), "{found:?}");
}

#[test]
fn notes_are_in_the_language_of_the_table() {
    let files = Files::new();
    let rent = "วันที่,รายการ,เงิน\n14 มี.ค. 2568,ค่าเช่า,\"฿1,200.50\"\n15 มี.ค. 2568,ค่าน้ำ,฿300\n\
        2 เม.ย. 2568,ค่าไฟ,ฟรี\n";
    let rent = [files.write("rent.csv", rent)];
    let found = run(&rent, "sum=เงิน; by=วันที่:month");
    assert_eq!(
        values(&found),
        json!([["2568-03", 2, 1500.5], ["2568-04", 1, null]])
    );
    let note = "\"เงิน\": not counted, being no number: row 4 (\"ฟรี\")";
    assert!(has(&found.notes, note), "{found:?}");
    assert!(fails(&rent, "sum=ค่า").contains("\"ค่า\": rent.csv has วันที่, รายการ"));
}

#[test]
fn hours_are_added_as_a_clock_counts() {
    let files = Files::new();
    let typed = "Shift,Start,Worked\nEarly,8:30,7:30\nLate,14:15,8:15\nWeek,9:00,26:00\n";
    let typed = files.write("hours.csv", typed);
    let sheets = ["xlsx", "xls", "ods"].map(|kind| fixture(&format!("hours.{kind}")));
    for file in sheets.into_iter().chain([typed]) {
        let file = [file];
        let found = run(&file, "sum=Worked; average=Worked; min=Start; max=Start");
        // 7:30 + 8:15 + 26:00
        assert_eq!(
            values(&found),
            json!([[3, "41:45", "13:55", "8:30", "14:15"]]),
            "{file:?}"
        );
        assert_eq!(found.units["Worked"], "h:mm");
        for (condition, rows) in [
            ("Start >= 9:00", 2),
            ("Worked = 8:15", 1),
            ("Worked > 8", 2),
            ("Start < 2:15 PM", 2),
        ] {
            let found = run(&file, &format!("where={condition}"));
            assert_eq!(found.rows, rows, "{file:?} {condition}");
        }
        let table = one(&file[0]);
        let worked = column(&table, "Worked").range.clone();
        assert_eq!(worked, Some((json!("7:30"), json!("26:00"))));
    }
    let days = run(&[fixture("hours.xlsx")], "max=Day");
    assert_eq!(values(&days), json!([[3, "2026-03-04 08:30:00"]]));
    // One long number is not the next, however near.
    let books = "ISBN,Price\n9780131103627,50\n9780131103628,80\n";
    let books = [files.write("books.csv", books)];
    for (condition, sum) in [
        ("ISBN = 9780131103627", 50),
        ("ISBN > 9780131103627", 80),
        ("ISBN != 9780131103627", 80),
    ] {
        let found = run(&books, &format!("sum=Price; where={condition}"));
        assert_eq!(values(&found), json!([[1, sum]]), "{condition}");
    }
    // The parts of a day and of one that a file has are a little off.
    for (condition, rows) in [
        ("Share <= 7", 1),
        ("Share > 7", 1),
        ("Share >= 29", 1),
        ("Share < 29%", 1),
        ("Start <= 8:20", 1),
        ("Start > 8:20", 1),
        ("Start < 8:20", 0),
    ] {
        let found = run(&[fixture("parts.xlsx")], &format!("where={condition}"));
        assert_eq!(found.rows, rows, "{condition}");
    }
    // From one hour to another is none.
    let shifts = "Worked\n7:30\n8:15\n9:00 AM - 5:00 PM\n";
    let found = run(&[files.write("shifts.csv", shifts)], "sum=Worked");
    assert_eq!(values(&found), json!([[3, "15:45"]]));
    assert!(has(&found.notes, "no number: row 4"), "{found:?}");
    // `8` beside `7:30` can be hours or days.
    let mixed = [files.write("mixed.csv", "Worked\n7:30\n8\n")];
    let why = fails(&mixed, "sum=Worked");
    assert!(why.contains("Worked contains :"), "{why}");
}

#[test]
fn tables_of_several_files_go_together() {
    let files = Files::new();
    let may = files.write("may.csv", "City,Units\nLyon,1\nKiel,2\n");
    let june = files.write("june.csv", "City,Units\nLyon,10\n");
    let other = files.write(
        "staff.html",
        "<table><tr><th>Name<th>Room<tr><td>Jo<td>7</table>",
    );
    let found = run(&[may, june, other], "sum=Units; by=City");
    assert_eq!(values(&found), json!([["Lyon", 2, 11], ["Kiel", 1, 2]]));
    assert_eq!(found.from.len(), 2);
    assert!(has(&found.notes, "from 2 tables"), "{found:?}");
    assert!(
        has(&found.notes, "staff.html, table 1 was not used"),
        "{found:?}"
    );
}
