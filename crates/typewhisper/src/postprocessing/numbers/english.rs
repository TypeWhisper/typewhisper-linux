//! `EnglishNumberWordParser` of the macOS app.

use super::{Kind, ParsedWords, Scales, fold_latin};

fn unit_value(word: &str) -> Option<i64> {
    Some(match word {
        "zero" => 0,
        "one" => 1,
        "two" => 2,
        "three" => 3,
        "four" => 4,
        "five" => 5,
        "six" => 6,
        "seven" => 7,
        "eight" => 8,
        "nine" => 9,
        _ => return None,
    })
}

fn teen_value(word: &str) -> Option<i64> {
    Some(match word {
        "ten" => 10,
        "eleven" => 11,
        "twelve" => 12,
        "thirteen" => 13,
        "fourteen" => 14,
        "fifteen" => 15,
        "sixteen" => 16,
        "seventeen" => 17,
        "eighteen" => 18,
        "nineteen" => 19,
        _ => return None,
    })
}

fn tens_value(word: &str) -> Option<i64> {
    Some(match word {
        "twenty" => 20,
        "thirty" => 30,
        "forty" => 40,
        "fifty" => 50,
        "sixty" => 60,
        "seventy" => 70,
        "eighty" => 80,
        "ninety" => 90,
        _ => return None,
    })
}

fn scale_value(word: &str) -> Option<i64> {
    Some(match word {
        "thousand" => 1_000,
        "million" => 1_000_000,
        _ => return None,
    })
}

/// Spoken zeros inside a digit sequence ("four oh two"). Only read as 0
/// between real digits, so a bare interjection "oh" stays.
fn is_sequence_zero(word: &str) -> bool {
    matches!(word, "oh" | "o")
}

/// Digit positions before a run of bare single digits is read as one sequence
/// ("one nine eight four" -> 1984). Kept high so that dictated counting like
/// "one two three" stays split.
const MIN_DIGIT_SEQUENCE_LENGTH: usize = 4;

/// Unit ordinals 1 to 9, only as the tail of a compound such as "twenty
/// eighth", where the numeric context is unambiguous.
fn ordinal_unit_value(word: &str) -> Option<i64> {
    Some(match word {
        "first" => 1,
        "second" => 2,
        "third" => 3,
        "fourth" => 4,
        "fifth" => 5,
        "sixth" => 6,
        "seventh" => 7,
        "eighth" => 8,
        "ninth" => 9,
        _ => return None,
    })
}

/// Ordinals safe to convert on their own. Bare "first", "second" and "third"
/// are too often no numbers ("first, let's…", "wait a second").
fn standalone_ordinal_value(word: &str) -> Option<i64> {
    Some(match word {
        "fourth" => 4,
        "fifth" => 5,
        "sixth" => 6,
        "seventh" => 7,
        "eighth" => 8,
        "ninth" => 9,
        "tenth" => 10,
        "eleventh" => 11,
        "twelfth" => 12,
        "thirteenth" => 13,
        "fourteenth" => 14,
        "fifteenth" => 15,
        "sixteenth" => 16,
        "seventeenth" => 17,
        "eighteenth" => 18,
        "nineteenth" => 19,
        "twentieth" => 20,
        "thirtieth" => 30,
        "fortieth" => 40,
        "fiftieth" => 50,
        "sixtieth" => 60,
        "seventieth" => 70,
        "eightieth" => 80,
        "ninetieth" => 90,
        "hundredth" => 100,
        "thousandth" => 1_000,
        _ => return None,
    })
}

/// Parses words that went through `normalize_word`.
pub(super) fn parse(words: &[String]) -> Option<ParsedWords> {
    if words.is_empty() {
        return None;
    }

    // A long run of bare single digits is a sequence, not a cardinal; checked
    // first because the cardinal path would emit the digits spaced apart.
    if let Some(sequence) = parse_digit_sequence(words) {
        return Some(sequence);
    }

    let mut index = 0;
    let mut negative = false;
    if matches!(words[0].as_str(), "minus" | "negative") {
        negative = true;
        index += 1;
        if index >= words.len() {
            return None;
        }
    }

    if let Some((value, next)) = parse_integer(words, index) {
        index = next;

        // "twenty" + "eighth" -> 28th, "thirty" + "first" -> 31st.
        if value > 0
            && value % 10 == 0
            && index < words.len()
            && let Some(unit) = ordinal_unit_value(&words[index])
        {
            return Some(make_result(value + unit, true, negative, index + 1));
        }

        let mut replacement = value.to_string();
        let mut kind = Kind::Number;
        if index < words.len() && words[index] == "point" {
            let (digits, next) = parse_decimal_digits(words, index + 1);
            if !digits.is_empty() {
                kind = Kind::Decimal;
                replacement = format!("{replacement}.{digits}");
                index = next;
            }
        }
        if negative {
            replacement.insert(0, '-');
        }
        return Some(ParsedWords::new(replacement, index, kind));
    }

    // A standalone ordinal word ("eighth", "twelfth", "twentieth", …).
    let ordinal = standalone_ordinal_value(&words[index])?;
    Some(make_result(ordinal, true, negative, index + 1))
}

