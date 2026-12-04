//! The macOS app's `SpeechPunctuationServiceTests`.

use super::*;
use crate::postprocessing::language_code;

/// The reduced Italian and Japanese rules the macOS tests load.
fn test_rules(language: &str) -> Option<RuleSet> {
    let json = match language_code(language)?.as_str() {
        "it" => {
            r#"{
              "language": "it",
              "rules": [
                { "phrase": "punto interrogativo", "replacement": "?", "category": "punctuation" },
                { "phrase": "punto esclamativo", "replacement": "!", "category": "punctuation" },
                { "phrase": "aperta parentesi", "replacement": "(", "category": "brackets" },
                { "phrase": "chiusa parentesi", "replacement": ")", "category": "brackets" },
                { "phrase": "virgola", "replacement": ",", "category": "punctuation" }
              ],
              "verificationScenarios": []
            }"#
        }
        "ja" => {
            r#"{
              "language": "ja",
              "rules": [
                { "phrase": "句点", "replacement": "。", "category": "punctuation" },
                { "phrase": "読点", "replacement": "、", "category": "punctuation" },
                { "phrase": "疑問符", "replacement": "？", "category": "punctuation" },
                { "phrase": "コロン", "replacement": "：", "category": "punctuation" },
                { "phrase": "セミコロン", "replacement": "；", "category": "punctuation" },
                { "phrase": "かっこ開く", "replacement": "（", "category": "brackets" },
                { "phrase": "かっこ閉じる", "replacement": "）", "category": "brackets" },
                { "phrase": "鍵かっこ開く", "replacement": "「", "category": "quotes" },
                { "phrase": "鍵かっこ閉じる", "replacement": "」", "category": "quotes" }
              ],
              "verificationScenarios": []
            }"#
        }
        _ => return None,
    };
    RuleSet::from_json(json)
}

/// Full fallback with the test rules.
fn full(text: &str, language: &str) -> String {
    with_mode(text, language, Mode::Full)
}

fn selective(text: &str, language: &str) -> String {
    with_mode(text, language, Mode::Selective)
}

fn with_mode(text: &str, language: &str, mode: Mode) -> String {
    match test_rules(language) {
        Some(rules) => rules.normalize(text, mode),
        None => text.to_owned(),
    }
}

/// Full fallback with the bundled rules.
fn bundled(text: &str, language: &str) -> String {
    normalize(text, language, Mode::Full)
}

#[test]
fn repeated_normalization_keeps_language_rules_and_aliases_separate() {
    for _ in 0..3 {
        assert_eq!(full("ciao virgola mondo", "it-IT"), "ciao, mondo");
        assert_eq!(
            full("メモ 鍵かっこ開く 重要 鍵かっこ閉じる", "ja_JP"),
            "メモ「重要」"
        );
        assert_eq!(full("ciao virgola mondo", "it"), "ciao, mondo");
        assert_eq!(full("unchanged", "unknown"), "unchanged");
        assert_eq!(bundled("ciao virgola mondo", "it-IT"), "ciao, mondo");
        assert_eq!(bundled("unchanged", "unknown"), "unchanged");
    }
}

#[test]
fn long_whitespace_runs_preserve_mixed_script_spacing() {
    // The macOS test has line breaks in these runs too and joins the lines.
    let spaces = " \t".repeat(1000);
    assert_eq!(full(&format!("ciao{spaces}mondo"), "it"), "ciao mondo");
    assert_eq!(
        selective(&format!("ciao{spaces}mondo"), "it"),
        format!("ciao{spaces}mondo")
    );
    assert_eq!(
        full(&format!("メモ（{spaces}重要{spaces}）"), "ja"),
        "メモ（重要）"
    );
    assert_eq!(full(&format!("確認？{spaces}next"), "ja"), "確認？ next");

    // Linux addition: the line breaks of a long run stay.
    let lines = " \t\n".repeat(1000);
    let breaks = "\n".repeat(1000);
    assert_eq!(
        full(&format!("ciao{lines}mondo"), "it"),
        format!("ciao{breaks}mondo")
    );
    assert_eq!(
        selective(&format!("ciao{lines}mondo"), "it"),
        format!("ciao{lines}mondo")
    );
    assert_eq!(
        full(&format!("メモ（{lines}重要{lines}）"), "ja"),
        format!("メモ（{breaks}重要）{breaks}")
    );
    assert_eq!(
        full(&format!("確認？{lines}next"), "ja"),
        format!("確認？{breaks}next")
    );
}

