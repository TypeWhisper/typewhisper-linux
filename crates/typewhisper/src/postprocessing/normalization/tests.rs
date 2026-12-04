use super::*;

/// The macOS default: whole numbers from 10 on.
const DEFAULT: Option<u64> = Some(10);

fn langs(codes: &[&str]) -> Vec<String> {
    codes.iter().map(|code| (*code).to_owned()).collect()
}

/// `normalizeText(_:language:languageCandidates:)` of the macOS app.
fn text_in(text: &str, language: &str, candidates: &[&str], numbers: Option<u64>) -> String {
    let mut ordered = vec![language];
    ordered.extend_from_slice(candidates);
    normalize_text(text, &prioritized(None, &ordered), numbers)
}

fn text(text: &str, language: &str, numbers: Option<u64>) -> String {
    text_in(text, language, &[], numbers)
}

fn time(text: &str, codes: &[&str]) -> String {
    normalize_time_notation(text, &langs(codes))
}

fn dates(text: &str, codes: &[&str]) -> String {
    normalize_spoken_dates(text, &langs(codes))
}

#[test]
fn default_on_preserves_small_numbers_before_post_processing() {
    assert_eq!(
        text("I have two questions", "en", DEFAULT),
        "I have two questions"
    );
}

#[test]
fn dutch_locale_preserves_small_numbers_before_post_processing() {
    assert_eq!(
        text("ik heb twee vragen", "nl-NL", DEFAULT),
        "ik heb twee vragen"
    );
}

#[test]
fn off_skips_normalization() {
    assert_eq!(
        text("I have twenty three questions", "en", None),
        "I have twenty three questions"
    );
}

#[test]
fn later_language_candidate_normalizes_when_configured_language_does_not_match() {
    assert_eq!(
        text_in(
            "Set the value to twenty three",
            "de",
            &["de", "en"],
            DEFAULT
        ),
        "Set the value to 23"
    );
}

#[test]
fn language_fallback_after_polish_and_unsupported_languages() {
    for (spoken, candidates, expected) in [
        // Polish has a parser, so English text still falls back to English.
        (
            "Set the value to twenty three",
            ["pl", "en"],
            "Set the value to 23",
        ),
        // Polish shares "zero" with English but must not split an English decimal.
        ("zero point five", ["pl", "en"], "0.5"),
        ("zero point five and zero", ["pl", "en"], "0.5 and 0"),
        // Without a parser for the first language, English must not take over.
        (
            "ten soubor je důležitý",
            ["cs", "en"],
            "ten soubor je důležitý",
        ),
    ] {
        assert_eq!(
            normalize_text(spoken, &langs(&candidates), Some(0)),
            expected,
            "{candidates:?}: {spoken}"
        );
    }
}

#[test]
fn uses_later_configured_language_candidate() {
    let languages = languages(false, None, Some("de"), &langs(&["de", "en"]));
    assert_eq!(
        normalize_text("Set the value to twenty three", &languages, DEFAULT),
        "Set the value to 23"
    );
    assert_eq!(normalize_text("twenty three", &languages, DEFAULT), "23");
}

#[test]
fn polish_words_stay_unchanged_when_english_is_later_candidate() {
    let spoken = "ten dokument mam od dziesięciu dni, one też";
    let languages = languages(false, None, None, &langs(&["pl", "en"]));
    assert_eq!(normalize_text(spoken, &languages, Some(0)), spoken);
}

#[test]
fn detected_english_normalizes_with_polish_candidate() {
    let languages = languages(false, Some("en"), None, &langs(&["pl", "en"]));
    assert_eq!(
        normalize_text("Set the value to twenty three", &languages, DEFAULT),
        "Set the value to 23"
    );
}

#[test]
fn always_restores_small_number_normalization() {
    assert_eq!(text("one of my clients", "en", Some(0)), "1 of my clients");
}

#[test]
fn threshold_applies_to_each_text() {
    assert_eq!(
        text("Three, twenty-three, one hundred", "en", Some(100)),
        "Three, twenty-three, 100"
    );
    assert_eq!(
        text("Three, twenty-three", "en", Some(100)),
        "Three, twenty-three"
    );
    assert_eq!(text("one hundred", "en", Some(100)), "100");
}