/// A leading run of bare single-digit words as one sequence, with "oh" or
/// "o" inside it as 0. The run starts and ends on a real digit and has at
/// least `MIN_DIGIT_SEQUENCE_LENGTH` positions.
fn parse_digit_sequence(words: &[String]) -> Option<ParsedWords> {
    unit_value(words.first()?)?;
    let mut last_real_digit = None;
    for (index, word) in words.iter().enumerate() {
        if unit_value(word).is_some() {
            last_real_digit = Some(index);
        } else if !is_sequence_zero(word) {
            break;
        }
    }
    let positions = last_real_digit? + 1;
    if positions < MIN_DIGIT_SEQUENCE_LENGTH {
        return None;
    }
    let sequence: String = words[..positions]
        .iter()
        .map(|word| unit_value(word).unwrap_or(0).to_string())
        .collect();
    Some(ParsedWords::new(sequence, positions, Kind::DigitSequence))
}

fn make_result(value: i64, ordinal: bool, negative: bool, consumed_words: usize) -> ParsedWords {
    let mut replacement = value.to_string();
    if ordinal {
        replacement.push_str(ordinal_suffix(value));
    }
    if negative {
        replacement.insert(0, '-');
    }
    ParsedWords::number(replacement, consumed_words)
}

fn ordinal_suffix(value: i64) -> &'static str {
    let magnitude = value.abs();
    if (11..=13).contains(&(magnitude % 100)) {
        return "th";
    }
    match magnitude % 10 {
        1 => "st",
        2 => "nd",
        3 => "rd",
        _ => "th",
    }
}

fn parse_integer(words: &[String], start: usize) -> Option<(i64, usize)> {
    let (mut current, mut index) = parse_group(words, start)?;
    let mut scales = Scales::default();
    let mut consumed_scale = false;
    while index < words.len() {
        let Some(scale) = scale_value(&words[index]) else {
            break;
        };
        if !scales.push(current, scale, false) {
            break;
        }
        current = 0;
        consumed_scale = true;
        index += 1;
        // "and" belongs to the number only before its next group, so in
        // "one thousand and growing" it stays.
        let group_start = index + usize::from(is_and_before_group(words, index));
        if let Some((value, next)) = parse_group(words, group_start) {
            current = value;
            index = next;
        }
    }
    let value = if consumed_scale {
        scales.value(current)
    } else {
        current
    };
    Some((value, index))
}

fn parse_group(words: &[String], start: usize) -> Option<(i64, usize)> {
    if start >= words.len() {
        return None;
    }
    let mut index = start;
    let mut value = 0;
    let mut consumed = false;

    if let Some(base) = small_number_value(&words[index])
        && index + 1 < words.len()
        && words[index + 1] == "hundred"
    {
        value = base * 100;
        index += 2;
        consumed = true;
        if is_and_before_group(words, index) {
            index += 1;
        }
    }

    if index < words.len()
        && let Some(tens) = tens_value(&words[index])
    {
        value += tens;
        index += 1;
        consumed = true;
        if index < words.len()
            && let Some(unit) = unit_value(&words[index])
            && unit > 0
        {
            value += unit;
            index += 1;
        }
    } else if index < words.len()
        && let Some(small) = small_number_value(&words[index])
    {
        value += small;
        index += 1;
        consumed = true;
    }

    consumed.then_some((value, index))
}

/// Whether the word at `index` is an "and" that a tens or small number word
/// follows, as in "one hundred and five" but not "one hundred and counting".
fn is_and_before_group(words: &[String], index: usize) -> bool {
    words.get(index).is_some_and(|word| word == "and")
        && words
            .get(index + 1)
            .is_some_and(|next| tens_value(next).is_some() || small_number_value(next).is_some())
}

fn parse_decimal_digits(words: &[String], start: usize) -> (String, usize) {
    let mut digits = String::new();
    let mut index = start;
    while index < words.len()
        && let Some(digit) = unit_value(&words[index])
    {
        digits.push_str(&digit.to_string());
        index += 1;
    }
    (digits, index)
}

fn small_number_value(word: &str) -> Option<i64> {
    unit_value(word).or_else(|| teen_value(word))
}

pub(super) fn normalize_word(word: &str) -> String {
    fold_latin(word)
}
