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
        &[files.write("c.csv", "N\n9007199254740993\n1\n1e300\n-1e300\n")],
        "sum=N",
    );
    assert_eq!(found.results[0].rows, 4);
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
    // Lengths and weights in one column are no numbers of it.
    let sizes = "What,Size\nRope,5 m\nNet,7 kg\n";
    let found = run(&[files.write("sizes.csv", sizes)], "sum=Size");
    assert_eq!(values(&found), json!([[2, null]]));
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

    // What only looks like one stays: numbers in a row, and a firm of that name.
    let rows = "No,Units\n1,1\n2,2\n3,3\n6,6\n";
    let found = run(&[files.write("rows.csv", rows)], "sum=Units");
    assert_eq!(values(&found), json!([[4, 12]]));
    let firms = "Firm,Litres\nShell,10\nTotal,70\nAral,20\n";
    let found = run(&[files.write("firms.csv", firms)], "sum=Litres");
    assert_eq!(values(&found), json!([[3, 100]]));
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

    // Without one, columns go by their letters.
    let bare = files.write("bare.csv", "Kiel,3,1.5\nLund,4,2.5\n");
    let table = one(&bare);
    assert_eq!(table.header, None);
    assert_eq!(table.columns[2].name, "C");
    assert_eq!(values(&run(&[bare.clone()], "sum=C")), json!([[2, 4]]));
    // A person can say better.
    let found = run(&[bare], "sum=3; header=1");
    assert_eq!(values(&found), json!([[1, 4]]));

    // The same name twice.
    let twice = files.write("twice.csv", "City,Units,Units\nKiel,1,2\nLund,3,4\n");
    assert!(fails(&[twice.clone()], "sum=Units").contains("Units (B), Units (C)"));
    assert_eq!(values(&run(&[twice], "sum=Units (C)")), json!([[2, 6]]));
}

#[test]
fn rows_that_are_none_are_left_out() {
    let files = Files::new();
    let long = "City,Boats,Fee\nKiel,3,1\nCity,Boats,Fee\nLund,4,2\nPrices without tax,,\n";
    let long = files.write("long.csv", long);
    let found = run(&[long.clone()], "sum=Boats");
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

    let old = run(&[fixture("tolls.xls")], "sum=Toll; max=Since");
    assert_eq!(values(&old), json!([[1, 7.5, "1999-05-04"]]));
    let why = fails(&[fixture("tides.pdf")], "sum=Units");
    assert!(why.contains("PDF"), "{why}");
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
