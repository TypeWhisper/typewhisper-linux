//! `GermanNumberWordParser` of the macOS app.

use super::{Kind, ParsedWords, Scales, decimal_digits, fold_latin};

fn unit_value(word: &str) -> Option<i64> {
    Some(match word {
        "null" => 0,
        "eins" | "ein" | "eine" | "einen" | "einem" | "einer" => 1,
        "zwei" => 2,
        "drei" => 3,
        "vier" => 4,
        "funf" | "fuenf" => 5,
        "sechs" => 6,
        "sieben" => 7,
        "acht" => 8,
        "neun" => 9,
        _ => return None,
    })
}

fn teen_value(word: &str) -> Option<i64> {
    Some(match word {
        "zehn" => 10,
        "elf" => 11,
        "zwolf" | "zwoelf" => 12,
        "dreizehn" => 13,
        "vierzehn" => 14,
        "funfzehn" | "fuenfzehn" => 15,
        "sechzehn" => 16,
        "siebzehn" => 17,
        "achtzehn" => 18,
        "neunzehn" => 19,
        _ => return None,
    })
}

/// With common spelling variants of speech models.
fn tens_value(word: &str) -> Option<i64> {
    Some(match word {
        "zwanzig" => 20,
        "dreissig" | "dreizig" => 30,
        "vierzig" => 40,
        "funfzig" | "fuenfzig" => 50,
        "sechzig" => 60,
        "siebzig" => 70,
        "achtzig" => 80,
        "neunzig" => 90,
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
    if words[0] == "minus" {
        negative = true;
        index += 1;
        if index >= words.len() {
            return None;
        }
    }

    let (value, next) = parse_integer(words, index)?;
    index = next;
    let mut replacement = value.to_string();
    let mut kind = Kind::Number;
    if index < words.len() && words[index] == "komma" {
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

fn parse_integer(words: &[String], start: usize) -> Option<(i64, usize)> {
    if start >= words.len() {
        return None;
    }
    let mut scales = Scales::default();
    let mut current: i64 = 0;
    let mut index = start;
    let mut consumed = false;
    let mut last_was_plain_small_number = false;
    // Where the count before a "hundert" starts, and the group before it.
    let mut count: Option<(usize, i64)> = None;
    // Where the words after the last scale start, with the group a word
    // with a thousand in it holds after its thousand.
    let mut after_scale: Option<(usize, i64)> = None;
    // Whether the last word was a unit with no tens before it, as "drei" in
    // "hundert drei und zwanzig".
    let mut unit_before_und = false;

    while index < words.len() {
        let word = words[index].as_str();

        // The macOS app joins "und" only to a number below ten and writes
        // "103 und 20" here.
        if word == "und"
            && unit_before_und
            && index + 1 < words.len()
            && let Some(ten) = tens_value(&words[index + 1])
        {
            current += ten;
            index += 2;
            consumed = true;
            last_was_plain_small_number = false;
            unit_before_und = false;
            continue;
        }

        if word == "hundert" {
            let Some(group) = scales.times_hundred(current) else {
                // "zweihundert drei hundert": the count belongs to this
                // hundert, so the number ends before it.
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
            unit_before_und = false;
            count = None;
            continue;
        }

        if matches!(word, "tausend" | "million" | "millionen") {
            // "Millionen" always counts something said before it. Without a
            // number word there, as in "200 Millionen" or "Millionen
            // Menschen", it is no number of its own.
            if word == "millionen" && !consumed {
                break;
            }
            let scale = if word == "tausend" { 1_000 } else { 1_000_000 };
            if !scales.push(current, scale, true) {
                // "tausend zwei tausend": the group after the last scale
                // counts this one, so the number ends before that group.
                // In "zweitausenddreihundert tausend" the first word keeps its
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
            unit_before_und = false;
            count = None;
            continue;
        }

        let allows_article_one = allows_article_one(index, words);
        let Some(value) = parse_compound(word, allows_article_one) else {
            break;
        };
        // A zero is a number of its own: "null zwanzig" is two numbers, and
        // "tausend null" ends before the zero. The macOS app writes 20 and
        // 1000.
        if value == 0 {
            if !consumed {
                index += 1;
                consumed = true;
            }
            break;
        }
        // "zweitausend drei tausend" is 2000 and 3000, as "zwei tausend drei
        // tausend" is. The macOS app adds the words and writes 2003000.
        if word.contains("tausend") {
            let Some(group) = scales.push_thousands_word(current, value) else {
                break;
            };
            current = group;
            index += 1;
            after_scale = Some((index, group));
            consumed = true;
            last_was_plain_small_number = false;
            unit_before_und = false;
            count = None;
            continue;
        }
        if (last_was_plain_small_number && value < 10) || !scales.continues(current, value) {
            break;
        }
        count = (value < 100).then_some((index, current));
        current = current.saturating_add(value);
        index += 1;
        consumed = true;
        last_was_plain_small_number = value < 10 && !allows_article_one;
        unit_before_und = value < 10 && current % 100 < 10;
    }

    consumed.then_some((scales.value(current), index))
}

fn parse_decimal_digits(words: &[String], start: usize) -> (String, usize) {
    decimal_digits(
        words,
        start,
        |word| direct_unit_value(word, false),
        |index| {
            let value = parse_under_hundred(words.get(index)?, true)?;
            Some((value, index + 1))
        },
    )
}

/// A number in one word, such as "zweitausenddreihundertvierundzwanzig". It
/// has one "tausend" at most, so "tausendtausend" is no number, and less
/// than a thousand after it. The macOS app reads the rest after each
/// "tausend" as a number of its own, one call deeper each time, and a long
/// enough word overflows the stack.
fn parse_compound(word: &str, allow_article_one: bool) -> Option<i64> {
    if let Some((prefix, suffix)) = word.split_once("tausend") {
        let prefix = if prefix.is_empty() {
            1
        } else {
            parse_hundreds(prefix, true)?
        };
        let suffix = if suffix.is_empty() {
            0
        } else {
            parse_hundreds(suffix, true).filter(|suffix| *suffix < 1_000)?
        };
        return Some(prefix * 1_000 + suffix);
    }
    parse_hundreds(word, allow_article_one)
}

/// A number in one word without "tausend", such as "dreihundertvier".
fn parse_hundreds(word: &str, allow_article_one: bool) -> Option<i64> {
    if let Some(direct) = direct_value(word, allow_article_one) {
        return Some(direct);
    }
    if let Some((prefix, suffix)) = word.split_once("hundert") {
        let prefix = if prefix.is_empty() {
            1
        } else {
            parse_under_hundred(prefix, true)?
        };
        let suffix = if suffix.is_empty() {
            0
        } else {
            parse_under_hundred(suffix, true)?
        };
        return Some(prefix * 100 + suffix);
    }
    parse_under_hundred(word, allow_article_one)
}

fn parse_under_hundred(word: &str, allow_article_one: bool) -> Option<i64> {
    if let Some(direct) = direct_value(word, allow_article_one) {
        return Some(direct);
    }
    let (prefix, suffix) = word.split_once("und")?;
    let unit = direct_unit_value(prefix, true)?;
    if !(1..10).contains(&unit) {
        return None;
    }
    Some(unit + tens_value(suffix)?)
}

fn direct_value(word: &str, allow_article_one: bool) -> Option<i64> {
    direct_unit_value(word, allow_article_one)
        .or_else(|| teen_value(word))
        .or_else(|| tens_value(word))
}

/// "ein", "eine" and the like count as 1 only where `allows_article_one`
/// says so; "eins" always does.
fn direct_unit_value(word: &str, allow_article_one: bool) -> Option<i64> {
    let value = unit_value(word)?;
    if value == 1 && word != "eins" && !allow_article_one {
        return None;
    }
    Some(value)
}

fn allows_article_one(index: usize, words: &[String]) -> bool {
    let Some(next) = words.get(index + 1) else {
        return false;
    };
    match next.as_str() {
        "hundert" | "tausend" | "million" | "millionen" => true,
        // "ein Komma fünf" and "ein und zwanzig", but not "ein Komma setzen".
        "komma" => words[index] == "ein" && !parse_decimal_digits(words, index + 2).0.is_empty(),
        "und" => {
            words[index] == "ein"
                && words
                    .get(index + 2)
                    .is_some_and(|word| tens_value(word).is_some())
        }
        _ => false,
    }
}

pub(super) fn normalize_word(word: &str) -> String {
    fold_latin(word).replace('ß', "ss")
}
