//! The vectors of a record's pieces, kept from one recall to the next.
//!
//! Recall rescores its best candidates by their text, cut into pieces and
//! embedded (see [`QtcConfig`](crate::scoring::QtcConfig)). Running the model
//! over some twenty records takes longer than the rest of a recall together,
//! and the text rarely changes between two questions, so the vectors are kept
//! in the core file under the record's id.
//!
//! An entry starts with a fingerprint of what its vectors were made from: the
//! model and every piece exactly as it was embedded. An entry whose
//! fingerprint differs from what recall would embed now is passed over and
//! then replaced, so an edited record, another model or another piece size
//! needs no invalidation of its own.

use std::time::{Duration, Instant};

use sha2::{Digest, Sha256};

use crate::plugin::TextEmbedder;
use crate::record::RecordId;

/// Length of a [`fingerprint`].
const FINGERPRINT_LEN: usize = 32;

/// What a record's piece vectors are made from, as a hash.
pub(crate) type Fingerprint = [u8; FINGERPRINT_LEN];

/// A record whose pieces have no vectors kept for them yet: what to embed,
/// and what [`Axil::keep_piece_vectors`](crate::db::Axil::keep_piece_vectors)
/// needs to file the result.
#[derive(Debug, Clone)]
pub struct UnembeddedPieces {
    /// The record the pieces are cut from.
    pub id: RecordId,
    /// The pieces as they are embedded, in order.
    pub texts: Vec<String>,
    pub(crate) fingerprint: Fingerprint,
}

/// Hash of the model and the pieces it embeds. Each part is preceded by its
/// length, so no two lists of pieces run together into the same bytes.
pub(crate) fn fingerprint(model: &str, pieces: &[String]) -> Fingerprint {
    let mut hasher = Sha256::new();
    for part in std::iter::once(model).chain(pieces.iter().map(String::as_str)) {
        hasher.update((part.len() as u64).to_le_bytes());
        hasher.update(part.as_bytes());
    }
    hasher.finalize().into()
}

/// Whether a record's vectors are worth keeping: there are some, all of one
/// width and of finite numbers.
fn usable(vectors: &[Vec<f32>]) -> bool {
    let width = vectors.first().map_or(0, Vec::len);
    width > 0
        && vectors
            .iter()
            .all(|v| v.len() == width && v.iter().all(|x| x.is_finite()))
}

/// An entry's bytes: the fingerprint, then each vector's floats in order.
/// `None` when the vectors are not [`usable`].
pub(crate) fn encode(fingerprint: &Fingerprint, vectors: &[Vec<f32>]) -> Option<Vec<u8>> {
    if !usable(vectors) {
        return None;
    }
    let floats = vectors.iter().map(Vec::len).sum::<usize>();
    let mut bytes = Vec::with_capacity(FINGERPRINT_LEN + floats * 4);
    bytes.extend_from_slice(fingerprint);
    for x in vectors.iter().flatten() {
        bytes.extend_from_slice(&x.to_le_bytes());
    }
    Some(bytes)
}

/// Whether an entry was made from what `fingerprint` describes.
pub(crate) fn is_current(bytes: &[u8], fingerprint: &Fingerprint) -> bool {
    bytes.len() > FINGERPRINT_LEN && bytes.starts_with(fingerprint)
}

/// The vectors of an entry made from what `fingerprint` describes: one per
/// piece, each `width` floats. `None` for any other entry.
pub(crate) fn decode(
    bytes: &[u8],
    fingerprint: &Fingerprint,
    pieces: usize,
    width: usize,
) -> Option<Vec<Vec<f32>>> {
    if !is_current(bytes, fingerprint) {
        return None;
    }
    let floats = &bytes[FINGERPRINT_LEN..];
    if width == 0 || floats.len() != pieces.checked_mul(width)?.checked_mul(4)? {
        return None;
    }
    Some(
        floats
            .chunks_exact(width * 4)
            .map(|vector| {
                vector
                    .chunks_exact(4)
                    .map(|x| f32::from_le_bytes([x[0], x[1], x[2], x[3]]))
                    .collect()
            })
            .collect(),
    )
}

/// Embed these records' pieces in one batched call: for each record one vector
/// per piece, or `None` if its pieces fail to embed or give vectors that can't
/// be kept.
pub fn embed_pieces(
    embedder: &dyn TextEmbedder,
    records: &[UnembeddedPieces],
) -> Vec<Option<Vec<Vec<f32>>>> {
    let lists: Vec<&[String]> = records.iter().map(|r| r.texts.as_slice()).collect();
    let (embedded, _) = embed_lists(embedder, &lists, None);
    embedded
        .into_iter()
        .map(|vectors| vectors.filter(|vectors| usable(vectors)))
        .collect()
}

