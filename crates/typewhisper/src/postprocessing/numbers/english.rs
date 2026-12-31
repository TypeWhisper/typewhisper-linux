//! `EnglishNumberWordParser` of the macOS app.

use super::{Kind, ParsedWords, Scales, decimal_digits, fold_latin};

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

/// The cardinal of an ordinal word, for the tail of a compound such as
/// "twenty eighth", "one hundred twentieth" or "two hundredth", which reads
/// as its cardinal with the ordinal word as a cardinal.
fn ordinal_cardinal(word: &str) -> Option<&'static str> {
    Some(match word {
        "first" => "one",
        "second" => "two",
        "third" => "three",
        "fourth" => "four",
        "fifth" => "five",
        "sixth" => "six",
        "seventh" => "seven",
        "eighth" => "eight",
        "ninth" => "nine",
        "tenth" => "ten",
        "eleventh" => "eleven",
        "twelfth" => "twelve",
        "thirteenth" => "thirteen",
        "fourteenth" => "fourteen",
        "fifteenth" => "fifteen",
        "sixteenth" => "sixteen",
        "seventeenth" => "seventeen",
        "eighteenth" => "eighteen",
        "nineteenth" => "nineteen",
        "twentieth" => "twenty",
        "thirtieth" => "thirty",
        "fortieth" => "forty",
        "fiftieth" => "fifty",
        "sixtieth" => "sixty",
        "seventieth" => "seventy",
        "eightieth" => "eighty",
        "ninetieth" => "ninety",
        "hundredth" => "hundred",
        "thousandth" => "thousand",
        "millionth" => "million",
        _ => return None,
    })
}

/// An ordinal word and the word after it that make a word of their own, as
/// "first aid": a count before them stays a cardinal, so "twenty first aid
/// kits" are 20 kits. The macOS app writes "21st aid kits".
const ORDINAL_COMPOUNDS: &[(&str, &str)] = &[("first", "aid")];

/// Ordinals that multiply the count before them, as in "two hundredth".
fn is_multiplying_ordinal(word: &str) -> bool {
    matches!(word, "hundredth" | "thousandth" | "millionth")
}

/// What follows a cardinal that ends where an ordinal word comes next.
enum CompoundOrdinal {
    /// The cardinal and the ordinal word are one ordinal, ending before the
    /// word at the index.
    Ordinal(i64, usize),
    /// They stay words up to the index: "twenty two hundredth" is no
    /// cardinal this parser reads, and "two 100th" would change its value.
    /// With "one" before it, "one hundredth" may also be a fraction.
    Unchanged(usize),
}

/// The cardinal in `words[start..cardinal_end]` with the ordinal word after
/// it, or after an "and", as one ordinal.
fn parse_compound_ordinal(
    words: &[String],
    start: usize,
    cardinal_end: usize,
) -> Option<CompoundOrdinal> {
    let ordinal_index =
        cardinal_end + usize::from(words.get(cardinal_end).is_some_and(|word| word == "and"));
    let ordinal = words.get(ordinal_index)?;
    let cardinal = ordinal_cardinal(ordinal)?;
    if words
        .get(ordinal_index + 1)
        .is_some_and(|next| ORDINAL_COMPOUNDS.contains(&(ordinal.as_str(), next.as_str())))
    {
        return None;
    }
    let mut spoken = words[start..ordinal_index].to_vec();
    spoken.push(cardinal.to_owned());
    let multiplying = is_multiplying_ordinal(ordinal) && ordinal_index == cardinal_end;
    match parse_integer(&spoken, 0) {
        Some((value, next)) if next == spoken.len() => {
            if multiplying && spoken[..spoken.len() - 1] == ["one"] {
                Some(CompoundOrdinal::Unchanged(ordinal_index + 1))
            } else {
                Some(CompoundOrdinal::Ordinal(value, ordinal_index + 1))
            }
        }
        _ if multiplying => Some(CompoundOrdinal::Unchanged(ordinal_index + 1)),
        // "ten first" is 10 and an ordinary "first", not 11th.
        _ => None,
    }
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
    parse_joining(words, true)
}

/// Like `parse`, but an "and" ends the number, as in "between one hundred and
/// one thousand".
pub(super) fn parse_before_and(words: &[String]) -> Option<ParsedWords> {
    parse_joining(words, false)
}

