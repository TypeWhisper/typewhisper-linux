//! Numbers, English dates and German clock times: a port of
//! `TranscriptionNormalizationService` in the macOS app.

use std::collections::HashSet;
use std::sync::LazyLock;

use regex::Regex;

use super::{language_code, numbers};

/// The languages to normalize a dictation's text for, the likeliest first:
/// the one the engine detected, then the one asked for, then the other
/// selected ones. A translation is in English.
pub fn languages(
    translate: bool,
    detected: Option<&str>,
    configured: Option<&str>,
    candidates: &[String],
) -> Vec<String> {
    if translate {
        return vec!["en".to_owned()];
    }
    let mut ordered: Vec<&str> = configured.into_iter().collect();
    ordered.extend(candidates.iter().map(String::as_str));
    prioritized(detected, &ordered)
}

/// The language codes of `primary` and `candidates`, once each.
fn prioritized(primary: Option<&str>, candidates: &[&str]) -> Vec<String> {
    let mut result: Vec<String> = Vec::new();
    for language in primary.into_iter().chain(candidates.iter().copied()) {
        if let Some(code) = language_code(language)
            && !result.contains(&code)
        {
            result.push(code);
        }
    }
    result
}

/// Numbers to digits when `numbers` holds the smallest whole number to
/// convert, English dates with them, and German clock times in any case.
pub fn normalize_text(text: &str, languages: &[String], numbers: Option<u64>) -> String {
    let text = match numbers {
        Some(minimum_value) => {
            let numbered = normalize_number_words(text, languages, minimum_value);
            normalize_spoken_dates(&numbered, languages)
        }
        None => text.to_owned(),
    };
    normalize_time_notation(&text, languages)
}

/// The first language whose number words change the text wins.
fn normalize_number_words(text: &str, languages: &[String], minimum_value: u64) -> String {
    let mut earlier_language_words: HashSet<String> = HashSet::new();
    let candidates: Vec<&str> = languages.iter().map(String::as_str).collect();
    for language in prioritized(None, &candidates) {
        // A language without a number parser may be the one that was spoken,
        // so a later candidate must not reinterpret its words (Czech "ten"
        // means "this", not 10).
        if !numbers::supports(&language) {
            break;
        }
        let normalized =
            numbers::normalize(text, &language, minimum_value, &earlier_language_words);
        if normalized != text {
            return normalized;
        }
        earlier_language_words.extend(
            numbers::ordinary_words(&language)
                .iter()
                .map(|word| (*word).to_owned()),
        );
    }
    text.to_owned()
}

/// Rewrites German clock times with a period between hour and minutes, such
/// as `20.45 Uhr`, to the colon of DIN 5008: `20:45 Uhr`.
///
/// Only a time right in front of the word `Uhr` counts, and only with a valid
/// hour and two-digit minutes. Dates (`19.04.2026`), thousands (`20.450`),
/// versions and decimals stay, and so do words that only start with `Uhr`
/// (`Uhren`, `Uhrzeit`). A range joined by `bis`, `und`, `-` or `–` is
/// rewritten on both sides: `von 9.00 bis 17.00 Uhr`, also where the end
/// has its colon already, which the macOS app leaves.
///
/// This does not depend on the number setting: turning spoken numbers off
/// must not bring back a separator that DIN 5008 calls wrong.
pub fn normalize_time_notation(text: &str, languages: &[String]) -> String {
    if text.is_empty()
        || !languages
            .iter()
            .any(|language| language_code(language).as_deref() == Some("de"))
    {
        return text.to_owned();
    }
    let ranges = rewrite_clock_times(text, true);
    rewrite_clock_times(&ranges, false)
}

/// Replaces the period of each `H.MM` that no digit or period precedes and
/// that `Uhr` follows, or with `range`, that another such time and `Uhr`
/// follow.
fn rewrite_clock_times(text: &str, range: bool) -> String {
    let indices: Vec<(usize, char)> = text.char_indices().collect();
    let chars: Vec<char> = indices.iter().map(|(_, c)| *c).collect();
    let mut result = String::with_capacity(text.len());
    let mut copied = 0;
    let mut index = 0;
    while index < chars.len() {
        let free = index == 0 || !(chars[index - 1].is_ascii_digit() || chars[index - 1] == '.');
        if free
            && let Some(period) = clock_time(&chars, index, &['.'])
            && (if range {
                range_follows(&chars, period + 3)
            } else {
                uhr_follows(&chars, period + 3)
            })
        {
            let offset = indices[period].0;
            result.push_str(&text[copied..offset]);
            result.push(':');
            copied = offset + 1;
            index = period + 3;
            continue;
        }
        index += 1;
    }
    result.push_str(&text[copied..]);
    result
}

