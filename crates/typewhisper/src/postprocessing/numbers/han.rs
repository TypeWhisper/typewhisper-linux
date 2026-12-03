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

/// `spoken_tail` for Chinese. The words that only spaces or hyphens
/// separate form one number where each goes on with the ones before, as in
/// `マイナス 十` or `一万 二千`; in `二十-三十人` each is a number of its own,
/// and the hyphen stays. The macOS app joins them all and writes 50人.
pub(super) fn parse(words: &[&str], spoken_tail: bool) -> Option<ParsedWords> {
    let (negative, numerals) = match words.split_first()? {
        (&"マイナス", rest) => (true, rest),
        _ => (false, words),
    };
    let mut text = String::from(if negative { "負" } else { "" });
    let mut consumed = usize::from(negative);
    // The value of the words so far, also where it is no number yet, as 一
    // before 万.
    let mut so_far: Option<String> = None;
    let mut longest = None;
    // Whether the text so far ends in a sign or a decimal marker that the
    // next word completes, as 負 in `負 二十` or 点 in `二十 点 五`.
    let mut incomplete = false;
    for &word in numerals.iter().take_while(|word| is_han_number_word(word)) {
        if incomplete {
            // Only digits follow a decimal marker.
            if text.ends_with(is_decimal_marker) && !word.chars().all(|c| digit_value(c).is_some())
            {
                break;
            }
        } else if let Some(so_far) = &so_far
            && !continues(so_far, word, spoken_tail)
        {
            break;
        }
        text.push_str(word);
        consumed += 1;
        // Words added later cannot mend text that is no number.
        let Some(value) = parse_number_text(&text, spoken_tail) else {
            incomplete = is_incomplete(&text, spoken_tail);
            if incomplete {
                continue;
            }
            break;
        };
        incomplete = false;
        if contains_number_marker(&text) {
            let kind = if value.contains('.') {
                Kind::Decimal
            } else {
                Kind::Number
            };
            longest = Some(ParsedWords::new(value.clone(), consumed, kind));
        }
        so_far = Some(value);
    }
    longest
}

/// Whether `word` goes on with the number `so_far`, the value of the words
/// before it. A word that starts with a unit multiplies them, as 万 after 一
/// or 亿 after 一万; one that starts with a digit fills a lower place, as 二千
/// after 一万. In `二十 三十` or `五千-一万` the second word is a number of
/// its own, as is any word after a decimal.
fn continues(so_far: &str, word: &str, spoken_tail: bool) -> bool {
    let Some(first) = word.chars().next() else {
        return false;
    };
    let Ok(before) = so_far.trim_start_matches('-').parse::<i64>() else {
        return false;
    };
    if unit_value(first).is_some() || large_unit_value(first).is_some() || is_decimal_marker(first)
    {
        return true;
    }
    if !first.is_ascii_digit() && digit_value(first).is_none() {
        return false;
    }
    let integer: Vec<char> = word
        .chars()
        .take_while(|c| !is_decimal_marker(*c))
        .collect();
    parse_integer(&integer, spoken_tail)
        .is_some_and(|value| before > 0 && value > 0 && value < super::lowest_place(before))
}

/// A sign on its own, or a whole number with a decimal marker after it: a
/// number once the next word follows. The macOS app joins all the words of
/// a run and reads `二十 点 五` as 20.5 too.
fn is_incomplete(text: &str, spoken_tail: bool) -> bool {
    let unsigned = text.strip_prefix(is_negative_marker).unwrap_or(text);
    unsigned.is_empty()
        || text.strip_suffix(is_decimal_marker).is_some_and(|integer| {
            parse_number_text(integer, spoken_tail).is_some_and(|value| !value.contains('.'))
        })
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
    let mut largest_large_unit = 0;
    // The last of 十, 百 and 千 since the last large unit.
    let mut section_unit: Option<i64> = None;
    let mut last_unit_had_explicit_zero = false;
    let mut last_character_was_digit = false;
    // Length of the digit run after the latest unit. The spoken tail only
    // exists for a single trailing digit; longer runs such as the 2345 in
    // 1万2345 or the 05 in 1万05 keep their literal place values.
    let mut trailing_digits = 0;
    // Digits of the current run from its first nonzero one, and whether one
    // of them is a Han digit.
    let mut significant_digits = 0;
    let mut run_has_han_digit = false;

    for &character in characters {
        let ascii_digit = character
            .to_digit(10)
            .filter(|_| character.is_ascii_digit())
            .map(i64::from);
        if let Some(digit) = ascii_digit.or_else(|| digit_value(character)) {
            // Digits in a row are places of one number: 二〇二六 = 2026.
            number = if last_character_was_digit {
                number.checked_mul(10)?.checked_add(digit)?
            } else {
                digit
            };
            if ascii_digit.is_none() {
                run_has_han_digit = true;
                if digit == 0 {
                    last_unit_had_explicit_zero = true;
                }
            }
            if number > 0 {
                significant_digits += 1;
            }
            last_character_was_digit = true;
            trailing_digits += 1;
            continue;
        }

        // Neighbouring Han digits next to a unit give a range, not places:
        // 五六万 is 50,000 to 60,000 and 一百二三 is about 120 or 130. Such
        // a run stays as it was said. A zero after a unit only holds a place,
        // as in 一千零五十.
        if run_has_han_digit && significant_digits > 1 {
            return None;
        }
        // A zero counts no unit: 0万 and 零千 stay as said, where the unit on
        // its own would be 10000 and 1000. The macOS app writes those.
        if last_character_was_digit && number == 0 {
            return None;
        }
        significant_digits = 0;
        run_has_han_digit = false;

        if let Some(unit) = unit_value(character) {
            // The units of a section fall, as in 一千二百三十. In 二十三十
            // or 一百二百 a second number starts, so the text stays as said.
            // The macOS app adds them and writes 50 and 300.
            if section_unit.is_some_and(|last| unit >= last) {
                return None;
            }
            section_unit = Some(unit);
            let magnitude = if number == 0 { 1 } else { number };
            section = section.checked_add(magnitude.checked_mul(unit)?)?;
            number = 0;
            last_unit = Some(unit);
            last_unit_had_explicit_zero = false;
            last_character_was_digit = false;
            trailing_digits = 0;
            continue;
        }

        if let Some(large_unit) = large_unit_value(character) {
            // A large unit no smaller than the last one that does not
            // compose with all before it starts a second number, as in
            // 一万两万 or 一億二萬三億. The macOS app multiplies the second
            // one into the total there.
            if last_large_unit.is_some_and(|last| large_unit >= last)
                && large_unit <= largest_large_unit
            {
                return None;
            }
            section_unit = None;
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
            largest_large_unit = largest_large_unit.max(large_unit);
            last_unit_had_explicit_zero = false;
            last_character_was_digit = false;
            trailing_digits = 0;
            continue;
        }

        return None;
    }
    if last_unit.is_some() && run_has_han_digit && significant_digits > 1 {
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