// Linux addition: how the languages are ordered.

#[test]
fn orders_detected_then_configured_then_candidates_once_each() {
    assert_eq!(
        languages(
            false,
            Some("en-US"),
            Some("de_DE"),
            &langs(&["de", "fr", "EN"])
        ),
        langs(&["en", "de", "fr"])
    );
    assert_eq!(languages(false, None, None, &[]), Vec::<String>::new());
    assert_eq!(languages(false, Some(" "), None, &[]), Vec::<String>::new());
}

#[test]
fn detected_language_names_count_as_their_codes() {
    // Groq reports the detected language as "German", OpenAI as "german".
    for detected in ["German", "german"] {
        let languages = languages(false, Some(detected), None, &[]);
        assert_eq!(languages, langs(&["de"]));
        assert_eq!(
            normalize_text("Es kostet dreiundzwanzig Euro", &languages, DEFAULT),
            "Es kostet 23 Euro"
        );
        assert_eq!(
            normalize_time_notation("um 20.45 Uhr", &languages),
            "um 20:45 Uhr"
        );
    }
}

#[test]
fn an_unknown_detected_language_falls_back_to_the_configured_one() {
    let languages = languages(false, Some("Klingon"), Some("de"), &[]);
    assert_eq!(languages, langs(&["de"]));
    assert_eq!(
        normalize_text("Es kostet dreiundzwanzig Euro", &languages, DEFAULT),
        "Es kostet 23 Euro"
    );
}

#[test]
fn a_translation_is_normalized_as_english() {
    assert_eq!(
        languages(true, Some("de"), Some("de"), &langs(&["de"])),
        langs(&["en"])
    );
}

// German time notation (DIN 5008).

#[test]
fn german_time_notation_replaces_period_with_colon() {
    assert_eq!(
        time("Wir treffen uns um 20.45 Uhr", &["de"]),
        "Wir treffen uns um 20:45 Uhr"
    );
}

#[test]
fn german_time_notation_accepts_regional_code_and_letter_case() {
    assert_eq!(time("um 9.30 uhr", &["de-DE"]), "um 9:30 uhr");
    assert_eq!(time("09.00 UHR", &["de_DE"]), "09:00 UHR");
}

#[test]
fn german_time_notation_leaves_dotted_numbers_alone() {
    for text in [
        "Die Kosten betragen 20.450 Euro",
        "Termin am 19.04.2026",
        "Version 20.45.1 ist da",
        "Termin am 19.20.45 Uhr",
        "Er sagt 20.45. zurück",
    ] {
        assert_eq!(time(text, &["de"]), text);
    }
}

#[test]
fn german_time_notation_skips_invalid_times_and_partial_minutes() {
    for text in [
        "99.99 Uhr",
        "20.75 Uhr",
        "24.00 Uhr",
        "9.5 Uhr",
        "20.45",
        "Preis: 12.90",
    ] {
        assert_eq!(time(text, &["de"]), text);
    }
}

#[test]
fn time_notation_is_not_applied_to_other_languages() {
    let text = "Meeting um 20.45 Uhr";
    assert_eq!(time(text, &["en"]), text);
    assert_eq!(time(text, &[]), text);
}

#[test]
fn time_notation_does_not_rewrite_spelled_out_times() {
    assert_eq!(time("Zwanzig Uhr 45", &["de"]), "Zwanzig Uhr 45");
}

#[test]
fn time_notation_requires_word_boundary_after_uhr() {
    for text in [
        "Der Vortrag beginnt um 12.50 Uhren",
        "Die 20.45 Uhrzeit ist falsch",
        "Sein 9.30 Uhrwerk tickt laut",
    ] {
        assert_eq!(time(text, &["de"]), text);
    }
    // Uhr followed by punctuation or the end still rewrites.
    assert_eq!(
        time("Treffen um 20.45 Uhr.", &["de"]),
        "Treffen um 20:45 Uhr."
    );
}