/// The position of the separator when an hour from 0 to 23 starts at
/// `start`, followed by one of `separators` and minutes from 00 to 59.
fn clock_time(chars: &[char], start: usize, separators: &[char]) -> Option<usize> {
    let separator_at = |index: usize| chars.get(index).is_some_and(|c| separators.contains(c));
    let first = *chars.get(start)?;
    if !first.is_ascii_digit() {
        return None;
    }
    let period = if separator_at(start + 1) {
        start + 1
    } else {
        let second = *chars.get(start + 1)?;
        let two_digits = (matches!(first, '0' | '1') && second.is_ascii_digit())
            || (first == '2' && ('0'..='3').contains(&second));
        if !two_digits || !separator_at(start + 2) {
            return None;
        }
        start + 2
    };
    let minutes = chars
        .get(period + 1)
        .is_some_and(|c| ('0'..='5').contains(c))
        && chars.get(period + 2).is_some_and(char::is_ascii_digit);
    minutes.then_some(period)
}

fn skip_blanks(chars: &[char], mut index: usize) -> usize {
    while chars.get(index).is_some_and(|c| *c == ' ' || *c == '\t') {
        index += 1;
    }
    index
}

/// Whether `word` follows at `index`, in any case.
fn word_at(chars: &[char], index: usize, word: &str) -> bool {
    let count = word.chars().count();
    chars.len() >= index + count
        && chars[index..index + count]
            .iter()
            .zip(word.chars())
            .all(|(a, b)| a.to_lowercase().eq(b.to_lowercase()))
}

static WORD_CHARACTER: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^\w").expect("valid pattern"));

/// Blanks, then `Uhr` as a whole word.
fn uhr_follows(chars: &[char], index: usize) -> bool {
    let index = skip_blanks(chars, index);
    word_at(chars, index, "uhr")
        && chars
            .get(index + 3)
            .is_none_or(|next| !WORD_CHARACTER.is_match(next.encode_utf8(&mut [0; 4])))
}

/// `bis`, `und`, `-` or `–`, then another clock time, with a period or a
/// colon, and `Uhr`.
fn range_follows(chars: &[char], index: usize) -> bool {
    let index = skip_blanks(chars, index);
    let after = if word_at(chars, index, "bis") || word_at(chars, index, "und") {
        index + 3
    } else if matches!(chars.get(index), Some('-' | '–')) {
        index + 1
    } else {
        return false;
    };
    let start = skip_blanks(chars, after);
    clock_time(chars, start, &['.', ':']).is_some_and(|period| uhr_follows(chars, period + 3))
}

/// Rewrites English month and day phrases to the compact form, such as
/// `July twenty eighth` (by now `July 28th`) to `July 28`. Without a month,
/// ordinals (`first, let's start`) stay. Rides on the number setting.
fn normalize_spoken_dates(text: &str, languages: &[String]) -> String {
    if text.is_empty()
        || !languages
            .iter()
            .any(|language| language_code(language).as_deref() == Some("en"))
    {
        return text.to_owned();
    }
    english_dates::normalize(text)
}

/// Month and day phrases in English dictation, as `July 28th` or `June
/// first`, rewritten to `July 28` and `June 1`.
///
/// The day may be digits with an optional ordinal suffix, an ordinal word
/// (`first`, `ninth`, `twentieth`) or a tens and ordinal compound (`twenty
/// eighth`, `thirty-first`). Only ordinal words convert: cardinals after a
/// month (`July two people`) are counts. Abbreviated months (`Jan`, `Sep`)
/// only pair with numeric days, since `Jan` is a first name too. Days in
/// plain digits (`Jul 07`) stay, and the gap never crosses a line break.
mod english_dates {
    use std::sync::LazyLock;

    use regex::Regex;

