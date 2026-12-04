//! `PolishNumberWordParser` of the macOS app: cardinal numbers in their
//! nominative form, such as `dwa tysiące pięćset` -> `2500`.
//!
//! Declined forms (`dziesięciu`, `dwóch`, `stu`) stay as spoken: they double
//! as masculine-personal and case forms whose conversion depends on the
//! sentence. Words keep their diacritics, because dropping them would turn
//! ordinary words such as `piec` (oven) into numbers.

use gtk::glib;

use super::{Kind, ParsedWords};

fn unit_value(word: &str) -> Option<i64> {
    Some(match word {
        "jeden" | "jedna" | "jedno" => 1,
        "dwa" | "dwie" => 2,
        "trzy" => 3,
        "cztery" => 4,
        "pięć" => 5,
        "sześć" => 6,
        "siedem" => 7,
        "osiem" => 8,
        "dziewięć" => 9,
        _ => return None,
    })
}

fn teen_value(word: &str) -> Option<i64> {
    Some(match word {
        "dziesięć" => 10,
        "jedenaście" => 11,
        "dwanaście" => 12,
        "trzynaście" => 13,
        "czternaście" => 14,
        "piętnaście" => 15,
        "szesnaście" => 16,
        "siedemnaście" => 17,
        "osiemnaście" => 18,
        "dziewiętnaście" => 19,
        _ => return None,
    })
}

fn tens_value(word: &str) -> Option<i64> {
    Some(match word {
        "dwadzieścia" => 20,
        "trzydzieści" => 30,
        "czterdzieści" => 40,
        "pięćdziesiąt" => 50,
        "sześćdziesiąt" => 60,
        "siedemdziesiąt" => 70,
        "osiemdziesiąt" => 80,
        "dziewięćdziesiąt" => 90,
        _ => return None,
    })
}

fn hundred_value(word: &str) -> Option<i64> {
    Some(match word {
        "sto" => 100,
        "dwieście" => 200,
        "trzysta" => 300,
        "czterysta" => 400,
        "pięćset" => 500,
        "sześćset" => 600,
        "siedemset" => 700,
        "osiemset" => 800,
        "dziewięćset" => 900,
        _ => return None,
    })
}

/// Scale words and whether they are singular. Only the singular may stand
/// without a count: `tysiąc` is 1000, while a bare `tysiące` means
/// "thousands".
fn scale_value(word: &str) -> Option<(i64, bool)> {
    Some(match word {
        "tysiąc" => (1_000, true),
        "tysiące" | "tysięcy" => (1_000, false),
        "milion" => (1_000_000, true),
        "miliony" | "milionów" => (1_000_000, false),
        "miliard" => (1_000_000_000, true),
        "miliardy" | "miliardów" => (1_000_000_000, false),
        _ => return None,
    })
}

const DECIMAL_SEPARATOR_WORD: &str = "przecinek";

/// Parses words that went through `normalize_word`.
pub(super) fn parse(words: &[String]) -> Option<ParsedWords> {
    if words.is_empty() {
        return None;
    }
    let mut index = 0;
    let mut negative = false;
    if words[0] == "minus" {
        negative = true;
        index += 1;
        if index >= words.len() {
            return None;
        }
    }

    let integer = parse_integer(words, index)?;
    index = integer.next;
    let mut replacement = integer.value.to_string();
    let mut kind = Kind::Number;
    if words
        .get(index)
        .is_some_and(|word| word == DECIMAL_SEPARATOR_WORD)
    {
        let (digits, next) = parse_decimal_digits(words, index + 1);
        if !digits.is_empty() {
            kind = Kind::Decimal;
            replacement = format!("{replacement},{digits}");
            index = next;
        }
    }

    // A lone `jeden` usually means "one of" or "a", as in `jeden z nich`.
    // Keep it unless a sign or decimal part marks it as a number.
    if integer.bare_one && !negative && kind == Kind::Number {
        return None;
    }
    // `zero` is also an English word. Converting it on its own would block a
    // later English candidate, as in `zero point five`, so only Polish
    // decimals such as `zero przecinek pięć` convert it.
    if integer.bare_zero && kind == Kind::Number {
        return None;
    }

    if negative {
        replacement.insert(0, '-');
    }
    Some(ParsedWords::new(replacement, index, kind))
}

