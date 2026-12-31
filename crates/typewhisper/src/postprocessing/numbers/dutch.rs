//! `DutchNumberWordParser` of the macOS app.

use super::{Kind, ParsedWords, Scales, decimal_digits, fold_latin};

fn unit_values(word: &str) -> Option<i64> {
    Some(match word {
        "nul" => 0,
        "een" | NUMERAL_ONE => 1,
        "twee" => 2,
        "drie" => 3,
        "vier" => 4,
        "vijf" => 5,
        "zes" => 6,
        "zeven" => 7,
        "acht" => 8,
        "negen" => 9,
        _ => return None,
    })
}

fn teen_value(word: &str) -> Option<i64> {
    Some(match word {
        "tien" => 10,
        "elf" => 11,
        "twaalf" => 12,
        "dertien" => 13,
        "veertien" => 14,
        "vijftien" => 15,
        "zestien" => 16,
        "zeventien" => 17,
        "achttien" => 18,
        "negentien" => 19,
        _ => return None,
    })
}

fn tens_value(word: &str) -> Option<i64> {
    Some(match word {
        "twintig" => 20,
        "dertig" => 30,
        "veertig" => 40,
        "vijftig" => 50,
        "zestig" => 60,
        "zeventig" => 70,
        "tachtig" => 80,
        "negentig" => 90,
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
    if matches!(words[0].as_str(), "min" | "minus") {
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
    if words.get(index).is_some_and(|word| word == "komma") {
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
    // Where the count before a "honderd" starts, and the group before it.
    let mut count: Option<(usize, i64)> = None;
    // Where the words after the last scale start, with the group a word
    // with a thousand in it holds after its thousand.
    let mut after_scale: Option<(usize, i64)> = None;

    while index < words.len() {
        let word = words[index].as_str();

        if word == "en"
            && let Some((value, next)) =
                parse_optional_and_remainder(words, index, current, scales.total())
            && scales.continues(current, value)
        {
            count = None;
            current = current.saturating_add(value);
            index = next;
            consumed = true;
            last_was_plain_small_number = false;
            continue;
        }
        // "Miljoenen" always counts something said before it. Without a
        // number word there, as in "200 miljoenen" or "miljoenen mensen", it
        // is no number of its own.
        if word == "miljoenen" && !consumed {
            break;
        }
        if let Some(scale) = scale_value(word) {
            if !scales.push(current, scale, true) {
                // "duizend twee duizend": the group after the last scale
                // counts this one, so the number ends before that group.
                // In "tweeduizenddriehonderd duizend" the first word keeps its
                // hundreds, so the number ends after it with 2300.
                if let Some((after, group)) = scales
                    .end_after_largest()
                    .map(|after| (after, 0))
                    .or(after_scale)
                {
                    current = group;
                    index = after;
                }
                break;
            }
            current = 0;
            index += 1;
            after_scale = Some((index, 0));
            scales.mark(index);
            consumed = true;
            last_was_plain_small_number = false;
            count = None;
            continue;
        }
        if word == "honderd" {
            let Some(group) = scales.times_hundred(current) else {
                // "tweehonderd drie honderd": the count belongs to this
                // honderd, so the number ends before it.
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
        let Some((value, next)) = parse_segment(words, index, allow_article_one) else {
            break;
        };
        // A zero is a number of its own, so "duizend nul" ends before it.
        // The macOS app writes 1000.
        if value == 0 {
            if !consumed {
                index = next;
                consumed = true;
            }
            break;
        }
        // "tweeduizend drie duizend" is 2000 and 3000, as "twee duizend drie
        // duizend" is. The macOS app adds the words and writes 2003000.
        if next == index + 1 && words[index].contains("duizend") {
            let Some(group) = scales.push_thousands_word(current, value) else {
                break;
            };
            current = group;
            index = next;
            after_scale = Some((index, group));
            consumed = true;
            last_was_plain_small_number = false;
            count = None;
            continue;
        }
        if last_was_plain_small_number || !scales.continues(current, value) {
            break;
        }
        count = (value < 100).then_some((index, current));
        current = current.saturating_add(value);
        index = next;
        consumed = true;
        last_was_plain_small_number = value < 10 && !allow_article_one;
    }

    consumed.then_some((scales.value(current), index))
}

fn scale_value(word: &str) -> Option<i64> {
    match word {
        "duizend" => Some(1_000),
        "miljoen" | "miljoenen" => Some(1_000_000),
        _ => None,
    }
}

fn parse_segment(words: &[String], start: usize, allow_article_one: bool) -> Option<(i64, usize)> {
    if let Some(under_hundred) = parse_under_hundred_words(words, start, allow_article_one) {
        return Some(under_hundred);
    }
    let compound = parse_compound(words.get(start)?, allow_article_one)?;
    Some((compound, start + 1))
}

/// "drie en twintig" as three words, or a word below a hundred.
fn parse_under_hundred_words(
    words: &[String],
    start: usize,
    allow_article_one: bool,
) -> Option<(i64, usize)> {
    let word = words.get(start)?;
    if let Some(unit) = unit_value(word, true)
        && unit > 0
        && start + 2 < words.len()
        && words[start + 1] == "en"
        && let Some(ten) = tens_value(&words[start + 2])
    {
        return Some((unit + ten, start + 3));
    }
    direct_value(word, allow_article_one).map(|direct| (direct, start + 1))
}

/// A number in one word, such as "tweeduizenddriehonderdvierentwintig". It
/// has one "duizend" and one "honderd" at most, so "duizendduizend" is no
/// number, and less than a thousand after "duizend". The macOS app reads the
/// rest after each scale as a number of its own, one call deeper each time,
/// and a long enough word overflows the stack.
fn parse_compound(word: &str, allow_article_one: bool) -> Option<i64> {
    if let Some((prefix, suffix)) = word.split_once("duizend") {
        let prefix = if prefix.is_empty() {
            1
        } else {
            parse_hundreds(prefix, true)?
        };
        let suffix =
            compound_suffix_value(suffix, parse_hundreds).filter(|suffix| *suffix < 1_000)?;
        return Some(prefix * 1_000 + suffix);
    }
    parse_hundreds(word, allow_article_one)
}

/// A number in one word without "duizend", such as "driehonderdvier".
fn parse_hundreds(word: &str, allow_article_one: bool) -> Option<i64> {
    if let Some(direct) = direct_value(word, allow_article_one) {
        return Some(direct);
    }
    if let Some((prefix, suffix)) = word.split_once("honderd") {
        let prefix = if prefix.is_empty() {
            1
        } else {
            parse_under_hundred(prefix, true)?
        };
        return Some(prefix * 100 + compound_suffix_value(suffix, parse_under_hundred)?);
    }
    parse_under_hundred(word, allow_article_one)
}

/// A word below a hundred, such as "drieëntwintig" ("drieentwintig" once
/// folded).
fn parse_under_hundred(word: &str, allow_article_one: bool) -> Option<i64> {
    if let Some(direct) = direct_value(word, allow_article_one) {
        return Some(direct);
    }
    word.match_indices("en").find_map(|(offset, _)| {
        let unit = unit_value(&word[..offset], true).filter(|unit| *unit > 0)?;
        Some(unit + tens_value(&word[offset + 2..])?)
    })
}

/// What follows "duizend" or "honderd" in one word, as `parse` reads the
/// numbers below that scale; "en" there joins only the values up to twelve,
/// as in "honderdeneen".
fn compound_suffix_value(suffix: &str, parse: fn(&str, bool) -> Option<i64>) -> Option<i64> {
    if suffix.is_empty() {
        return Some(0);
    }
    if let Some(remainder) = suffix.strip_prefix("en") {
        return parse(remainder, true).filter(|value| *value <= 12);
    }
    parse(suffix, true)
}

/// "en" and a value up to twelve after "honderd" or a scale, as in "honderd
/// en een" or "duizend en twaalf". After other numbers "en" is the
/// conjunction, so "tien en elf" stays two numbers. The macOS app reads it
/// after any number: 21 there.
fn parse_optional_and_remainder(
    words: &[String],
    start: usize,
    current: i64,
    total: i64,
) -> Option<(i64, usize)> {
    let after_hundreds_or_scale = if current == 0 {
        total > 0
    } else {
        current % 100 == 0
    };
    if !after_hundreds_or_scale || start + 1 >= words.len() {
        return None;
    }
    parse_segment(words, start + 1, true).filter(|(value, _)| *value <= 12)
}

fn parse_decimal_digits(words: &[String], start: usize) -> (String, usize) {
    decimal_digits(
        words,
        start,
        |word| unit_value(word, true),
        |index| parse_segment(words, index, true),
    )
}

fn direct_value(word: &str, allow_article_one: bool) -> Option<i64> {
    unit_value(word, allow_article_one)
        .or_else(|| teen_value(word))
        .or_else(|| tens_value(word))
}

/// "een" counts as 1 only where the article makes no sense; "één" always
/// does.
fn unit_value(word: &str, allow_article_one: bool) -> Option<i64> {
    let value = unit_values(word)?;
    if word == "een" && !allow_article_one {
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
            "honderd" | "duizend" | "miljoen" | "miljoenen"
        )
    }) || is_decimal_part(index + 1, words)
}

fn starts_with_one_decimal(index: usize, words: &[String]) -> bool {
    words.get(index).is_some_and(|word| word == "een") && is_decimal_part(index + 1, words)
}

/// "komma" and its digits. Without them, "een komma" is "a comma".
fn is_decimal_part(index: usize, words: &[String]) -> bool {
    words.get(index).is_some_and(|word| word == "komma")
        && !parse_decimal_digits(words, index + 1).0.is_empty()
}

/// "één", the numeral one, as `normalize_word` gives it.
pub(super) const NUMERAL_ONE: &str = "\u{e9}\u{e9}n";

/// Folds accents, except those of "één", which tell the numeral from the
/// article "een". The macOS app folds both.
pub(super) fn normalize_word(word: &str) -> String {
    let folded = fold_latin(word);
    if folded == "een" && word.to_lowercase() != "een" {
        return NUMERAL_ONE.to_owned();
    }
    folded
}