// Linux addition: a line break stays where the text has it, and the spaces
// next to it go. Punctuation that attaches to the word before it goes
// before the line break. The macOS app makes each run of whitespace one
// space, so a spoken command joins the lines.
#[test]
fn line_breaks_stay_around_spoken_punctuation() {
    for (spoken, expected) in [
        ("ciao virgola\nmondo", "ciao,\nmondo"),
        ("ciao virgola \n mondo", "ciao,\nmondo"),
        ("ciao virgola\r\nmondo", "ciao,\r\nmondo"),
        ("ciao\nvirgola mondo", "ciao,\nmondo"),
        ("ciao virgola mondo\n\nsecondo", "ciao, mondo\n\nsecondo"),
        ("ciao virgola mondo\n", "ciao, mondo\n"),
        ("aperta parentesi\nciao chiusa parentesi", "(\nciao)"),
    ] {
        assert_eq!(selective(spoken, "it"), expected, "{spoken:?}");
    }
    assert_eq!(full("ciao\nmondo", "it"), "ciao\nmondo");
    assert_eq!(
        full("メモ\n鍵かっこ開く 重要 鍵かっこ閉じる", "ja"),
        "メモ\n「重要」"
    );
    assert_eq!(bundled("done period\nnext line", "en"), "done.\nnext line");
}

#[test]
fn bundled_english_rules_accept_us_and_uk_terms() {
    assert_eq!(bundled("warning exclamation point", "en"), "warning!");
    assert_eq!(bundled("warning exclamation mark", "en"), "warning!");
    assert_eq!(bundled("done period", "en"), "done.");
    assert_eq!(bundled("done full stop", "en"), "done.");
    assert_eq!(
        bundled("see open square bracket note close square bracket", "en"),
        "see [note]"
    );
    assert_eq!(
        bundled("see open bracket note close bracket", "en"),
        "see (note)"
    );
}

#[test]
fn bundled_english_rules_attach_spoken_quotes_and_hash_only_where_dictated() {
    assert_eq!(
        bundled("she said open quote hello there close quote period", "en"),
        "she said \"hello there\"."
    );
    assert_eq!(
        bundled("follow hashtag swift and hash sign ios", "en"),
        "follow #swift and #ios"
    );
    assert_eq!(bundled("follow #hashtag", "en"), "follow #hashtag");
    assert_eq!(bundled("follow @hashtag", "en"), "follow @hashtag");
    assert_eq!(
        bundled("C# is \"fine\" open quotes ok end quote", "en"),
        "C# is \"fine\" \"ok\""
    );
}

#[test]
fn italian_parentheses_commands_normalize_to_symbols() {
    assert_eq!(
        full("ciao aperta parentesi mondo chiusa parentesi", "it"),
        "ciao (mondo)"
    );
}

#[test]
fn italian_regional_language_code_uses_same_rules() {
    assert_eq!(full("ciao punto interrogativo", "it-IT"), "ciao?");
}

#[test]
fn unsupported_language_is_no_op() {
    assert_eq!(
        full("ciao aperta parentesi mondo", "en"),
        "ciao aperta parentesi mondo"
    );
    assert_eq!(
        bundled("ciao aperta parentesi mondo", "fr"),
        "ciao aperta parentesi mondo"
    );
    assert_eq!(bundled("hello comma world", ""), "hello comma world");
}

#[test]
fn word_boundaries_prevent_partial_matches() {
    assert_eq!(
        full("virgolare virgola puntuale", "it"),
        "virgolare, puntuale"
    );
}