#[test]
fn time_notation_rewrites_time_ranges() {
    assert_eq!(
        time("von 9.00 bis 17.00 Uhr", &["de"]),
        "von 9:00 bis 17:00 Uhr"
    );
    assert_eq!(
        time("zwischen 14.30 und 15.00 Uhr", &["de"]),
        "zwischen 14:30 und 15:00 Uhr"
    );
    assert_eq!(
        time("Sprechstunde 9.00-17.00 Uhr", &["de"]),
        "Sprechstunde 9:00-17:00 Uhr"
    );
    assert_eq!(
        time("Sprechstunde 9.00–17.00 Uhr", &["de"]),
        "Sprechstunde 9:00–17:00 Uhr"
    );
    // A range without Uhr stays untouched.
    assert_eq!(time("von 9.00 bis 17.00", &["de"]), "von 9.00 bis 17.00");
}

#[test]
fn time_notation_applies_through_normalize_text_when_number_normalization_is_off() {
    assert_eq!(
        text("Wir treffen uns um 20.45 Uhr", "de", None),
        "Wir treffen uns um 20:45 Uhr"
    );
}

// Linux addition: the edges of the hand-written matcher.

#[test]
fn time_notation_handles_text_around_the_time() {
    assert_eq!(time("20.45 Uhr", &["de"]), "20:45 Uhr");
    assert_eq!(time("(um 8.15\tUhr)", &["de"]), "(um 8:15\tUhr)");
    assert_eq!(
        time("um 8.15 Uhr und um 23.59 Uhr", &["de"]),
        "um 8:15 Uhr und um 23:59 Uhr"
    );
    assert_eq!(time("Größe 1.20 Uhr ä", &["de"]), "Größe 1:20 Uhr ä");
    assert_eq!(time("um 8.15 Uhrß", &["de"]), "um 8.15 Uhrß");
    assert_eq!(time("bis 17.00", &["de"]), "bis 17.00");
    assert_eq!(time("9.00 bis", &["de"]), "9.00 bis");
}

// English spoken dates.

#[test]
fn spoken_dates_normalize_month_and_day_phrases() {
    assert_eq!(text("July twenty eighth", "en", DEFAULT), "July 28");
    assert_eq!(text("May twenty third", "en", DEFAULT), "May 23");
    assert_eq!(text("June first", "en", DEFAULT), "June 1");
    // Cardinals after a month are counts, not dates: only ordinals convert.
    assert_eq!(text("January two", "en", DEFAULT), "January two");
}

#[test]
fn spoken_dates_leave_cardinal_counts_alone() {
    for spoken in [
        "In July two people left",
        "May one of you help?",
        "Sep second half",
        "Tell Jan one thing",
    ] {
        assert_eq!(text(spoken, "en", DEFAULT), spoken);
    }
    // "fifteen" is a count: the number words become 15, but no ordinal day.
    assert_eq!(
        text("In June fifteen engineers joined", "en", DEFAULT),
        "In June 15 engineers joined"
    );
}

#[test]
fn spoken_dates_require_numeric_day_after_abbreviated_month() {
    // `Jan` is a first name too: only a numeric day makes it a date.
    assert_eq!(text("Ask Jan first", "en", DEFAULT), "Ask Jan first");
    assert_eq!(text("Jan 5", "en", DEFAULT), "Jan 5");
    assert_eq!(text("Jan. 5th", "en", DEFAULT), "Jan. 5");
}

#[test]
fn spoken_dates_recognize_digit_and_word_day_forms() {
    assert_eq!(dates("December 25th", &["en"]), "December 25");
    assert_eq!(dates("March 31st", &["en"]), "March 31");
    assert_eq!(dates("April ninth", &["en"]), "April 9");
    assert_eq!(dates("July twenty-first", &["en"]), "July 21");
    assert_eq!(dates("Sept 1st", &["en"]), "Sept 1");
    assert_eq!(dates("jun 3rd", &["en"]), "jun 3");
}

#[test]
fn spoken_dates_convert_inside_sentences() {
    assert_eq!(
        dates("meet me July 28th at noon and August first", &["en"]),
        "meet me July 28 at noon and August 1"
    );
    // `first at` is not a day, but `first` on its own is.
    assert_eq!(dates("June first at noon", &["en"]), "June 1 at noon");
}