/// Embed several records' pieces, each record's in a list of its own. A list
/// that fails to embed comes back as `None`.
///
/// Without a deadline they go to the model together in one batched call; a
/// call per record cost up to a window of model runs per recall. One text
/// that fails to embed fails that whole call, so each list then gets its own,
/// and only a list that fails by itself is lost.
///
/// With a deadline each list gets its own call, shortest first, until the
/// next one might not be done in time: a call can't be cut short, and the pace
/// varies with what else the machine does, so there has to be time for twice
/// what the last one's pace suggests. The second value says whether every list
/// had its turn.
#[allow(clippy::type_complexity)]
pub(crate) fn embed_lists(
    embedder: &dyn TextEmbedder,
    lists: &[&[String]],
    deadline: Option<Instant>,
) -> (Vec<Option<Vec<Vec<f32>>>>, bool) {
    let embed = |texts: &[String]| {
        let refs: Vec<&str> = texts.iter().map(String::as_str).collect();
        embedder
            .embed_batch(&refs)
            .ok()
            .filter(|vectors| vectors.len() == refs.len())
    };
    let Some(deadline) = deadline else {
        let all = lists.concat();
        if all.is_empty() {
            return (Vec::new(), true);
        }
        let embedded = match embed(&all) {
            Some(vectors) => {
                let mut vectors = vectors.into_iter();
                lists
                    .iter()
                    .map(|list| Some(vectors.by_ref().take(list.len()).collect()))
                    .collect()
            }
            None => lists.iter().map(|list| embed(list)).collect(),
        };
        return (embedded, true);
    };

    let bytes = |list: &[String]| list.iter().map(String::len).sum::<usize>().max(1) as u32;
    let mut order: Vec<usize> = (0..lists.len()).collect();
    order.sort_by_key(|&at| bytes(lists[at]));
    let mut embedded = vec![None; lists.len()];
    let mut per_byte = Duration::ZERO;
    for at in order {
        let size = bytes(lists[at]);
        let start = Instant::now();
        if start + 2 * per_byte * size >= deadline {
            return (embedded, false);
        }
        embedded[at] = embed(lists[at]);
        // One that fails may fail at once, which says nothing about the next.
        if embedded[at].is_some() {
            per_byte = start.elapsed() / size;
        }
    }
    (embedded, true)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pieces(texts: &[&str]) -> Vec<String> {
        texts.iter().map(|t| t.to_string()).collect()
    }

    #[test]
    fn vectors_come_back_exactly_as_they_were_kept() {
        let print = fingerprint("m", &pieces(&["a", "b"]));
        let vectors = vec![
            vec![0.1f32, -2.5e-7, 3.0],
            vec![f32::MIN_POSITIVE, 0.0, -1.0],
        ];
        let bytes = encode(&print, &vectors).unwrap();
        assert_eq!(decode(&bytes, &print, 2, 3), Some(vectors));
    }

    #[test]
    fn an_entry_made_from_something_else_is_passed_over() {
        let print = fingerprint("m", &pieces(&["a", "b"]));
        let bytes = encode(&print, &[vec![1.0, 2.0], vec![3.0, 4.0]]).unwrap();
        for other in [
            fingerprint("other model", &pieces(&["a", "b"])),
            fingerprint("m", &pieces(&["a", "c"])),
            fingerprint("m", &pieces(&["ab"])),
            fingerprint("ma", &pieces(&["b"])),
        ] {
            assert!(!is_current(&bytes, &other));
            assert_eq!(decode(&bytes, &other, 2, 2), None);
        }
        // The right source, but not the shape the caller works with.
        assert_eq!(decode(&bytes, &print, 2, 3), None);
        assert_eq!(decode(&bytes, &print, 1, 2), None);
        assert_eq!(decode(&bytes[..bytes.len() - 1], &print, 2, 2), None);
        assert_eq!(decode(&[], &print, 0, 2), None);
    }

    #[test]
    fn unusable_vectors_are_not_kept() {
        let print = fingerprint("m", &pieces(&["a"]));
        assert!(encode(&print, &[]).is_none());
        assert!(encode(&print, &[vec![]]).is_none());
        assert!(encode(&print, &[vec![1.0], vec![1.0, 2.0]]).is_none());
        assert!(encode(&print, &[vec![1.0, f32::NAN]]).is_none());
    }

    /// Fails for "bad" and makes a vector of no use of "odd".
    struct Picky;

    impl TextEmbedder for Picky {
        fn embed(&self, text: &str) -> crate::Result<Vec<f32>> {
            match text {
                "bad" => Err(crate::AxilError::plugin("no")),
                "odd" => Ok(vec![f32::INFINITY, 0.0]),
                _ => Ok(vec![text.len() as f32, 1.0]),
            }
        }
    }

    #[test]
    fn a_record_that_can_not_be_embedded_costs_no_other_its_vectors() {
        let record = |texts: &[&str]| UnembeddedPieces {
            id: RecordId::new(),
            texts: pieces(texts),
            fingerprint: [0; FINGERPRINT_LEN],
        };
        let records = [
            record(&["a", "bcd"]),
            record(&["a", "bad"]),
            record(&["odd"]),
            record(&["ef"]),
        ];
        assert_eq!(
            embed_pieces(&Picky, &records),
            [
                Some(vec![vec![1.0, 1.0], vec![3.0, 1.0]]),
                None,
                None,
                Some(vec![vec![2.0, 1.0]]),
            ]
        );
    }
}