#[test]
fn japanese_punctuation_commands_require_command_boundaries() {
    assert_eq!(
        full("今日はいい天気です 句点", "ja"),
        "今日はいい天気です。"
    );
    assert_eq!(
        full("今日はいい天気です句点", "ja"),
        "今日はいい天気です句点"
    );
    assert_eq!(full("予約は明日ですか 疑問符", "ja"), "予約は明日ですか？");
    assert_eq!(
        full("こんにちは 読点 よろしくお願いします", "ja-JP"),
        "こんにちは、よろしくお願いします"
    );
    assert_eq!(full("タイトル コロン 確認事項", "ja"), "タイトル：確認事項");
    assert_eq!(
        full("メモ かっこ開く 重要 かっこ閉じる", "ja"),
        "メモ（重要）"
    );
}

#[test]
fn japanese_punctuation_commands_remove_recognizer_inserted_spaces() {
    assert_eq!(
        full("こんにちは 読点 よろしくお願いします", "ja"),
        "こんにちは、よろしくお願いします"
    );
    assert_eq!(
        full("こんにちは 読点   よろしくお願いします", "ja"),
        "こんにちは、よろしくお願いします"
    );
    assert_eq!(
        full("メモ かっこ開く 重要 かっこ閉じる", "ja"),
        "メモ（重要）"
    );
}

#[test]
fn japanese_punctuation_preserves_space_before_latin_text() {
    assert_eq!(
        full("これは TypeWhisper 疑問符 next", "ja"),
        "これは TypeWhisper？ next"
    );
    assert_eq!(
        full("これは TypeWhisper 疑問符 2026", "ja"),
        "これは TypeWhisper？ 2026"
    );
    assert_eq!(
        full("これは TypeWhisper 疑問符 𠮷田さん", "ja"),
        "これは TypeWhisper？𠮷田さん"
    );
}

#[test]
fn japanese_punctuation_commands_avoid_common_word_substrings() {
    for text in [
        "句点の使い方を説明します",
        "疑問符の説明を確認します",
        "読点を入力する方法です",
        "読点は文の区切りです",
        "コロンの使い方を説明します",
        "コロンを説明します",
        "マイクロコロン",
        "セミコロンを入力する方法です",
        "疑問符号の説明を確認します",
        "コロンビアの予定を確認します",
        "かっこ開く方法を説明します",
        "鍵かっこ閉じる方法を説明します",
    ] {
        assert_eq!(full(text, "ja"), text);
    }
}

#[test]
fn japanese_longer_bracket_phrases_take_precedence() {
    assert_eq!(
        full("メモ 鍵かっこ開く 重要 鍵かっこ閉じる", "ja"),
        "メモ「重要」"
    );
    assert_eq!(
        full("メモ 鍵かっこ開く 重要 鍵かっこ閉じる", "ja-JP"),
        "メモ「重要」"
    );
}

#[test]
fn spacing_rules_handle_inline_and_closing_punctuation() {
    assert_eq!(
        full("ciao virgola mondo punto esclamativo", "it"),
        "ciao, mondo!"
    );
}

#[test]
fn selective_fallback_avoids_duplicate_punctuation_after_phrase() {
    assert_eq!(
        selective("come stai punto interrogativo?", "it"),
        "come stai?"
    );
}

#[test]
fn selective_fallback_avoids_duplicate_punctuation_before_phrase() {
    assert_eq!(
        selective("come stai? punto interrogativo", "it"),
        "come stai?"
    );
}

#[test]
fn selective_fallback_avoids_duplicate_japanese_punctuation_with_ascii_equivalents() {
    assert_eq!(
        selective("予約は明日ですか 疑問符?", "ja"),
        "予約は明日ですか?"
    );
    assert_eq!(
        selective("予約は明日ですか? 疑問符", "ja"),
        "予約は明日ですか?"
    );
}

#[test]
fn selective_fallback_keeps_repeated_explicit_punctuation_phrases() {
    assert_eq!(
        selective("punto interrogativo punto interrogativo", "it"),
        "??"
    );
}

#[test]
fn selective_fallback_keeps_text_without_commands() {
    assert_eq!(selective("Ciao , mondo ", "it"), "Ciao , mondo ");
    // As on macOS, a run of whitespace at the end becomes one space.
    assert_eq!(full("Ciao , mondo ", "it"), "Ciao, mondo ");
}

