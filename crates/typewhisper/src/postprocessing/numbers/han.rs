//! `HanNumberWordParser` of the macOS app, which its Chinese and Japanese
//! parsers share. Only Chinese reads a single digit after a unit as the next
//! lower place (一萬五 = 15000).

use super::{Kind, ParsedWords};

fn digit_value(character: char) -> Option<i64> {
    Some(match character {
        '零' | '〇' => 0,
        '一' => 1,
        '二' | '两' | '兩' => 2,
        '三' => 3,
        '四' => 4,
        '五' => 5,
        '六' => 6,
        '七' => 7,
        '八' => 8,
        '九' => 9,
        _ => return None,
    })
}

fn unit_value(character: char) -> Option<i64> {
    Some(match character {
        '十' => 10,
        '百' => 100,
        '千' => 1_000,
        _ => return None,
    })
}

fn large_unit_value(character: char) -> Option<i64> {
    Some(match character {
        '万' | '萬' => 10_000,
        '亿' | '億' => 100_000_000,
        _ => return None,
    })
}

fn is_decimal_marker(character: char) -> bool {
    matches!(character, '点' | '點')
}

fn is_negative_marker(character: char) -> bool {
    matches!(character, '负' | '負')
}

/// `spoken_tail` for Chinese.
pub(super) fn parse(words: &[&str], spoken_tail: bool) -> Option<ParsedWords> {
    if words.is_empty() {
        return None;
    }
    let mut consumed = 0;
    let mut pieces: Vec<&str> = Vec::new();
    if words[0] == "マイナス" {
        pieces.push("負");
        consumed = 1;
    }
    while consumed < words.len() && is_han_number_word(words[consumed]) {
        pieces.push(words[consumed]);
        consumed += 1;
    }
    if pieces.is_empty() {
        return None;
    }

    let text = pieces.concat();
    if !contains_number_marker(&text) {
        return None;
    }
    let value = parse_number_text(&text, spoken_tail)?;
    let kind = if value.contains('.') {
        Kind::Decimal
    } else {
        Kind::Number
    };
    Some(ParsedWords::new(value, consumed, kind))
}

fn parse_number_text(text: &str, spoken_tail: bool) -> Option<String> {
    let mut characters: Vec<char> = text.chars().collect();
    let mut negative = false;
    if characters.first().is_some_and(|c| is_negative_marker(*c)) {
        negative = true;
        characters.remove(0);
        if characters.is_empty() {
            return None;
        }
    }

    let (integer, decimal) = match characters.iter().position(|c| is_decimal_marker(*c)) {
        Some(marker) => (&characters[..marker], Some(&characters[marker + 1..])),
        None => (&characters[..], None),
    };
    let value = parse_integer(integer, spoken_tail)?;
    if !integer.iter().any(|c| is_numeric_character(*c)) {
        return None;
    }

    let mut replacement = value.to_string();
    if let Some(decimal) = decimal {
        let digits: Vec<i64> = decimal.iter().filter_map(|c| digit_value(*c)).collect();
        if digits.len() != decimal.len() || digits.is_empty() {
            return None;
        }
        replacement.push('.');
        for digit in digits {
            replacement.push_str(&digit.to_string());
        }
    }
    if negative {
        replacement.insert(0, '-');
    }
    Some(replacement)
}

/// The value of Han numerals mixed with ASCII digits, or `None` where it
/// overflows or a character is no numeral.
fn parse_integer(characters: &[char], spoken_tail: bool) -> Option<i64> {
    if characters.is_empty() {
        return None;
    }

    let mut total: i64 = 0;
    let mut section: i64 = 0;
    let mut number: i64 = 0;
    let mut last_unit: Option<i64> = None;
    let mut last_large_unit: Option<i64> = None;
    let mut last_unit_had_explicit_zero = false;
    let mut last_character_was_digit = false;
    let mut previous_was_ascii_digit = false;
    // Length of the digit run after the latest unit. The spoken tail only
    // exists for a single trailing digit; longer runs such as the 2345 in
    // 1万2345 or the 05 in 1万05 keep their literal place values.
    let mut trailing_digits = 0;

    for &character in characters {
        if let Some(digit) = character
            .to_digit(10)
            .filter(|_| character.is_ascii_digit())
        {
            let digit = i64::from(digit);
            if previous_was_ascii_digit {
                number = number.checked_mul(10)?.checked_add(digit)?;
                trailing_digits += 1;
            } else {
                number = digit;
                trailing_digits = 1;
            }
            last_character_was_digit = true;
            previous_was_ascii_digit = true;
            continue;
        }

        if let Some(digit) = digit_value(character) {
            number = digit;
            if digit == 0 {
                last_unit_had_explicit_zero = true;
            }
            last_character_was_digit = true;
            previous_was_ascii_digit = false;
            trailing_digits += 1;
            continue;
        }

        if let Some(unit) = unit_value(character) {
            let magnitude = if number == 0 { 1 } else { number };
            section = section.checked_add(magnitude.checked_mul(unit)?)?;
            number = 0;
            last_unit = Some(unit);
            last_unit_had_explicit_zero = false;
            last_character_was_digit = false;
            previous_was_ascii_digit = false;
            trailing_digits = 0;
            continue;
        }

        if let Some(large_unit) = large_unit_value(character) {
            let section_sum = section.checked_add(number)?;
            if large_unit > last_large_unit.unwrap_or(0) && total > 0 {
                // Ascending large units compose multiplicatively, as in
                // 1万亿 = 10^12; a non-empty section joins the composition
                // (一万二千亿 = (一万二千)亿). Descending ones such as 1亿2万
                // stay additive.
                let composed = total.checked_mul(large_unit)?;
                total = if section_sum > 0 {
                    composed.checked_add(section_sum.checked_mul(large_unit)?)?
                } else {
                    composed
                };
            } else {
                total = total.checked_add(section_sum.max(1).checked_mul(large_unit)?)?;
            }
            section = 0;
            number = 0;
            last_unit = Some(large_unit);
            last_large_unit = Some(large_unit);
            last_unit_had_explicit_zero = false;
            last_character_was_digit = false;
            previous_was_ascii_digit = false;
            trailing_digits = 0;
            continue;
        }

        return None;
    }

    if spoken_tail
        && let Some(last_unit) = last_unit
        && last_character_was_digit
        && trailing_digits == 1
        && !last_unit_had_explicit_zero
    {
        // In spoken Chinese, a single trailing digit after a unit fills the
        // next lower place: 一萬五 = 15000, 千二 = 1200. An explicit zero keeps
        // the literal reading: 一萬零五 = 10005, 1万05 = 10005.
        let product = number.checked_mul((last_unit / 10).max(1))?;
        return total.checked_add(section.checked_add(product)?);
    }
    total.checked_add(section.checked_add(number)?)
}

fn is_han_number_word(word: &str) -> bool {
    !word.is_empty()
        && word
            .chars()
            .all(|c| is_numeric_character(c) || is_negative_marker(c))
}

fn is_numeric_character(character: char) -> bool {
    character.is_ascii_digit()
        || digit_value(character).is_some()
        || unit_value(character).is_some()
        || large_unit_value(character).is_some()
        || is_decimal_marker(character)
}

fn contains_number_marker(text: &str) -> bool {
    text.chars().any(|c| {
        is_negative_marker(c)
            || is_decimal_marker(c)
            || unit_value(c).is_some()
            || large_unit_value(c).is_some()
    })
}
