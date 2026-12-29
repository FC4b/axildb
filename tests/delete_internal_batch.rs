//! Deleting many internal rows at once leaves every engine as deleting them
//! one by one does.

#![cfg(all(feature = "fts", feature = "graph", feature = "timeseries", feature = "vector"))]

use std::collections::BTreeSet;
use std::path::Path;

use axildb::{Axil, Direction, Record, RecordId};
use axildb::fts::AxilBuilderFtsExt;
use axildb::graph::AxilBuilderGraphExt;
use axildb::timeseries::{AxilBuilderTimeSeriesExt, TimeSeriesEngine};
use axildb::vector::AxilBuilderVectorExt;
use serde_json::json;

fn open(path: &Path) -> Axil {
    let builder = Axil::open(path)
        .with_vector(3)
        .unwrap()
        .with_graph_engine()
        .unwrap()
        .with_fts_engine()
        .unwrap()
        .with_timeseries_engine()
        .unwrap();
    axildb::vector::with_vector_spaces(builder).build().unwrap()
}

/// Six rows of an internal table, each embedded in both vector spaces and
/// linked to the next and to one note. Returns the rows and the note.
fn fill(db: &Axil) -> (Vec<RecordId>, RecordId) {
    let note = db
        .insert("notes", json!({"summary": "zebra note"}))
        .unwrap()
        .id;
    let rows: Vec<RecordId> = (0..6)
        .map(|i| {
            let text = format!("zebra row {i}");
            let row = db.insert("_derived", json!({"text": text})).unwrap();
            // An insert leaves the text of an internal row out.
            db.index_text(&row.id, "text", &text).unwrap();
            row.id
        })
        .collect();
    for id in rows.iter().chain([&note]) {
        db.add_vector(id, &[1.0, 0.0, 0.0]).unwrap();
        db.add_vector_in("side", id, &[1.0, 0.0]).unwrap();
    }
    for pair in rows.windows(2) {
        db.relate(&pair[0], "next", &pair[1], None).unwrap();
    }
    for id in &rows {
        db.relate(&note, "about", id, None).unwrap();
    }
    // An insert leaves internal rows out of the time index; this does not.
    db.backfill_timeseries().unwrap();
    (rows, note)
}

/// What each engine still holds, by the row's position in `rows` (6 is the
/// note), so that two databases compare.
fn state(db: &Axil, rows: &[RecordId], note: &RecordId) -> Vec<BTreeSet<usize>> {
    let place = |id: &RecordId| match rows.iter().position(|r| r == id) {
        Some(i) => i,
        None if id == note => rows.len(),
        None => panic!("unknown record {id}"),
    };
    let stored = db.list("_derived").unwrap().into_iter().map(|r| r.id);
    let text = db.search_text("zebra", 50).unwrap();
    let default_space = db.similar_to_vector(&[1.0, 0.0, 0.0], 50).unwrap();
    let side_space = db.similar_in("side", &[1.0, 0.0], 50).unwrap();
    let graph = db.graph_index_ref().unwrap();
    let ends = rows.iter().chain([note]).flat_map(|id| {
        let edges = graph.edges(id.clone(), None, Direction::Both).unwrap();
        edges.into_iter().flat_map(|e| [e.from, e.to])
    });
    vec![
        stored.map(|id| place(&id)).collect(),
        text.iter().map(|(r, _)| place(&r.id)).collect(),
        default_space.iter().map(|(r, _)| place(&r.id)).collect(),
        side_space.iter().map(|(r, _)| place(&r.id)).collect(),
        ends.map(|id| place(&id)).collect(),
        BTreeSet::from([graph.edge_count()]),
        BTreeSet::from([db.vector_spaces().unwrap()[0].count]),
        BTreeSet::from([db.vector_count().unwrap()]),
    ]
}

/// What is left in the engines of records that are gone. A search leaves
/// those out, so `state` can't show them.
fn orphans(path: &Path) -> [usize; 3] {
    let db = open(path);
    let found = [db.clean_orphaned_vectors(), db.clean_orphaned_fts()];
    let stored: usize = ["_derived", "notes"]
        .map(|table| db.list(table).unwrap().len())
        .iter()
        .sum();
    drop(db);
    let times = TimeSeriesEngine::open(path).unwrap().count();
    [found[0], found[1], times - stored]
}