fn parse_joining(words: &[String], joins_and: bool) -> Option<ParsedWords> {
    let end = words
        .iter()
        .position(|word| !joins_and && word == "and")
        .unwrap_or(words.len());
    let words = &words[..end];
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
        // "twenty eighth" -> 28th, "one hundred twentieth" -> 120th, "two
        // hundredth" -> 200th. The macOS app joins only the unit ordinals and
        // writes "100 20th" and "two 100th" for the others.
        match parse_compound_ordinal(words, index, next) {
            Some(CompoundOrdinal::Ordinal(ordinal, end)) => {
                return Some(make_result(ordinal, true, negative, end));
            }
            Some(CompoundOrdinal::Unchanged(end)) => return Some(ParsedWords::unchanged(end)),
            None => {}
        }
        index = next;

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
    let mut positions = last_real_digit? + 1;
    // "one two three four hundred": the last digit counts the word after it,
    // so it starts the next number. The macOS app writes "1234 hundred".
    if words.get(positions).is_some_and(|next| {
        next == "hundred" || scale_value(next).is_some() || is_multiplying_ordinal(next)
    }) {
        positions = words[..positions - 1]
            .iter()
            .rposition(|word| unit_value(word).is_some())?
            + 1;
    }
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
    // Where the words after the last scale word start.
    let mut after_scale = None;
    while index < words.len() {
        let Some(scale) = scale_value(&words[index]) else {
            break;
        };
        if !scales.push(current, scale, false) {
            // "one thousand two thousand": the group after the last scale
            // counts this one, so the number ends before that group. The
            // macOS app adds both and writes 3000.
            if let Some(after_scale) = scales.end_after_largest().or(after_scale) {
                current = 0;
                index = after_scale;
            }
            break;
        }
        current = 0;
        consumed_scale = true;
        index += 1;
        after_scale = Some(index);
        scales.mark(index);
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
    if let Some(base) = words.get(start).and_then(|word| small_number_value(word))
        && words.get(start + 1).is_some_and(|word| word == "hundred")
    {
        let value = base * 100;
        let hundreds_end = start + 2;
        let index = hundreds_end + usize::from(is_and_before_group(words, hundreds_end));
        return match parse_tens(words, index) {
            // "one hundred two hundred": the "two" counts the next hundred,
            // so the group ends before it. The macOS app writes "102
            // hundred".
            Some((_, next)) if words.get(next).is_some_and(|word| word == "hundred") => {
                Some((value, hundreds_end))
            }
            Some((tens, next)) => Some((value + tens, next)),
            None => Some((value, hundreds_end)),
        };
    }
    parse_tens(words, start)
}

/// A tens word with its unit, or a unit or teen.
fn parse_tens(words: &[String], start: usize) -> Option<(i64, usize)> {
    let word = words.get(start)?;
    if let Some(tens) = tens_value(word) {
        if let Some(unit) = words.get(start + 1).and_then(|word| unit_value(word))
            && unit > 0
        {
            return Some((tens + unit, start + 2));
        }
        return Some((tens, start + 1));
    }
    small_number_value(word).map(|small| (small, start + 1))
}

/// Whether the word at `index` is an "and" that a tens or small number word
/// follows, as in "one hundred and five" but not "one hundred and counting".
fn is_and_before_group(words: &[String], index: usize) -> bool {
    words.get(index).is_some_and(|word| word == "and")
        && words
            .get(index + 1)
            .is_some_and(|next| tens_value(next).is_some() || small_number_value(next).is_some())
}

/// The decimal part after "point": "twenty five" in "two point twenty five"
/// as 25, or digits said one by one, as "two five". An "oh" is a zero only
/// before another digit, as in "one point oh five", so "two point oh" stays.
/// The macOS app reads only "zero" to "nine" and writes "2 point 25" and "1
/// point oh 5".
fn parse_decimal_digits(words: &[String], start: usize) -> (String, usize) {
    let (mut digits, mut index) = decimal_digits(
        words,
        start,
        |word| unit_value(word).or_else(|| is_sequence_zero(word).then_some(0)),
        |index| parse_tens(words, index),
    );
    while index > start && is_sequence_zero(&words[index - 1]) {
        digits.pop();
        index -= 1;
    }
    (digits, index)
}

fn small_number_value(word: &str) -> Option<i64> {
    unit_value(word).or_else(|| teen_value(word))
}

pub(super) fn normalize_word(word: &str) -> String {
    fold_latin(word)
}
