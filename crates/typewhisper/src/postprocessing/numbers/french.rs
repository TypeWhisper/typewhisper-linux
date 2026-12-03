//! `FrenchNumberWordParser` of the macOS app.

use super::{Kind, ParsedWords, Scales, fold_latin};

fn unit_values(word: &str) -> Option<i64> {
    Some(match word {
        "zero" => 0,
        "un" | "une" => 1,
        "deux" => 2,
        "trois" => 3,
        "quatre" => 4,
        "cinq" => 5,
        "six" => 6,
        "sept" => 7,
        "huit" => 8,
        "neuf" => 9,
        _ => return None,
    })
}

fn teen_value(word: &str) -> Option<i64> {
    Some(match word {
        "dix" => 10,
        "onze" => 11,
        "douze" => 12,
        "treize" => 13,
        "quatorze" => 14,
        "quinze" => 15,
        "seize" => 16,
        _ => return None,
    })
}

fn tens_value(word: &str) -> Option<i64> {
    Some(match word {
        "vingt" => 20,
        "trente" => 30,
        "quarante" => 40,
        "cinquante" => 50,
        "soixante" => 60,
        _ => return None,
    })
}

/// Parses words that went through `normalize_word`.
pub(super) fn parse(words: &[String]) -> Option<ParsedWords> {
    if words.is_empty() {
        return None;
    }
    let mut index = 0;
    let mut negative = false;
    if words[0] == "moins" {
        negative = true;
        index += 1;
        if index >= words.len() {
            return None;
        }
    }

    let allow_leading_article_one = negative || starts_with_one_decimal(index, words);
    let (value, next) = parse_integer(words, index, allow_leading_article_one)?;
    index = next;
    let mut replacement = value.to_string();
    let mut kind = Kind::Number;
    if let Some(separator) = words.get(index).and_then(|word| decimal_separator(word)) {
        let (digits, next) = parse_decimal_digits(words, index + 1);
        if !digits.is_empty() {
            kind = Kind::Decimal;
            replacement = format!("{replacement}{separator}{digits}");
            index = next;
        }
    }
    if negative {
        replacement.insert(0, '-');
    }
    Some(ParsedWords::new(replacement, index, kind))
}

fn parse_integer(
    words: &[String],
    start: usize,
    allow_leading_article_one: bool,
) -> Option<(i64, usize)> {
    if start >= words.len() {
        return None;
    }
    let mut scales = Scales::default();
    let mut current: i64 = 0;
    let mut index = start;
    let mut consumed = false;
    let mut last_was_plain_small_number = false;
    // Where the count before a "cent" starts, and the group before it.
    let mut count: Option<(usize, i64)> = None;
    // Where the words after the last scale word start.
    let mut after_scale = None;

    while index < words.len() {
        let word = words[index].as_str();

        // The plurals always count something said before them. Without a
        // number word there, as in "200 millions" or "des millions de
        // personnes", they are no number of their own.
        if matches!(word, "millions" | "cents") && !consumed {
            break;
        }
        if let Some(scale) = scale_value(word) {
            if !scales.push(current, scale, true) {
                // "mille deux mille": the group after the last scale counts
                // this one, so the number ends before that group.
                if let Some(after_scale) = after_scale {
                    current = 0;
                    index = after_scale;
                }
                break;
            }
            current = 0;
            index += 1;
            after_scale = Some(index);
            consumed = true;
            last_was_plain_small_number = false;
            count = None;
            continue;
        }
        if matches!(word, "cent" | "cents") {
            let Some(group) = scales.times_hundred(current) else {
                // "deux cent trois cents": the count belongs to this cent,
                // so the number ends before it.
                if let Some((start, before)) = count {
                    index = start;
                    current = before;
                }
                break;
            };
            current = group;
            index += 1;
            consumed = true;
            last_was_plain_small_number = false;
            count = None;
            continue;
        }

        let allow_article_one = allows_article_one(
            index,
            words,
            start,
            allow_leading_article_one,
            current,
            scales.total(),
        );
        let Some((value, next)) = parse_under_hundred(words, index, allow_article_one) else {
            break;
        };
        // A zero is a number of its own: "zéro vingt" is two numbers, and
        // "mille zéro" ends before the zero. The macOS app writes 20 and
        // 1000.
        if value == 0 {
            if !consumed {
                index = next;
                consumed = true;
            }
            break;
        }
        if (last_was_plain_small_number && value < 10) || !scales.continues(current, value) {
            break;
        }
        count = Some((index, current));
        current = current.saturating_add(value);
        index = next;
        consumed = true;
        last_was_plain_small_number = value < 10 && !allow_article_one;
    }

    consumed.then_some((scales.value(current), index))
}