#[test]
fn removes_spaces_before_full_width_punctuation_only() {
    let remove = remove_spaces_before_full_width_punctuation;
    assert_eq!(remove("明日は晴れますか ？"), "明日は晴れますか？");
    assert_eq!(remove("すごい\t！ 本当です　。"), "すごい！ 本当です。");
    assert_eq!(remove("メモ「重要 」"), "メモ「重要」");
    assert_eq!(remove("確認？ next ?"), "確認？ next ?");
    assert_eq!(remove("一行目\n？"), "一行目\n？");
    assert_eq!(remove(" ？"), " ？");
}

#[test]
fn bundled_rules_give_their_verification_scenarios() {
    for language in ["de", "en", "it", "ja"] {
        let scenarios = scenarios(language);
        assert!(!scenarios.is_empty(), "{language}");
        for scenario in scenarios {
            assert_eq!(
                bundled(&scenario.spoken, language),
                scenario.expected,
                "{language}"
            );
        }
    }
    assert!(scenarios("fr").is_empty());
}

#[test]
fn bundled_german_rules() {
    assert_eq!(bundled("hallo komma welt punkt", "de-DE"), "hallo, welt.");
    assert_eq!(
        bundled("Wie geht es dir Fragezeichen", "de"),
        "Wie geht es dir?"
    );
    assert_eq!(bundled("Punktzahl", "de"), "Punktzahl");
}

#[test]
fn rule_sets_with_unknown_values_are_refused() {
    let with = |rule: &str| {
        RuleSet::from_json(&format!(
            r#"{{"language":"x","rules":[{rule}],"verificationScenarios":[]}}"#
        ))
        .is_some()
    };
    assert!(with(
        r#"{"phrase":"a","replacement":"b","category":"quotes"}"#
    ));
    assert!(!with(
        r#"{"phrase":"a","replacement":"b","category":"other"}"#
    ));
    assert!(!with(
        r#"{"phrase":"a","replacement":"b","category":"quotes","spacing":"both"}"#
    ));
    assert!(RuleSet::from_json(r#"{"language":"x","rules":[]}"#).is_none());
}

// Linux addition: where the engine may write punctuation itself, a one-word
// full stop that a lower-case word or a number follows is the noun. The
// macOS app writes "the trial. ends tomorrow".
#[test]
fn automatic_keeps_a_full_stop_word_inside_a_sentence() {
    let automatic = |text: &str, language: &str| normalize(text, language, Mode::Selective);
    for (text, language) in [
        ("the trial period ends tomorrow", "en"),
        ("class period 3 starts", "en"),
        ("mettiamo a punto il piano", "it"),
        ("Treffen um Punkt acht", "de"),
    ] {
        assert_eq!(automatic(text, language), text, "{language}: {text}");
    }
    assert_eq!(automatic("done period", "en"), "done.");
    assert_eq!(automatic("done period. Next", "en"), "done. Next");
    assert_eq!(automatic("done period Next one", "en"), "done. Next one");
    assert_eq!(
        automatic("she said open quote hello close quote period", "en"),
        "she said \"hello\"."
    );
    assert_eq!(automatic("va bene punto", "it"), "va bene.");
    // Explicit commands keep working.
    assert_eq!(automatic("done full stop and more", "en"), "done. and more");
    assert_eq!(automatic("trial period comma", "en"), "trial period,");
    // Fallback applies the rules everywhere, as on macOS.
    assert_eq!(
        bundled("the trial period ends tomorrow", "en"),
        "the trial. ends tomorrow"
    );
}

// Linux addition: what a rule wrote is no punctuation of the engine's for
// the rules after it. The macOS app writes one "." for "period full stop".
#[test]
fn commands_with_different_words_each_give_their_character() {
    for mode in [Mode::Full, Mode::Selective] {
        assert_eq!(normalize("period full stop", "en", mode), "..");
        assert_eq!(normalize("full stop period", "en", mode), "..");
        assert_eq!(
            normalize("wow exclamation point exclamation mark", "en", mode),
            "wow!!"
        );
        // The engine's own punctuation still counts once.
        assert_eq!(normalize("done period.", "en", mode), "done.");
        assert_eq!(normalize("done full stop.", "en", mode), "done.");
    }
}
