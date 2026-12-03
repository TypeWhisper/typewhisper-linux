//! Punctuation in one- or two-word dictations, as the Windows app's
//! `ShortUtterancePunctuationService`: with the setting off, "Hallo, Marco."
//! becomes "Hallo Marco".

use std::sync::OnceLock;

use regex::Regex;

const MAXIMUM_WORDS: usize = 2;

const GREETINGS: &str = "Hallo|Hello|Hi|Hey|Moin|Servus|Bonjour|Salut|Hola|Ciao|Olá|Ola|Hoi|Cześć|Ahoj|Hej|Hei|Moi|Привет|Здравствуйте|你好";

struct Patterns {
    word: Regex,
    greeting_comma: Regex,
    trailing_greeting_comma: Regex,
    trailing_punctuation: Regex,
}

fn patterns() -> &'static Patterns {
    static PATTERNS: OnceLock<Patterns> = OnceLock::new();
    PATTERNS.get_or_init(|| Patterns {
        // Combining marks belong to the letter before them, so decomposed
        // "Déjà" is one word as well.
        word: Regex::new(
            r"[\p{L}\p{N}][\p{L}\p{M}\p{N}]*(?:['’\-][\p{L}\p{N}][\p{L}\p{M}\p{N}]*)*",
        )
        .unwrap(),
        // The Windows pattern looks ahead for the next word; here it is
        // captured and written back.
        greeting_comma: Regex::new(&format!(
            r"(?i)^(\s*)({GREETINGS})\s*[,，、]\s*([\p{{L}}\p{{N}}])"
        ))
        .unwrap(),
        trailing_greeting_comma: Regex::new(&format!(r"(?i)^(\s*)({GREETINGS})\s*[,，、]\s*$"))
            .unwrap(),
        trailing_punctuation: Regex::new(r"\s*[.!?…。！？]+\s*$").unwrap(),
    })
}

/// The text without the greeting comma and the closing punctuation the
/// engine added, when it has one or two words and `keep` is off.
pub fn normalize(text: &str, keep: bool) -> String {
    if keep || text.trim().is_empty() || !is_short(text) {
        return text.to_owned();
    }
    let patterns = patterns();
    let text = patterns.greeting_comma.replace(text, "${1}${2} ${3}");
    let text = patterns.trailing_greeting_comma.replace(&text, "${1}${2}");
    patterns
        .trailing_punctuation
        .replace(&text, "")
        .into_owned()
}

fn is_short(text: &str) -> bool {
    let words = patterns().word.find_iter(text).count();
    (1..=MAXIMUM_WORDS).contains(&words)
}

#[cfg(test)]
mod tests {
    use super::normalize;

    /// The Windows app's `PostProcessingPipelineTests`.
    #[test]
    fn removes_model_punctuation_from_short_phrases_when_off() {
        for (raw, expected) in [
            ("Guten Morgen.", "Guten Morgen"),
            ("Guten Morgen!", "Guten Morgen"),
            ("Hallo, Marco.", "Hallo Marco"),
            ("Hallo Marco?", "Hallo Marco"),
            ("Hallo, Marco ?", "Hallo Marco"),
            ("Hallo,", "Hallo"),
        ] {
            assert_eq!(normalize(raw, false), expected, "{raw}");
        }
    }

    #[test]
    fn keeps_longer_sentences() {
        let sentence = "Heute besprechen wir die nächsten Schritte.";
        assert_eq!(normalize(sentence, false), sentence);
    }

    #[test]
    fn keeps_commas_after_other_words() {
        assert_eq!(normalize("Yes, please", false), "Yes, please");
        assert_eq!(normalize("Wait, what?", false), "Wait, what");
    }

    #[test]
    fn keeps_model_punctuation_when_on() {
        assert_eq!(normalize("Hallo, Marco.", true), "Hallo, Marco.");
    }

    #[test]
    fn handles_other_scripts_and_odd_input() {
        assert_eq!(normalize("你好，世界。", false), "你好 世界");
        assert_eq!(normalize("hello、", false), "hello");
        assert_eq!(normalize("Done…", false), "Done");
        assert_eq!(normalize("It's fine.", false), "It's fine");
        assert_eq!(normalize("Déjà vu.", false), "Déjà vu");
        assert_eq!(
            normalize("De\u{301}ja\u{300} vu.", false),
            "De\u{301}ja\u{300} vu"
        );
        assert_eq!(normalize("\u{301}.", false), "\u{301}.");
        assert_eq!(normalize("?!", false), "?!");
        assert_eq!(normalize("   ", false), "   ");
        assert_eq!(normalize("", false), "");
    }
}