    /// Full month names with their most days; February allows 29, since the
    /// year is unknown.
    const FULL_MONTHS: &[(&str, u32)] = &[
        ("january", 31),
        ("february", 29),
        ("march", 31),
        ("april", 30),
        ("may", 31),
        ("june", 30),
        ("july", 31),
        ("august", 31),
        ("september", 30),
        ("october", 31),
        ("november", 30),
        ("december", 31),
    ];

    /// Abbreviated months, which may end in a period (`Jan. 5th`).
    const ABBREVIATED_MONTHS: &[(&str, u32)] = &[
        ("jan", 31),
        ("feb", 29),
        ("mar", 31),
        ("apr", 30),
        ("jun", 30),
        ("jul", 31),
        ("aug", 31),
        ("sep", 30),
        ("sept", 30),
        ("oct", 31),
        ("nov", 30),
        ("dec", 31),
    ];

    /// Ordinal days. Cardinals are left out on purpose: after a month they
    /// read as counts.
    const ORDINAL_DAYS: &[(&str, u32)] = &[
        ("first", 1),
        ("second", 2),
        ("third", 3),
        ("fourth", 4),
        ("fifth", 5),
        ("sixth", 6),
        ("seventh", 7),
        ("eighth", 8),
        ("ninth", 9),
        ("tenth", 10),
        ("eleventh", 11),
        ("twelfth", 12),
        ("thirteenth", 13),
        ("fourteenth", 14),
        ("fifteenth", 15),
        ("sixteenth", 16),
        ("seventeenth", 17),
        ("eighteenth", 18),
        ("nineteenth", 19),
        ("twentieth", 20),
        ("thirtieth", 30),
    ];

    fn lookup(table: &[(&str, u32)], key: &str) -> Option<u32> {
        table
            .iter()
            .find(|(name, _)| *name == key)
            .map(|(_, value)| *value)
    }

    fn ordinal_unit(word: &str) -> Option<u32> {
        lookup(ORDINAL_DAYS, word).filter(|value| *value <= 9)
    }

    fn tens(word: &str) -> Option<u32> {
        match word {
            "twenty" => Some(20),
            "thirty" => Some(30),
            _ => None,
        }
    }

    /// A month followed by a plausible day. The days list the ordinal words
    /// rather than any word, so that a following month (`we may June
    /// first`) is never swallowed. Whether a hyphen, an apostrophe or a word
    /// character follows the day is checked after the match.
    static EXPRESSION: LazyLock<Regex> = LazyLock::new(|| {
        let mut full: Vec<&str> = FULL_MONTHS.iter().map(|(name, _)| *name).collect();
        full.sort_by_key(|name| std::cmp::Reverse(name.len()));
        let mut abbreviated: Vec<&str> = ABBREVIATED_MONTHS.iter().map(|(name, _)| *name).collect();
        abbreviated.sort_by_key(|name| std::cmp::Reverse(name.len()));
        let abbreviated: Vec<String> = abbreviated
            .iter()
            .map(|name| format!(r"{name}\.?"))
            .collect();
        let mut ordinals: Vec<&str> = ORDINAL_DAYS.iter().map(|(name, _)| *name).collect();
        ordinals.sort_unstable();
        let mut units: Vec<&str> = ORDINAL_DAYS
            .iter()
            .filter(|(_, value)| *value <= 9)
            .map(|(name, _)| *name)
            .collect();
        units.sort_unstable();
        let days = format!(
            r"\d{{1,2}}(?:st|nd|rd|th)?|(?:twenty|thirty)[ \t-](?:{})|(?:{})",
            units.join("|"),
            ordinals.join("|")
        );
        Regex::new(&format!(
            r"(?i)\b({}|{})[ \t]+({days})",
            full.join("|"),
            abbreviated.join("|")
        ))
        .expect("valid pattern")
    });