#[test]
fn spoken_dates_are_idempotent() {
    for text in ["July 28", "August 1", "February 30", "Jul 07"] {
        assert_eq!(dates(text, &["en"]), text);
    }
    let once = dates("October 3rd", &["en"]);
    assert_eq!(dates(&once, &["en"]), once);
}

#[test]
fn spoken_dates_leave_non_dates_alone() {
    for text in [
        "first, let's start",
        "the eighth day",
        "July 2026",
        "July 32nd",
        "December 100th",
        "April showers",
        "07/28/2026",
        "next Tuesday",
        // Not a real calendar day.
        "February thirtieth",
        // Hyphenated compounds are not dates.
        "In May one-on-one meetings dropped",
        "May first-rate service",
        // The month-day gap never crosses a newline.
        "Report for July\n12 items shipped",
    ] {
        assert_eq!(dates(text, &["en"]), text);
    }
}

#[test]
fn spoken_dates_do_not_consume_following_month() {
    // A rejected `may June` match must not eat `June`.
    assert_eq!(dates("we may June first", &["en"]), "we may June 1");
}

#[test]
fn spoken_dates_require_capitalized_may_and_march() {
    assert_eq!(
        dates("you may first try again", &["en"]),
        "you may first try again"
    );
    assert_eq!(
        dates("they march third into battle", &["en"]),
        "they march third into battle"
    );
    assert_eq!(dates("May first", &["en"]), "May 1");
    assert_eq!(dates("March fifteenth", &["en"]), "March 15");
}

#[test]
fn spoken_dates_skip_other_languages() {
    assert_eq!(dates("July twenty eighth", &["de"]), "July twenty eighth");
    assert_eq!(dates("July twenty eighth", &[]), "July twenty eighth");
}

#[test]
fn spoken_dates_follow_number_normalization_setting() {
    assert_eq!(text("July 28th", "en", None), "July 28th");
}

// Linux addition: a possessive or a tab.

#[test]
fn spoken_dates_keep_possessives_and_join_with_one_space() {
    assert_eq!(dates("July 4th's parade", &["en"]), "July 4th's parade");
    assert_eq!(
        dates("July 4th\u{2019}s parade", &["en"]),
        "July 4th\u{2019}s parade"
    );
    assert_eq!(dates("July 4th at noon", &["en"]), "July 4 at noon");
    assert_eq!(dates("July\t4th", &["en"]), "July 4");
}

// Linux addition: at the start of a sentence, "May" with a day in words is
// a date only where the phrase ends or a word that dates take follows. The
// macOS app writes "May 1 impressions".
#[test]
fn spoken_dates_read_may_at_a_sentence_start_from_what_follows() {
    for (spoken, expected) in [
        (
            "May first impressions guide us?",
            "May first impressions guide us?",
        ),
        (
            "Well. May first impressions count",
            "Well. May first impressions count",
        ),
        ("May first at noon works", "May 1 at noon works"),
        ("May first is a holiday", "May 1 is a holiday"),
        ("May first.", "May 1."),
        ("May first", "May 1"),
        ("We meet on May first", "We meet on May 1"),
        ("May 1st impressions", "May 1 impressions"),
        ("July first impressions", "July 1 impressions"),
    ] {
        assert_eq!(dates(spoken, &["en"]), expected, "{spoken}");
    }
}

// Linux addition: a range whose end has its colon already gets one at the
// start too. The macOS app leaves "9.00".
#[test]
fn time_ranges_accept_an_end_with_a_colon() {
    assert_eq!(
        time("von 9.00 bis 17:00 Uhr", &["de"]),
        "von 9:00 bis 17:00 Uhr"
    );
    assert_eq!(time("9.00-17:00 Uhr", &["de"]), "9:00-17:00 Uhr");
    assert_eq!(time("von 9.00 bis 17:00", &["de"]), "von 9.00 bis 17:00");
    assert_eq!(
        time("von 9.00 bis 17:75 Uhr", &["de"]),
        "von 9.00 bis 17:75 Uhr"
    );
}