#[test]
fn a_batch_leaves_what_single_deletes_leave() {
    let dir = tempfile::tempdir().unwrap();
    let one_by_one = dir.path().join("single.axil");
    let at_once = dir.path().join("batch.axil");
    // Once with the named vector space open in this handle, once not.
    for reopen in [false, true] {
        let mut ends = Vec::new();
        for (path, batch) in [(&one_by_one, false), (&at_once, true)] {
            let mut db = open(path);
            let (rows, note) = fill(&db);
            if reopen {
                drop(db);
                db = open(path);
            }
            let doomed = [&rows[0], &rows[2], &rows[3], &rows[5]].map(Clone::clone);
            if batch {
                let mut ids = doomed.to_vec();
                // Neither an id twice nor one without a record counts.
                ids.extend([doomed[0].clone(), RecordId::new()]);
                assert_eq!(db.delete_internal_batch(&ids).unwrap(), 4);
                assert_eq!(db.delete_internal_batch(&ids).unwrap(), 0);
            } else {
                for id in &doomed {
                    assert!(db.delete(id).unwrap());
                }
            }
            let left = state(&db, &rows, &note);
            assert_eq!(left[0], BTreeSet::from([1, 4]));
            assert_eq!(left[1], BTreeSet::from([1, 4, 6]));
            ends.push(left.clone());

            // The same after a restart, from the files alone.
            drop(db);
            assert_eq!(orphans(path), [0, 0, 0], "in a batch: {batch}");
            let db = open(path);
            assert_eq!(state(&db, &rows, &note), left);
            db.delete_internal_batch(&rows).unwrap();
            db.delete(&note).unwrap();
        }
        assert_eq!(ends[0], ends[1], "reopen: {reopen}");
    }
}

#[test]
fn a_replaced_row_keeps_its_edges_and_nothing_else() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("t.axil");
    let db = open(&path);
    let (rows, note) = fill(&db);
    let edges = db.graph_index_ref().unwrap().edge_count();
    let mut new: Vec<Record> = Vec::new();
    for id in &rows[..2] {
        let mut row = Record::new("_derived", json!({"text": "lion"}));
        row.id = id.clone();
        new.push(row);
    }
    new.push(Record::new("_derived", json!({"text": "lion, too"})));
    db.replace_internal_batch(&new).unwrap();

    let stored = |row: &Record| db.get(&row.id).unwrap().unwrap().data == row.data;
    assert!(new.iter().all(stored));
    let found = db.search_text("zebra", 50).unwrap();
    assert_eq!(found.len(), 5, "four rows and the note");
    // An insert does not index an internal row's text, nor does this, nor an
    // update.
    db.update(&new[0].id, new[0].data.clone()).unwrap();
    assert_eq!(db.search_text("lion", 50).unwrap().len(), 0);
    assert_eq!(db.vector_count(), Some(5));
    assert_eq!(db.vector_spaces().unwrap()[0].count, 5);
    assert_eq!(db.graph_index_ref().unwrap().edge_count(), edges);

    // A row that would change its table, or isn't internal, stops all of it.
    let mut other = new[0].clone();
    other.data = json!({"text": "tiger"});
    let mut moved = Record::new("_other", json!({}));
    moved.id = rows[2].clone();
    let twice = ["_derived", "_other"].map(|table| Record::new(table, json!({})));
    let [first, mut second] = twice;
    second.id = first.id.clone();
    let not_internal = Record::new("notes", json!({}));
    for wrong in [vec![moved], vec![not_internal], vec![first, second]] {
        let batch = [vec![other.clone()], wrong].concat();
        assert!(db.replace_internal_batch(&batch).is_err());
        assert!(stored(&new[0]));
        assert!(db.list("_other").unwrap().is_empty());
    }

    // Without the vectors at hand, they go when the store is next opened.
    drop(db);
    let db = Axil::open(&path)
        .with_graph_engine()
        .unwrap()
        .build()
        .unwrap();
    new[0].id = rows[5].clone();
    db.replace_internal_batch(&new[..1]).unwrap();
    drop(db);
    let db = open(&path);
    assert_eq!(db.vector_count(), Some(4));
    assert!(db.get(&note).unwrap().is_some());
}

#[test]
fn a_batch_refuses_records_outside_the_internal_tables() {
    let dir = tempfile::tempdir().unwrap();
    let db = open(&dir.path().join("t.axil"));
    let (rows, note) = fill(&db);
    let before = state(&db, &rows, &note);
    let err = db
        .delete_internal_batch(&[rows[0].clone(), note.clone()])
        .unwrap_err();
    assert!(err.to_string().contains("notes"), "{err}");
    assert_eq!(state(&db, &rows, &note), before);
}
