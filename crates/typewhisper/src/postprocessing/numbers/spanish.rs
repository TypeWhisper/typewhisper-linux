//! `SpanishNumberWordParser` of the macOS app.

use super::{Kind, ParsedWords, Scales, fold_latin};

fn unit_values(word: &str) -> Option<i64> {
    Some(match word {
        "cero" => 0,
        "uno" | "un" | "una" => 1,
        "dos" => 2,
        "tres" => 3,
        "cuatro" => 4,
        "cinco" => 5,
        "seis" => 6,
        "siete" => 7,
        "ocho" => 8,
        "nueve" => 9,
        _ => return None,
    })
}

fn teen_value(word: &str) -> Option<i64> {
    Some(match word {
        "diez" => 10,
        "once" => 11,
        "doce" => 12,
        "trece" => 13,
        "catorce" => 14,
        "quince" => 15,
        "dieciseis" => 16,
        "diecisiete" => 17,
        "dieciocho" => 18,
        "diecinueve" => 19,
        _ => return None,
    })
}

fn twenty_value(word: &str) -> Option<i64> {
    Some(match word {
        "veinte" => 20,
        "veintiuno" | "veintiun" | "veintiuna" => 21,
        "veintidos" => 22,
        "veintitres" => 23,
        "veinticuatro" => 24,
        "veinticinco" => 25,
        "veintiseis" => 26,
        "veintisiete" => 27,
        "veintiocho" => 28,
        "veintinueve" => 29,
        _ => return None,
    })
}

fn tens_value(word: &str) -> Option<i64> {
    Some(match word {
        "treinta" => 30,
        "cuarenta" => 40,
        "cincuenta" => 50,
        "sesenta" => 60,
        "setenta" => 70,
        "ochenta" => 80,
        "noventa" => 90,
        _ => return None,
    })
}

fn hundred_value(word: &str) -> Option<i64> {
    Some(match word {
        "cien" | "ciento" => 100,
        "doscientos" | "doscientas" => 200,
        "trescientos" | "trescientas" => 300,
        "cuatrocientos" | "cuatrocientas" => 400,
        "quinientos" | "quinientas" => 500,
        "seiscientos" | "seiscientas" => 600,
        "setecientos" | "setecientas" => 700,
        "ochocientos" | "ochocientas" => 800,
        "novecientos" | "novecientas" => 900,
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
    if words[0] == "menos" {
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
    if words.get(index).is_some_and(|word| word == "coma") {
        let (digits, next) = parse_decimal_digits(words, index + 1);
        if !digits.is_empty() {
            kind = Kind::Decimal;
            replacement = format!("{replacement},{digits}");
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
    // Where the words after the last scale word start.
    let mut after_scale = None;
    // Whether the last word was "cien", which only a scale follows.
    let mut after_cien = false;

    while index < words.len() {
        let word = words[index].as_str();

        // "Millones" always counts something said before it. Without a
        // number word there, as in "200 millones" or "millones de personas",
        // it is no number of its own.
        if word == "millones" && !consumed {
            break;
        }
        if let Some(scale) = scale_value(word) {
            if !scales.push(current, scale, true) {
                // "mil dos mil": the group after the last scale counts this
                // one, so the number ends before that group.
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
            after_cien = false;
            continue;
        }
        // "cien" is a hundred on its own or before a scale, as in "cien
        // mil"; "ciento" takes the rest, as in "ciento una". So "cien una"
        // is 100 and a word. The macOS app writes 101.
        if after_cien {
            break;
        }
        if let Some(hundred) = hundred_value(word) {
            if !scales.continues(current, hundred) {
                break;
            }
            current = current.saturating_add(hundred);
            index += 1;
            consumed = true;
            last_was_plain_small_number = false;
            after_cien = word == "cien";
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
        // A zero is a number of its own: "cero veinte" is two numbers, and
        // "mil cero" ends before the zero. The macOS app writes 20 and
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
        current = current.saturating_add(value);
        index = next;
        consumed = true;
        last_was_plain_small_number = value < 10 && !allow_article_one;
    }

    consumed.then_some((scales.value(current), index))
}

fn scale_value(word: &str) -> Option<i64> {
    match word {
        "mil" => Some(1_000),
        "millon" | "millones" => Some(1_000_000),
        _ => None,
    }
}

fn parse_under_hundred(
    words: &[String],
    start: usize,
    allow_article_one: bool,
) -> Option<(i64, usize)> {
    let word = words.get(start)?.as_str();
    if word == "veinte" {
        // Speech models split "veintiuno" into "veinte uno".
        return Some(append_unit(20, words, start + 1, true));
    }
    if let Some(twenty) = twenty_value(word) {
        return Some((twenty, start + 1));
    }
    if let Some(ten) = tens_value(word) {
        return Some(append_unit(ten, words, start + 1, false));
    }
    if let Some(teen) = teen_value(word) {
        return Some((teen, start + 1));
    }
    unit_value(word, allow_article_one).map(|unit| (unit, start + 1))
}

/// "y" and a unit after a tens word, or the unit alone after "veinte".
fn append_unit(base: i64, words: &[String], start: usize, allow_without_y: bool) -> (i64, usize) {
    let index = start;
    if words.get(index).is_some_and(|word| word == "y") {
        let after = index + 1;
        if let Some(unit) = words.get(after).and_then(|word| unit_value(word, true))
            && unit > 0
        {
            return (base + unit, after + 1);
        }
        return (base, start);
    }
    if allow_without_y
        && let Some(unit) = words.get(index).and_then(|word| unit_value(word, true))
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

/// "un", "una" and "uno" count as 1 only where an article makes no sense.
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
    words
        .get(index + 1)
        .is_some_and(|next| matches!(next.as_str(), "mil" | "millon" | "millones"))
}

/// "uno coma cinco": a leading one with a decimal part is a number. Only
/// "uno", because "una coma" is "a comma" and "un coma" "a coma".
fn starts_with_one_decimal(index: usize, words: &[String]) -> bool {
    words.get(index).is_some_and(|word| word == "uno")
        && words.get(index + 1).is_some_and(|word| word == "coma")
        && words
            .get(index + 2)
            .is_some_and(|word| unit_value(word, true).is_some())
}

pub(super) fn normalize_word(word: &str) -> String {
    fold_latin(word)
}