struct Integer {
    value: i64,
    next: usize,
    bare_one: bool,
    bare_zero: bool,
}

fn parse_integer(words: &[String], start: usize) -> Option<Integer> {
    if start >= words.len() {
        return None;
    }
    if words[start] == "zero" {
        return Some(Integer {
            value: 0,
            next: start + 1,
            bare_one: false,
            bare_zero: true,
        });
    }

    let mut total: i64 = 0;
    let mut index = start;
    let mut previous_scale = i64::MAX;
    let mut largest_scale = 0;
    while index < words.len() {
        let group = parse_group(words, index);
        let scale_index = group.map_or(index, |(_, next)| next);
        let following_scale = words.get(scale_index).and_then(|word| scale_value(word));
        if let Some((scale, singular)) = following_scale
            && scale < previous_scale
            && (group.is_some() || singular)
        {
            let count = group.map_or(1, |(value, _)| value);
            total = total.saturating_add(count.saturating_mul(scale));
            previous_scale = scale;
            largest_scale = largest_scale.max(scale);
            index = scale_index + 1;
            continue;
        }
        // "tysiąc dwa tysiące": a group before a scale that cannot follow
        // the ones before counts that scale, so the number ends before the
        // group. The macOS app writes "1002 tysiące". Before a larger scale,
        // as in "dwa tysiące trzysta milionów", the count keeps its value.
        let counts_repeated_scale =
            following_scale.is_some_and(|(scale, _)| scale <= largest_scale);
        if let Some((value, next)) = group
            && !counts_repeated_scale
        {
            total = total.saturating_add(value);
            index = next;
        }
        break;
    }

    if index <= start {
        return None;
    }
    let bare_one = index == start + 1 && unit_value(&words[start]) == Some(1);
    Some(Integer {
        value: total,
        next: index,
        bare_one,
        bare_zero: false,
    })
}

/// One group below 1000 in spoken order: hundreds, then tens, then a unit or
/// teen.
fn parse_group(words: &[String], start: usize) -> Option<(i64, usize)> {
    let mut value = 0;
    let mut index = start;
    if let Some(hundred) = words.get(index).and_then(|word| hundred_value(word)) {
        value += hundred;
        index += 1;
    }
    if let Some(ten) = words.get(index).and_then(|word| tens_value(word)) {
        value += ten;
        index += 1;
        if let Some(unit) = words.get(index).and_then(|word| unit_value(word)) {
            value += unit;
            index += 1;
        }
    } else if let Some(small) = words
        .get(index)
        .and_then(|word| teen_value(word).or_else(|| unit_value(word)))
    {
        value += small;
        index += 1;
    }
    (index > start).then_some((value, index))
}

/// The decimal part, digit by digit (`pięć zero` -> `50`) or, as Polish
/// speakers often say it, as one cardinal group after leading zeros
/// (`dwadzieścia pięć` -> `25`, `zero dwadzieścia pięć` -> `025`).
fn parse_decimal_digits(words: &[String], start: usize) -> (String, usize) {
    let mut digits = String::new();
    let mut index = start;
    while words.get(index).is_some_and(|word| word == "zero") {
        digits.push('0');
        index += 1;
    }
    if let Some(word) = words.get(index)
        && unit_value(word).is_none()
        && let Some((value, next)) = parse_group(words, index)
    {
        return (format!("{digits}{value}"), next);
    }
    while let Some(digit) = words.get(index).and_then(|word| {
        if word == "zero" {
            Some(0)
        } else {
            unit_value(word)
        }
    }) {
        digits.push_str(&digit.to_string());
        index += 1;
    }
    (digits, index)
}

pub(super) fn normalize_word(word: &str) -> String {
    glib::normalize(word, glib::NormalizeMode::DefaultCompose).to_lowercase()
}