fn scale_value(word: &str) -> Option<i64> {
    match word {
        "mille" => Some(1_000),
        "million" | "millions" => Some(1_000_000),
        _ => None,
    }
}

fn parse_under_hundred(
    words: &[String],
    start: usize,
    allow_article_one: bool,
) -> Option<(i64, usize)> {
    let word = words.get(start)?.as_str();

    if word == "quatre" {
        match words.get(start + 1).map(String::as_str) {
            Some("vingt") => return Some(append_remainder(80, words, start + 2)),
            // The plural ends the number, so in "quatre-vingts et un ami"
            // the "et un" stays. The macOS app writes "81 ami".
            Some("vingts") => return Some((80, start + 2)),
            _ => {}
        }
    }
    if word == "dix"
        && let Some(unit) = words.get(start + 1).and_then(|next| unit_value(next, true))
        && unit >= 7
    {
        return Some((10 + unit, start + 2));
    }
    if let Some(ten) = tens_value(word) {
        return Some(append_remainder(ten, words, start + 1));
    }
    if let Some(teen) = teen_value(word) {
        return Some((teen, start + 1));
    }
    unit_value(word, allow_article_one).map(|unit| (unit, start + 1))
}

/// What follows a tens word: "et un", "et onze" after soixante, the teens
/// of soixante-dix and quatre-vingt-dix, or a unit.
fn append_remainder(base: i64, words: &[String], start: usize) -> (i64, usize) {
    let index = start;
    if words.get(index).is_some_and(|word| word == "et") {
        let after = index + 1;
        if let Some(word) = words.get(after) {
            if unit_value(word, true) == Some(1) {
                return (base + 1, after + 1);
            }
            if base == 60 && teen_value(word) == Some(11) {
                return (base + 11, after + 1);
            }
        }
        return (base, start);
    }

    if base == 60
        && let Some(teen) = words.get(index).and_then(|word| teen_value(word))
    {
        return (base + teen, index + 1);
    }

    if base == 80
        && let Some(word) = words.get(index)
    {
        if word == "dix"
            && let Some(unit) = words.get(index + 1).and_then(|next| unit_value(next, true))
            && unit >= 7
        {
            return (90 + unit, index + 2);
        }
        if let Some(teen) = teen_value(word) {
            return (base + teen, index + 1);
        }
    }

    if let Some(unit) = words.get(index).and_then(|word| unit_value(word, true))
        && unit > 0
    {
        return (base + unit, index + 1);
    }

    (base, start)
}

fn parse_decimal_digits(words: &[String], start: usize) -> (String, usize) {
    let mut digits = String::new();
    let mut index = start;
    while let Some(digit) = words.get(index).and_then(|word| unit_value(word, true)) {
        digits.push_str(&digit.to_string());
        index += 1;
    }
    (digits, index)
}

fn decimal_separator(word: &str) -> Option<char> {
    match word {
        "virgule" => Some(','),
        "point" => Some('.'),
        _ => None,
    }
}

/// "un" and "une" count as 1 only where an article makes no sense.
fn unit_value(word: &str, allow_article_one: bool) -> Option<i64> {
    let value = unit_values(word)?;
    if value == 1 && !allow_article_one {
        return None;
    }
    Some(value)
}

fn allows_article_one(
    index: usize,
    words: &[String],
    start: usize,
    allow_leading_article_one: bool,
    current: i64,
    total: i64,
) -> bool {
    if index == start && allow_leading_article_one {
        return true;
    }
    if current >= 100 || total > 0 {
        return true;
    }
    words.get(index + 1).is_some_and(|next| {
        matches!(
            next.as_str(),
            "cent" | "cents" | "mille" | "million" | "millions"
        )
    })
}

/// "un virgule cinq": a leading one with a decimal part is a number. Only
/// with "virgule", which is feminine, so "un virgule" is no article and
/// noun; "un point" is "a point".
fn starts_with_one_decimal(index: usize, words: &[String]) -> bool {
    words.get(index).is_some_and(|word| word == "un")
        && words.get(index + 1).is_some_and(|word| word == "virgule")
        && words
            .get(index + 2)
            .is_some_and(|word| unit_value(word, true).is_some())
}

pub(super) fn normalize_word(word: &str) -> String {
    fold_latin(word)
}
