//! Loads a tokenizer from its `tokenizer.json`.
//!
//! The library reads that file into a tree of JSON values, copies the tree and
//! makes the model of the copy. For the 256,000 words and 580,000 merges of a
//! model of many languages that takes seconds, which each command would spend
//! before its first question. Here the words and merges are read as what they
//! are; the rest is left to the library.

use std::path::Path;

use ahash::AHashMap;
use serde::Deserialize;
use serde_json::{json, Map, Value};
use tokenizers::models::bpe::BPE;
use tokenizers::Tokenizer;

pub(super) fn load(path: &Path) -> Result<Tokenizer, String> {
    let failed = |e: &dyn std::fmt::Display| format!("failed to load tokenizer: {e}");
    let file = std::fs::read(path).map_err(|e| failed(&e))?;
    match directly(&file) {
        Some(tokenizer) => Ok(tokenizer),
        None => Tokenizer::from_bytes(file).map_err(|e| failed(&e)),
    }
}

#[derive(Deserialize)]
struct Whole {
    model: Model,
    #[serde(flatten)]
    rest: Map<String, Value>,
}

/// A model of byte pairs. One of another kind lacks the merges, and is small.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Model {
    #[serde(rename = "type")]
    kind: String,
    vocab: AHashMap<String, u32>,
    merges: Vec<(String, String)>,
    dropout: Option<f32>,
    unk_token: Option<String>,
    continuing_subword_prefix: Option<String>,
    end_of_word_suffix: Option<String>,
    #[serde(default)]
    fuse_unk: bool,
    #[serde(default)]
    byte_fallback: bool,
    #[serde(default)]
    ignore_merges: bool,
}

/// `None` where the file holds anything else than what is known here.
fn directly(file: &[u8]) -> Option<Tokenizer> {
    let Whole { model, mut rest } = serde_json::from_slice(file).ok()?;
    if model.kind != "BPE" || model.dropout.is_some() {
        return None;
    }
    // The library numbers the added tokens by the model it reads with them, so
    // it gets one with just these.
    let mut added = Map::new();
    for token in rest.get("added_tokens")?.as_array()? {
        let (word, id) = (token.get("content")?.as_str()?, token.get("id")?);
        if model.vocab.get(word).map(|id| u64::from(*id)) != id.as_u64() {
            return None;
        }
        added.insert(word.to_owned(), id.clone());
    }
    let stand_in = json!({ "type": "BPE", "vocab": added, "merges": [] });
    rest.insert("model".into(), stand_in);
    let mut tokenizer: Tokenizer = serde_json::from_value(Value::Object(rest)).ok()?;

    let mut bpe = BPE::builder()
        .vocab_and_merges(model.vocab, model.merges)
        .fuse_unk(model.fuse_unk)
        .byte_fallback(model.byte_fallback)
        .ignore_merges(model.ignore_merges);
    if let Some(token) = model.unk_token {
        bpe = bpe.unk_token(token);
    }
    if let Some(prefix) = model.continuing_subword_prefix {
        bpe = bpe.continuing_subword_prefix(prefix);
    }
    if let Some(suffix) = model.end_of_word_suffix {
        bpe = bpe.end_of_word_suffix(suffix);
    }
    tokenizer.with_model(bpe.build().ok()?);
    Some(tokenizer)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::vector::models::EmbeddingModel;

    const TEXTS: &[&str] = &[
        "",
        " ",
        "The quay opens at seven.",
        "  two  blanks\nand\t a line ",
        "1,250.75 % of 2025/26 — “quoted” e\u{301}te\u{301} ﬁne",
        "港は毎朝七時に開きます。船は春に塗ります。",
        "ท่าเรือเปิดทุกวันเวลาเจ็ดโมงเช้า",
        "Порт открывается в семь утра; يفتح الميناء كل يوم",
        "항구는 매일 아침 일곱 시에 문을 엽니다 🚢🏴‍☠️ \u{10FFFF}\u{0}",
        "<bos> <unused99> <pad></s>[CLS]",
        "let x = |y| y.iter().map(|z| z + 1).collect::<Vec<_>>();",
    ];

    fn same(one: &Tokenizer, other: &Tokenizer) {
        assert_eq!(one.get_vocab_size(true), other.get_vocab_size(true));
        for text in TEXTS {
            for special in [true, false] {
                let a = one.encode(*text, special).unwrap();
                let b = other.encode(*text, special).unwrap();
                assert_eq!(a.get_ids(), b.get_ids(), "{text:?}");
                assert_eq!(a.get_offsets(), b.get_offsets(), "{text:?}");
                assert_eq!(a.get_special_tokens_mask(), b.get_special_tokens_mask());
            }
        }
    }

    #[test]
    fn it_is_the_tokenizer_the_library_loads() {
        let file = json!({
            "version": "1.0",
            "truncation": null,
            "padding": null,
            "added_tokens": [
                {"id": 1, "content": "<bos>", "single_word": false, "lstrip": false,
                 "rstrip": false, "normalized": false, "special": true}
            ],
            "normalizer": {"type": "Replace", "pattern": {"String": " "}, "content": "▁"},
            "pre_tokenizer": null,
            "post_processor": null,
            "decoder": null,
            "model": {
                "type": "BPE", "dropout": null, "unk_token": "<unk>",
                "continuing_subword_prefix": null, "end_of_word_suffix": null,
                "fuse_unk": true, "byte_fallback": false, "ignore_merges": false,
                "vocab": {"<unk>": 0, "<bos>": 1, "t": 2, "h": 3, "e": 4, "▁": 5, "th": 6, "the": 7, "▁the": 8},
                "merges": [["t", "h"], ["th", "e"], ["▁", "the"]]
            }
        });
        let bytes = serde_json::to_vec(&file).unwrap();
        let direct = directly(&bytes).unwrap();
        same(&direct, &Tokenizer::from_bytes(&bytes).unwrap());
        let found = direct.encode("the the<bos>theo", false).unwrap();
        assert_eq!(found.get_ids(), [7, 8, 1, 7, 0]);

        // What isn't understood is the library's.
        let mut other = file.clone();
        other["model"]["new_thing"] = json!(1);
        assert!(directly(&serde_json::to_vec(&other).unwrap()).is_none());
        let mut other = file;
        other["added_tokens"][0]["id"] = json!(3);
        assert!(directly(&serde_json::to_vec(&other).unwrap()).is_none());
    }

    /// Every model that is installed here; in CI there may be none.
    #[test]
    fn installed_models_are_loaded_the_same() {
        for model in EmbeddingModel::built_in() {
            let Some(path) = model.model_dir().map(|dir| dir.join("tokenizer.json")) else {
                continue;
            };
            if path.exists() {
                let library = Tokenizer::from_file(&path).unwrap();
                same(&load(&path).unwrap(), &library);
            }
        }
    }
}
