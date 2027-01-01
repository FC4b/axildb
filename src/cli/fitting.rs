//! Which memories are worth their tokens beside a prompt.
//!
//! A recall gives the nearest records to any text, also to "yes, go on". Nobody
//! asked for the ones beside a prompt, and they stay in the conversation: every
//! later request reads them again. So they have to fit, not only to be nearest.

use axildb::scoring::RecallResult;

/// The least similarity to a prompt in English. Of the records a prompt finds in
/// the memories of another project, where none can fit, three in five lie below.
const LEAST: f32 = 0.62;

/// The same for a prompt that could be in another language. To the default model,
/// which learned English, it lies further from memories in English that fit it.
const LEAST_OTHER_LANGUAGE: f32 = 0.55;

/// How much less similar than the best memory another one may be.
const BEHIND_BEST: f32 = 0.06;

/// The model that the limits were measured with, its smaller export included. The
/// similarities of another one can all lie above them, or below.
const MEASURED_MODEL: &str = "bge-small-en-v1.5";

/// Keep what is a memory. `git log` has the commits, and they hardly ever say what
/// a prompt needs. Code comes from a search of its own.
pub(crate) fn keep_memories(found: &mut Vec<RecallResult>) {
    found.retain(|hit| hit.record.table != "commits" && !hit.record.table.starts_with("_idx_"));
}

/// Keep the memories in `found` that fit `prompt`. `model` is the identity of the
/// model that compared them.
pub(crate) fn keep_fitting(found: &mut Vec<RecallResult>, prompt: &str, model: Option<&str>) {
    if !model.is_some_and(|model| model.starts_with(MEASURED_MODEL)) {
        return;
    }
    let best = found.iter().map(similarity).fold(0.0, f32::max);
    // Without vectors there is nothing to go by.
    if best <= 0.0 {
        return;
    }
    let least = if is_english(prompt) {
        LEAST
    } else {
        LEAST_OTHER_LANGUAGE
    };
    let least = least.max(best - BEHIND_BEST);
    found.retain(|hit| similarity(hit) >= least);
}

/// How similar `hit` is to the prompt. Zero when the vectors didn't find it.
fn similarity(hit: &RecallResult) -> f32 {
    let mut signals = hit.explanation.signals.iter();
    let found = signals.find(|(name, _)| name == "vector_similarity");
    found.map_or(0.0, |(_, value)| *value)
}

/// Whether `text` has a word that is common in English and not a word of another
/// large language, as "to", "is", "for" and "we" are.
fn is_english(text: &str) -> bool {
    const WORDS: [&str; 41] = [
        "and", "are", "can", "could", "did", "does", "don", "from", "has", "have", "how", "it",
        "its", "not", "please", "should", "that", "the", "then", "there", "these", "they", "this",
        "those", "what", "when", "where", "which", "who", "why", "with", "would", "yes", "you",
        "your", "our", "because", "about", "after", "before", "again",
    ];
    text.split(|c: char| !c.is_alphabetic())
        .any(|word| WORDS.iter().any(|known| word.eq_ignore_ascii_case(known)))
}

#[cfg(test)]
mod tests {
    use super::*;
    use axildb::scoring::ScoreExplanation;

    const MODEL: Option<&str> = Some("bge-small-en-v1.5 Cls 512 \"\"");

    fn hit(table: &str, similarity: Option<f32>) -> RecallResult {
        let signals = similarity.map(|s| ("vector_similarity".to_string(), s));
        RecallResult {
            record: axildb::Record::new(table, serde_json::json!({"summary": "s"})),
            score: 0.6,
            explanation: ScoreExplanation::new(signals.into_iter().collect(), String::new()),
        }
    }

    /// The similarities that stay of decisions with `similarities`.
    fn kept(similarities: &[f32], prompt: &str, model: Option<&str>) -> Vec<f32> {
        let hits = similarities.iter().map(|s| hit("decisions", Some(*s)));
        let mut hits: Vec<RecallResult> = hits.collect();
        keep_fitting(&mut hits, prompt, model);
        hits.iter().map(similarity).collect()
    }

    #[test]
    fn only_memories_that_fit_stay() {
        let why = "why does the total differ by a cent?";
        assert!(kept(&[0.61, 0.6, 0.5], why, MODEL).is_empty());
        assert_eq!(kept(&[0.66, 0.7, 0.63], why, MODEL), [0.66, 0.7]);
        // All are as near as the best one.
        assert_eq!(kept(&[0.8, 0.79, 0.76], why, MODEL), [0.8, 0.79, 0.76]);
        assert!(kept(&[], why, MODEL).is_empty());
    }

    #[test]
    fn a_prompt_in_another_language_needs_less() {
        for prompt in [
            "Warum weicht die Rechnungssumme um einen Cent ab?",
            "¿por qué el total de la factura difiere en un céntimo?",
            "onde encontro o backup da noite passada?",
            "請求書の合計が1セントずれるのはなぜ？",
            "ทำไมยอดรวมในใบแจ้งหนี้ต่างกันหนึ่งเซนต์",
        ] {
            assert!(!is_english(prompt), "{prompt}");
            assert_eq!(kept(&[0.6, 0.57, 0.5], prompt, MODEL), [0.6, 0.57]);
        }
        assert!(is_english("What's next?") && is_english("Please merge"));
    }

    #[test]
    fn without_a_measure_the_order_of_the_recall_stays() {
        assert_eq!(kept(&[0.3, 0.2], "why is it slow?", None), [0.3, 0.2]);
        assert_eq!(kept(&[0.3], "why is it slow?", Some("bge-m3 Cls")), [0.3]);
        let mut by_words = vec![hit("errors", None), hit("errors", Some(0.0))];
        keep_fitting(&mut by_words, "why is it slow?", MODEL);
        assert_eq!(by_words.len(), 2);
    }

    #[test]
    fn commits_and_code_are_no_memories() {
        let mut hits = vec![
            hit("commits", Some(0.9)),
            hit("_idx_code_proxies", Some(0.85)),
            hit("context", Some(0.7)),
        ];
        keep_memories(&mut hits);
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].record.table, "context");
    }
}