    static NUMERIC_DAY: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"(?i)^\d{1,2}(?:st|nd|rd|th)?$").expect("valid pattern"));
    static WORD_CHARACTER: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"^\w").expect("valid pattern"));

    pub(super) fn normalize(text: &str) -> String {
        let mut result = String::with_capacity(text.len());
        let mut copied = 0;
        for captures in EXPRESSION.captures_iter(text) {
            let (Some(month), Some(day)) = (captures.get(1), captures.get(2)) else {
                continue;
            };
            let followed = text[day.end()..].chars().next().is_some_and(|next| {
                matches!(next, '-' | '\'' | '\u{2019}')
                    || WORD_CHARACTER.is_match(next.encode_utf8(&mut [0; 4]))
            });
            if followed {
                continue;
            }
            let Some(number) = convertible_day(month.as_str(), day.as_str()) else {
                continue;
            };
            if is_verb_month(month.as_str())
                && starts_sentence(&text[..month.start()])
                && !NUMERIC_DAY.is_match(day.as_str())
                && !ends_date(&text[day.end()..])
            {
                continue;
            }
            result.push_str(&text[copied..month.end()]);
            result.push(' ');
            result.push_str(&number.to_string());
            copied = day.end();
        }
        result.push_str(&text[copied..]);
        result
    }

    fn convertible_day(month: &str, day: &str) -> Option<u32> {
        if !month_allows_conversion(month) || is_already_numeric(day) {
            return None;
        }
        let number = day_number(day)?;
        let key = month_key(month);
        let most = lookup(FULL_MONTHS, &key)
            .or_else(|| lookup(ABBREVIATED_MONTHS, &key))
            .unwrap_or(31);
        // `Jan` is a first name too: `Ask Jan first` is no date.
        let abbreviated = lookup(ABBREVIATED_MONTHS, &key).is_some();
        (number <= most && (!abbreviated || NUMERIC_DAY.is_match(day))).then_some(number)
    }

    /// `May` and `March` are verbs too (`you may first try`), so only the
    /// capitalized form is a month.
    fn month_allows_conversion(month: &str) -> bool {
        !is_verb_month(month) || month.chars().next().is_some_and(char::is_uppercase)
    }

    fn is_verb_month(month: &str) -> bool {
        matches!(month.to_lowercase().as_str(), "may" | "march")
    }

    /// Whether a sentence starts after `before`, where a capital proves no
    /// month.
    fn starts_sentence(before: &str) -> bool {
        let trimmed = before.trim_end();
        trimmed.is_empty()
            || trimmed.ends_with(['.', '!', '?', '…'])
            || before[trimmed.len()..].contains('\n')
    }

    /// Words that follow a date, as in `May first at noon`.
    const AFTER_DATE: &[&str] = &[
        "at", "on", "in", "by", "from", "to", "through", "until", "till", "and", "or", "is", "was",
        "will",
    ];

    /// Whether the date phrase ends before `rest`, or a word that follows
    /// dates comes next. At the start of a sentence, `May first impressions
    /// guide us?` is the verb; the macOS app writes `May 1 impressions`.
    fn ends_date(rest: &str) -> bool {
        let rest = rest.trim_start_matches([' ', '\t']);
        if !rest.starts_with(char::is_alphanumeric) {
            return true;
        }
        let word: String = rest
            .chars()
            .take_while(|c| c.is_alphanumeric())
            .collect::<String>()
            .to_lowercase();
        AFTER_DATE.contains(&word.as_str())
    }

    /// A day in plain digits (`Jul 07`) stays as written, which also keeps
    /// the rewrite idempotent.
    fn is_already_numeric(day: &str) -> bool {
        !day.is_empty() && day.chars().all(char::is_numeric)
    }

    fn month_key(month: &str) -> String {
        month.to_lowercase().trim_matches('.').to_owned()
    }

    /// `28th` -> 28, `twenty eighth` -> 28, `first` -> 1.
    fn day_number(phrase: &str) -> Option<u32> {
        if let Some(day) = numeric_day(phrase) {
            return Some(day);
        }
        let phrase = phrase.to_lowercase();
        let words: Vec<&str> = phrase
            .split([' ', '\t', '-'])
            .filter(|word| !word.is_empty())
            .collect();
        match words.as_slice() {
            [word] => lookup(ORDINAL_DAYS, word),
            [ten, unit] => Some(tens(ten)? + ordinal_unit(unit)?),
            _ => None,
        }
    }

    fn numeric_day(phrase: &str) -> Option<u32> {
        let lower = phrase.to_lowercase();
        let digits = ["st", "nd", "rd", "th"]
            .iter()
            .find_map(|suffix| lower.strip_suffix(suffix))
            .unwrap_or(&lower);
        digits
            .parse::<u32>()
            .ok()
            .filter(|day| (1..=31).contains(day))
    }
}

/// Ported from `TranscriptionNormalizationServiceTests` in the macOS app.
#[cfg(test)]
mod tests;
