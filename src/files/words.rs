//! The words of a text, as they are looked for: without case and accents, and
//! in scripts that put no blank between words, as pairs of letters.
//!
//! The full-text index cuts a text at everything that is no letter. That
//! suits a language that parts its words; a Chinese or Thai sentence would be
//! one word nobody asks for. Its pairs of letters are found wherever they
//! stand.

use unicode_normalization::char::{decompose_canonical, is_combining_mark};
use unicode_normalization::UnicodeNormalization;

/// `text` for the index: its words, and pairs of letters, with blanks between.
pub(super) fn of(text: &str) -> String {
    let mut found = Words {
        text: String::with_capacity(text.len() + text.len() / 4),
        run: Vec::new(),
    };
    // First as one letter each, where there is one: `㎏` as `kg`, `Ｑ４` as
    // `Q4`, and Korean syllables whole.
    for c in text.nfkc() {
        if is_unparted(c) {
            found.run.push(c);
            continue;
        }
        if is_combining_mark(c) || is_sign_in_word(c) {
            continue;
        }
        found.end_run();
        if !c.is_alphanumeric() {
            found.end_word();
            continue;
        }
        decompose_canonical(c, |part| {
            if !is_combining_mark(part) {
                found.text.extend(part.to_lowercase());
            }
        });
    }
    found.end_run();
    found.text.truncate(found.text.trim_end().len());
    found.text
}

struct Words {
    text: String,
    /// Letters of a script without blanks, one after the other.
    run: Vec<char>,
}

impl Words {
    fn end_word(&mut self) {
        if !self.text.is_empty() && !self.text.ends_with(' ') {
            self.text.push(' ');
        }
    }

    fn end_run(&mut self) {
        if self.run.is_empty() {
            return;
        }
        self.end_word();
        let run = std::mem::take(&mut self.run);
        match run[..] {
            [one] => self.text.push(one),
            _ => {
                for two in run.windows(2) {
                    self.end_word();
                    self.text.extend(two);
                }
            }
        }
        self.end_word();
    }
}

/// Letters of scripts that write words together, or, as Korean, words with
/// their endings.
fn is_unparted(c: char) -> bool {
    matches!(c,
        '\u{0E01}'..='\u{0E30}' | '\u{0E32}'..='\u{0E33}' | '\u{0E40}'..='\u{0E46}' // Thai
        | '\u{0E81}'..='\u{0EB0}' | '\u{0EB2}'..='\u{0EB3}' | '\u{0EC0}'..='\u{0EC6}' // Lao
        | '\u{1000}'..='\u{102A}' | '\u{1780}'..='\u{17B3}' // Burmese, Khmer
        | '\u{3005}'..='\u{3007}' | '\u{3041}'..='\u{3096}' | '\u{30A1}'..='\u{30FA}' // Japanese
        | '\u{30FC}' | '\u{3400}'..='\u{4DBF}' | '\u{4E00}'..='\u{9FFF}' // and Chinese
        | '\u{F900}'..='\u{FAFF}' | '\u{20000}'..='\u{3FFFF}'
        | '\u{AC00}'..='\u{D7A3}') // Korean
}

/// Signs that can stand within a word and don't part it: the soft hyphen and
/// the joiners.
fn is_sign_in_word(c: char) -> bool {
    matches!(
        c,
        '\u{AD}' | '\u{200B}'..='\u{200D}' | '\u{2060}' | '\u{FEFF}' | '\u{0640}'
    )
}

#[cfg(test)]
mod tests {
    use super::of;

    #[test]
    fn case_and_accents_do_not_count() {
        assert_eq!(
            of("Résumé: ÜBER-Größe 1,250.00"),
            "resume uber große 1 250 00"
        );
        assert_eq!(of("re\u{301}sume\u{301}"), of("RÉSUMÉ"));
        assert_eq!(of("Ｑ４ ㎏ ﬁne co\u{AD}operate"), "q4 kg fine cooperate");
        assert_eq!(of("Отчёт за год"), "отчет за год");
        assert_eq!(of(" -- "), "");
    }

    #[test]
    fn vowel_signs_do_not_part_a_word() {
        assert_eq!(of("हिन्दी रिपोर्ट").split(' ').count(), 2);
        assert_eq!(of("تَقْرِير"), of("تقرير"));
        assert_eq!(of("שָׁלוֹם"), of("שלום"));
    }

    #[test]
    fn scripts_without_blanks_become_pairs() {
        assert_eq!(of("港は開く。A4の紙"), "港は は開 開く a4 の紙");
        assert_eq!(of("水"), "水");
        assert_eq!(of("서울에서 만나"), "서울 울에 에서 만나");
        // The same letters with and without tone marks.
        assert_eq!(of("ท่าเรือ"), of("ทาเรอ"));
        assert!(of("ปิดท่าเรือวันนี้").contains(&of("ท่าเรือ")));
    }

    #[test]
    fn words_of_a_question_are_words_of_the_text() {
        let text = of("รายงานประจำปี 2568 ของบริษัท");
        assert!(of("ประจำปี").split(' ').all(|two| text.contains(two)));
    }
}
