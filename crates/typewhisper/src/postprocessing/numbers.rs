//! Spoken numbers to digits: a port of `NumberWordNormalizer` and the parsers
//! in `TW/Services/NumberNormalization/` of the macOS app, for English,
//! German, French, Spanish, Dutch, Polish, Chinese and Japanese.
//!
//! As with Swift's `Character`, a character here is a grapheme cluster.

mod context;
mod dutch;
mod english;
mod french;
mod german;
mod han;
mod latin;
mod polish;
mod spanish;

use std::collections::HashSet;
use std::sync::LazyLock;

use gtk::glib;
use regex::Regex;
use unicode_segmentation::UnicodeSegmentation;

use super::language_code;
use latin::LatinNumbers;

const SUPPORTED_LANGUAGES: &[&str] = &["en", "de", "fr", "es", "nl", "pl", "zh", "ja"];

/// The most words one number takes. A candidate ends here at the latest, so
/// the parsers see at most this many words for each word of a text, however
/// long a run without punctuation is. The longest number words, as "nine
/// hundred ninety nine million nine hundred ninety nine thousand nine
/// hundred ninety nine", are far shorter; a longer run of spoken digits
/// becomes two numbers.
const MAX_NUMBER_WORDS: usize = 64;

#[cfg(test)]
thread_local! {
    /// The words of the candidates handed to the parsers, for a test of the
    /// work per word.
    static CANDIDATE_WORDS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// Words that follow 十分 ("very") and start like a counter, as 钟 in 十分钟情.
const HAN_WORDS_AFTER_LEXICAL: &[&str] = &["钟情", "钟爱", "鐘情", "鐘愛"];
/// Han words that start with a number character but are no number, such as
/// 万一 ("in case").
const HAN_LEXICAL_NUMBER_WORDS: &[&str] = &[
    "萬能", "万能", "萬一", "万一", "萬分", "万分", "百般", "百姓",
];
/// Characters in front of a bare unit that make it an approximation, as in
/// 幾千 or 成千上萬.
const HAN_APPROXIMATION_PREFIXES: &[&str] = &["幾", "几", "數", "数", "上", "成"];
const HAN_LARGE_UNITS: &[char] = &['万', '萬', '亿', '億'];
const HAN_UNITS: &[char] = &['万', '萬', '亿', '億', '十', '百', '千'];
const HAN_FRACTIONAL_DIGITS: &[char] = &[
    '零', '〇', '一', '二', '两', '兩', '三', '四', '五', '六', '七', '八', '九',
];
const CJK_NUMBER_CHARACTERS: &str = "零〇一二两兩三四五六七八九十百千万萬亿億点點負负";
/// Counters and units after which a Han numeral is a number, in Chinese and
/// Japanese, as in 二十三个 or 千円. Characters that often continue a word
/// that starts with a numeral are missing: 家, 里, 头, 代 and 位, for 百家,
/// 千里, 千头万绪, 千代田 and 十位数.
const HAN_COUNTERS: &[&str] = &[
    // Things and people.
    "个", "個", "箇", "人", "名", "件", "本", "枚", "台", "辆", "輛", "只", "隻", "条", "條", "张",
    "張", "册", "冊", "匹", "杯", "瓶", "碗", "盒", "箱", "袋", "双", "雙", "套", "份", "种", "種",
    "类", "類", "样", "樣", "项", "項", "组", "組", "队", "隊", "班", "页", "頁", "章", "节", "節",
    "课", "課", "题", "題", "道", "场", "場", "届", "屆", "期", "层", "層", "楼", "樓", "階",
    // Times.
    "次", "回", "遍", "趟", "倍", "岁", "歲", "歳", "才", "年", "月", "日", "号", "號", "天", "周",
    "週", "星期", "世纪", "世紀", "小时", "小時", "时", "時", "分", "分钟", "分鐘", "秒",
    // Money and measures.
    "元", "円", "块", "塊", "角", "美元", "欧元", "歐元", "英镑", "英鎊", "港币", "港幣", "米",
    "公里", "公尺", "厘米", "公分", "毫米", "公斤", "斤", "克", "吨", "噸", "升", "毫升", "度",
    // Approximations, as in 一百多个 or 三十几岁.
    "多", "余", "餘", "几", "幾",
];
/// Words between the two numbers of a range, as in 二十到三十人 or
/// 十から二十人.
const HAN_RANGE_WORDS: &[&str] = &["到", "至", "から", "～", "〜"];
/// Words that start with a Han numeral and a counter but are no number,
/// such as 十分 ("enough", "very") and 万歳 ("hurray").
const HAN_WORDS_WITH_COUNTERS: &[&str] = &[
    "十分",
    "百分",
    "千分",
    "十二分",
    "万人",
    "萬人",
    "百人一首",
    "十人十色",
    "万年",
    "萬年",
    "万歳",
    "萬歳",
    "万岁",
    "萬歲",
    "千歳",
    "百日",
    "千日",
    "百度",
    "千层",
    "千層",
];

/// Whether there are number words for `language`.
pub fn supports(language: &str) -> bool {
    language_code(language).is_some_and(|code| SUPPORTED_LANGUAGES.contains(&code.as_str()))
}

/// Ordinary words in `language` that another language's parser reads as a
/// number, such as Polish `ten` ("this") and `one` ("they") for English.
pub fn ordinary_words(language: &str) -> &'static [&'static str] {
    language_code(language).map_or(&[], |code| context::ordinary_words(&code))
}

/// Writes the number words of `language` in `text` as digits. A whole number
/// below `minimum_value` keeps its words; decimals and digit sequences always
/// become digits. Words in `preserved_standalone_words`, in lower case, stay
/// as they are when they form a number on their own.
pub fn normalize(
    text: &str,
    language: &str,
    minimum_value: u64,
    preserved_standalone_words: &HashSet<String>,
) -> String {
    let Some(code) = language_code(language)
        .filter(|code| SUPPORTED_LANGUAGES.contains(&code.as_str()))
        .filter(|_| !text.is_empty())
    else {
        return text.to_owned();
    };

    let tokens = tokenize(text);
    if !tokens.iter().any(|token| token.kind.is_word()) {
        return text.to_owned();
    }

    let parser = latin_parser(&code);
    let words = Words::new(&tokens, parser);
    let mut latin = parser.map(|parser| {
        LatinNumbers::new(
            &tokens,
            &words,
            &code,
            parser,
            minimum_value,
            preserved_standalone_words,
        )
    });
    let mut result = String::with_capacity(text.len());
    let mut index = 0;
    while index < tokens.len() {
        if let Some(decimal) = parse_digit_decimal(index, &tokens, &code) {
            result.push_str(&decimal.words.value);
            index = decimal.end_index;
        } else if let Some(word) = words.of_token[index]
            && let Some(latin) = &mut latin
        {
            index = latin.append(word, &mut result);
        } else if let Some(word) = words.of_token[index]
            && let Some(parsed) = parse_number(word, words.end(word), &words, &tokens, &code, None)
        {
            let preserved = parsed.end_index == index + 1
                && preserved_standalone_words.contains(&tokens[index].text.to_lowercase());
            if !preserved && parsed.words.should_normalize(minimum_value) {
                result.push_str(&parsed.words.value);
            } else {
                // The whole expression is consumed, also where it keeps its words.
                push_tokens(&tokens[index..parsed.end_index], &mut result);
            }
            index = parsed.end_index;
        } else {
            result.push_str(&tokens[index].text);
            index += 1;
        }
    }
    result
}

fn push_tokens(tokens: &[Token], result: &mut String) {
    for token in tokens {
        result.push_str(&token.text);
    }
}

/// What a parser made of the words at the start of a candidate.
#[derive(Clone, Debug, PartialEq, Eq)]
struct ParsedWords {
    value: String,
    consumed_words: usize,
    kind: Kind,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Kind {
    Number,
    Decimal,
    DigitSequence,
    /// Words that stay as they are, read as a whole so that no part of them
    /// becomes digits on its own.
    Unchanged,
}

impl ParsedWords {
    fn new(value: String, consumed_words: usize, kind: Kind) -> Self {
        Self {
            value,
            consumed_words,
            kind,
        }
    }

    fn number(value: String, consumed_words: usize) -> Self {
        Self::new(value, consumed_words, Kind::Number)
    }

    fn unchanged(consumed_words: usize) -> Self {
        Self::new(String::new(), consumed_words, Kind::Unchanged)
    }

    fn should_normalize(&self, minimum_value: u64) -> bool {
        if self.kind == Kind::Unchanged {
            return false;
        }
        if minimum_value == 0 || self.kind != Kind::Number {
            return true;
        }
        self.magnitude()
            .is_some_and(|number| number >= minimum_value)
    }

    /// The number without its sign, or `None` for decimals and digit
    /// sequences.
    fn magnitude(&self) -> Option<u64> {
        if self.kind != Kind::Number {
            return None;
        }
        // Parsers emit ASCII digits, optionally signed and with an ordinal suffix.
        let value = self.value.trim_start_matches('-');
        let digits = value.bytes().take_while(u8::is_ascii_digit).count();
        value[..digits].parse().ok()
    }

    /// Whether the value has an ordinal suffix, as "21st".
    fn is_ordinal(&self) -> bool {
        self.kind == Kind::Number && self.value.ends_with(|c: char| c.is_ascii_alphabetic())
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum TokenKind {
    Word,
    Digit,
    CjkNumber,
    Other,
}

impl TokenKind {
    fn is_word(self) -> bool {
        matches!(self, Self::Word | Self::CjkNumber)
    }
}

#[derive(Clone, Debug)]
struct Token {
    text: String,
    kind: TokenKind,
}

struct ParsedNumber {
    words: ParsedWords,
    end_index: usize,
}

/// `3 point 6` in French or `3 komma 5` in German, where the speech model
/// wrote the digits already. The German spoken comma would otherwise make
/// it "3, 5"; the macOS app reads only the French one.
fn parse_digit_decimal(index: usize, tokens: &[Token], code: &str) -> Option<ParsedNumber> {
    let (word, separator) = match code {
        "fr" => ("point", "."),
        "de" => ("komma", ","),
        _ => return None,
    };
    let matches = index + 4 < tokens.len()
        && tokens[index].kind == TokenKind::Digit
        && is_word_connector(&tokens[index + 1].text)
        && tokens[index + 2].kind.is_word()
        && fold_latin(&tokens[index + 2].text) == word
        && is_word_connector(&tokens[index + 3].text)
        && tokens[index + 4].kind == TokenKind::Digit;
    matches.then(|| ParsedNumber {
        words: ParsedWords::new(
            format!(
                "{}{separator}{}",
                tokens[index].text,
                tokens[index + 4].text
            ),
            1,
            Kind::Decimal,
        ),
        end_index: index + 5,
    })
}

/// A Latin-script parser and the word normalization it expects.
#[derive(Clone, Copy)]
struct LatinParser {
    normalize_word: fn(&str) -> String,
    parse: fn(&[String]) -> Option<ParsedWords>,
}

fn latin_parser(code: &str) -> Option<LatinParser> {
    Some(match code {
        "en" => LatinParser {
            normalize_word: english::normalize_word,
            parse: english::parse,
        },
        "de" => LatinParser {
            normalize_word: german::normalize_word,
            parse: german::parse,
        },
        "fr" => LatinParser {
            normalize_word: french::normalize_word,
            parse: french::parse,
        },
        "es" => LatinParser {
            normalize_word: spanish::normalize_word,
            parse: spanish::parse,
        },
        "nl" => LatinParser {
            normalize_word: dutch::normalize_word,
            parse: dutch::parse,
        },
        "pl" => LatinParser {
            normalize_word: polish::normalize_word,
            parse: polish::parse,
        },
        _ => return None,
    })
}

/// The words of a text. A number candidate runs from a word to the end of
/// its run, the words that only spaces or hyphens separate, so a run without
/// punctuation can span the whole text. Its words are prepared once and the
/// parsers borrow them.
struct Words<'a> {
    /// The token of each word.
    tokens: Vec<usize>,
    /// The word of each token that is one.
    of_token: Vec<Option<usize>>,
    /// The end of the run of each word, as a word index.
    run_ends: Vec<usize>,
    /// The words as the Latin parser expects them, or as they are for Han.
    normalized: Vec<String>,
    texts: Vec<&'a str>,
}

impl<'a> Words<'a> {
    fn new(tokens: &'a [Token], parser: Option<LatinParser>) -> Self {
        let word_tokens: Vec<usize> = (0..tokens.len())
            .filter(|&index| tokens[index].kind.is_word())
            .collect();
        let mut of_token = vec![None; tokens.len()];
        for (word, &token) in word_tokens.iter().enumerate() {
            of_token[token] = Some(word);
        }
        let mut run_ends = vec![0; word_tokens.len()];
        for word in (0..word_tokens.len()).rev() {
            let token = word_tokens[word];
            let joined = word_tokens.get(word + 1) == Some(&(token + 2))
                && is_word_connector(&tokens[token + 1].text);
            run_ends[word] = if joined { run_ends[word + 1] } else { word + 1 };
        }
        let (normalized, texts) = match parser {
            Some(parser) => (
                word_tokens
                    .iter()
                    .map(|&token| (parser.normalize_word)(&tokens[token].text))
                    .collect(),
                Vec::new(),
            ),
            None => (
                Vec::new(),
                word_tokens
                    .iter()
                    .map(|&token| tokens[token].text.as_str())
                    .collect(),
            ),
        };
        Self {
            tokens: word_tokens,
            of_token,
            run_ends,
            normalized,
            texts,
        }
    }

    /// The end of the longest candidate that starts at `word`.
    fn end(&self, word: usize) -> usize {
        self.run_ends[word].min(word + MAX_NUMBER_WORDS)
    }

    /// Whether only a space or hyphen separates `word` from the one after it.
    fn joins_next(&self, word: usize) -> bool {
        self.run_ends[word] > word + 1
    }
}

/// The number at the start of the words from `word` to `end`.
fn parse_number(
    word: usize,
    end: usize,
    words: &Words,
    tokens: &[Token],
    code: &str,
    parser: Option<LatinParser>,
) -> Option<ParsedNumber> {
    let index = words.tokens[word];
    let run = word..end;
    #[cfg(test)]
    CANDIDATE_WORDS.with(|count| count.set(count.get() + run.len()));

    if parser.is_none() && (code == "zh" || code == "ja") {
        let text = words.texts[word];
        if is_han_lexical_number_word(index, text, tokens) {
            return None;
        }
        if index > 1
            && tokens[index - 1].kind == TokenKind::Other
            && tokens[index - 1].text == "."
            && tokens[index - 2].kind == TokenKind::Digit
            && should_preserve_han_run_after_period(text)
        {
            return None;
        }
    }
    let parsed = parse_words(words, run.clone(), code, parser)?;

    if parsed.consumed_words == 0 || parsed.consumed_words > run.len() {
        return None;
    }
    // "null tausend": a zero counts no scale, and the scale word on its own
    // would be 1000, so both stay words. The macOS app writes 1000.
    let next = word + parsed.consumed_words;
    let parsed = if parser.is_some()
        && parsed.kind == Kind::Number
        && parsed.value.trim_start_matches('-') == "0"
        && next < run.end
        && parse_words(words, next..next + 1, code, parser)
            .is_some_and(|alone| is_scale_value(&alone))
    {
        ParsedWords::unchanged(parsed.consumed_words + 1)
    } else {
        parsed
    };
    let final_token = words.tokens[word + parsed.consumed_words - 1];
    if parser.is_none() && is_part_of_han_word(tokens, index, final_token + 1) {
        return None;
    }
    Some(ParsedNumber {
        words: parsed,
        end_index: final_token + 1,
    })
}

/// What the parser of `code` makes of the words in `range`.
fn parse_words(
    words: &Words,
    range: std::ops::Range<usize>,
    code: &str,
    parser: Option<LatinParser>,
) -> Option<ParsedWords> {
    match parser {
        Some(parser) => (parser.parse)(&words.normalized[range]),
        None => match code {
            "zh" => han::parse(&words.texts[range], true),
            "ja" => han::parse(&words.texts[range], false),
            _ => None,
        },
    }
}

/// A scale word right after digits, as in "20 mil euros" or "20 tausend":
/// the speech model wrote its count as digits, so the word on its own is no
/// number, and the expression it starts stays as it is. The macOS app writes
/// "20 1000 euros".
fn is_scale_after_digits(
    index: usize,
    word: usize,
    words: &Words,
    tokens: &[Token],
    code: &str,
    parser: Option<LatinParser>,
) -> bool {
    let before = match index.checked_sub(1).map(|previous| &tokens[previous]) {
        Some(previous) if is_word_connector(&previous.text) => {
            index.checked_sub(2).map(|previous| &tokens[previous])
        }
        previous => previous,
    };
    before.is_some_and(|token| token.kind == TokenKind::Digit)
        && parse_words(words, word..word + 1, code, parser)
            .is_some_and(|alone| is_scale_value(&alone))
}

/// The digits of a decimal part from `start`: zeros, then a number from ten
/// to 99 said as one, as "fünfundzwanzig" in "zwei komma fünfundzwanzig",
/// or digits said one by one, as "zwei fünf". `digit` reads a digit word and
/// `below_hundred` a number below a hundred at a word index, with the index
/// after it. The macOS app reads only digits said one by one, so "zwei komma
/// fünfundzwanzig" is "2 komma 25" there.
fn decimal_digits(
    words: &[String],
    start: usize,
    digit: impl Fn(&str) -> Option<i64>,
    below_hundred: impl Fn(usize) -> Option<(i64, usize)>,
) -> (String, usize) {
    let mut digits = String::new();
    let mut index = start;
    while words.get(index).and_then(|word| digit(word)) == Some(0) {
        digits.push('0');
        index += 1;
    }
    if let Some((value, next)) = below_hundred(index).filter(|(value, _)| (10..100).contains(value))
    {
        return (format!("{digits}{value}"), next);
    }
    while let Some(value) = words.get(index).and_then(|word| digit(word)) {
        digits.push_str(&value.to_string());
        index += 1;
    }
    (digits, index)
}

/// A whole number that is a power of ten from 100 on, as a scale word on its
/// own gives.
fn is_scale_value(parsed: &ParsedWords) -> bool {
    parsed.kind == Kind::Number
        && parsed.value.len() >= 3
        && parsed.value.starts_with('1')
        && parsed.value[1..].bytes().all(|digit| digit == b'0')
}

fn tokenize(text: &str) -> Vec<Token> {
    let mut tokens: Vec<Token> = Vec::new();
    for grapheme in text.graphemes(true) {
        let kind = token_kind(grapheme);
        match tokens.last_mut() {
            Some(last) if last.kind == kind => last.text.push_str(grapheme),
            _ => tokens.push(Token {
                text: grapheme.to_owned(),
                kind,
            }),
        }
    }
    merging_adjacent_numeric_runs(tokens)
}

fn is_numeric_run(kind: TokenKind) -> bool {
    matches!(kind, TokenKind::Digit | TokenKind::CjkNumber)
}

/// Joins digits and Han numerals that touch, as in `1万2千`, into one token.
fn merging_adjacent_numeric_runs(tokens: Vec<Token>) -> Vec<Token> {
    let mut result = Vec::with_capacity(tokens.len());
    let mut index = 0;
    'runs: while index < tokens.len() {
        if !is_numeric_run(tokens[index].kind) {
            result.push(tokens[index].clone());
            index += 1;
            continue;
        }

        let mut end = index;
        let mut text = String::new();
        let mut contains_cjk_number = false;
        while end < tokens.len() && is_numeric_run(tokens[end].kind) {
            if tokens[end].kind == TokenKind::Digit
                && !text.is_empty()
                && let Some(lexical) = HAN_LEXICAL_NUMBER_WORDS
                    .iter()
                    .find(|word| text.ends_with(*word))
            {
                // A digit run must not merge into a lexical word: in
                // 万一5个人都来了 the 万一 is "in case", not a number. Mixed
                // numbers such as 1万5 keep merging because 万 alone is never
                // lexical. Merging resumes after the protected word.
                let number_part = &text[..text.len() - lexical.len()];
                if !number_part.is_empty() {
                    result.push(Token {
                        text: number_part.to_owned(),
                        kind: TokenKind::CjkNumber,
                    });
                }
                result.push(Token {
                    text: (*lexical).to_owned(),
                    kind: TokenKind::CjkNumber,
                });
                index = end;
                continue 'runs;
            }
            text.push_str(&tokens[end].text);
            contains_cjk_number |= tokens[end].kind == TokenKind::CjkNumber;
            end += 1;
        }

        if contains_cjk_number {
            result.push(Token {
                text,
                kind: TokenKind::CjkNumber,
            });
        } else {
            result.extend_from_slice(&tokens[index..end]);
        }
        index = end;
    }
    result
}

fn is_han_lexical_number_word(index: usize, text: &str, tokens: &[Token]) -> bool {
    if HAN_LEXICAL_NUMBER_WORDS.contains(&text) {
        return true;
    }

    if index > 0
        && tokens[index - 1].kind == TokenKind::Word
        && let Some(left) = tokens[index - 1].text.graphemes(true).next_back()
    {
        // Approximations attach the prefix directly to bare units (幾千, 數百,
        // 成千上萬). Count labels such as 总数, 人数 and 訂單數 end in the same
        // character, so the prefix only approximates a number without digits:
        // 數百 stays, 总数一百 becomes 总数100. 上 and 成 only approximate with
        // 百, 千 and 万; before 十 they end words such as 完成十项 and 楼上十个.
        if HAN_APPROXIMATION_PREFIXES.contains(&left)
            && is_bare_han_unit_run(text)
            && !(text.starts_with('十') && (left == "上" || left == "成"))
        {
            return true;
        }
        if HAN_LEXICAL_NUMBER_WORDS.contains(&format!("{left}{text}").as_str()) {
            return true;
        }
    }

    if index + 1 < tokens.len()
        && tokens[index + 1].kind == TokenKind::Word
        && let Some(right) = tokens[index + 1].text.graphemes(true).next()
        && HAN_LEXICAL_NUMBER_WORDS.contains(&format!("{text}{right}").as_str())
    {
        return true;
    }

    false
}

fn should_preserve_han_run_after_period(text: &str) -> bool {
    let Some(first) = text.chars().next() else {
        return false;
    };
    // Don't rewrite fractional scaling (1.5万) or create a second decimal
    // point in compact text such as 1.二點五.
    if first.is_ascii_digit() || text.contains(['点', '點']) {
        return true;
    }
    if !HAN_FRACTIONAL_DIGITS.contains(&first) {
        return false;
    }
    // Preserve possible fractional scaling (五万), but not Han cardinals with
    // internal place values (二十, 一萬二千).
    text.chars()
        .skip_while(|c| HAN_FRACTIONAL_DIGITS.contains(c) || c.is_ascii_digit())
        .all(|c| HAN_LARGE_UNITS.contains(&c))
}

/// Whether the Han numeral in `tokens[start..end]` is part of a word or
/// name rather than a number, as the 千 of 千葉県 or the 十 of 十分に
/// ("enough"). Without a dictionary this errs towards keeping the
/// characters. A numeral is a number before a counter such as 个 or 円,
/// before kana if it has a digit in it (二十三の, but not 万が一), before a
/// range to another number (二十到三十人), and where it stands on its own,
/// unless it is a bare unit such as 十 or 千万 right after another Han
/// character (秋千). The macOS app converts them all.
fn is_part_of_han_word(tokens: &[Token], start: usize, end: usize) -> bool {
    let numeral: String = tokens[start..end]
        .iter()
        .filter(|token| token.kind == TokenKind::CjkNumber)
        .map(|token| token.text.as_str())
        .collect();
    let following: String = tokens[end..]
        .iter()
        .flat_map(|token| token.text.chars())
        .take(4)
        .collect();
    if HAN_WORDS_WITH_COUNTERS.iter().any(|word| {
        word.strip_prefix(numeral.as_str()).is_some_and(|rest| {
            !rest.is_empty()
                && following.starts_with(rest)
                && !starts_longer_counter(&following, rest)
        })
    }) {
        return true;
    }

    // マイナス before the numeral makes it a number.
    let bare = tokens[start].kind == TokenKind::CjkNumber && is_bare_han_unit_run(&numeral);
    match following.chars().next() {
        _ if starts_range(&following) => false,
        Some(next) if is_han(next) => !HAN_COUNTERS
            .iter()
            .any(|counter| following.starts_with(counter)),
        Some(next) if is_kana(next) => bare,
        _ => {
            bare && start
                .checked_sub(1)
                .and_then(|previous| tokens[previous].text.chars().next_back())
                .is_some_and(is_han)
        }
    }
}

/// Whether a counter that is longer than `rest`, the end of a word such as
/// 十分, starts `following`: 十分钟 is ten minutes. In 十分钟情 ("deeply in
/// love") the 钟 belongs to the next word.
fn starts_longer_counter(following: &str, rest: &str) -> bool {
    HAN_COUNTERS.iter().any(|counter| {
        counter.len() > rest.len() && counter.starts_with(rest) && following.starts_with(counter)
    }) && !HAN_WORDS_AFTER_LEXICAL
        .iter()
        .any(|word| following[rest.len()..].starts_with(word))
}

/// Whether `following` starts with a range word and the number after it.
fn starts_range(following: &str) -> bool {
    HAN_RANGE_WORDS.iter().any(|word| {
        following
            .strip_prefix(word)
            .and_then(|rest| rest.chars().next())
            .is_some_and(|next| {
                next.is_ascii_digit()
                    || HAN_FRACTIONAL_DIGITS.contains(&next)
                    || HAN_UNITS.contains(&next)
            })
    })
}

fn is_han(character: char) -> bool {
    HAN.is_match(character.encode_utf8(&mut [0; 4]))
}

fn is_kana(character: char) -> bool {
    KANA.is_match(character.encode_utf8(&mut [0; 4]))
}

fn is_bare_han_unit_run(text: &str) -> bool {
    !text.is_empty() && text.chars().all(|c| HAN_UNITS.contains(&c))
}

/// Decimal digits, as Foundation's `decimalDigits`.
static DIGITS: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^\p{Nd}+$").expect("valid"));
/// Letters and marks, as Foundation's `letters`.
static LETTERS: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^[\p{L}\p{M}]+$").expect("valid"));
/// A Han character: kanji or hanzi.
static HAN: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^\p{Han}$").expect("valid"));
/// A hiragana or katakana character.
static KANA: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^[\p{Hiragana}\p{Katakana}]$").expect("valid"));

fn token_kind(grapheme: &str) -> TokenKind {
    let mut chars = grapheme.chars();
    if let (Some(single), None) = (chars.next(), chars.next())
        && CJK_NUMBER_CHARACTERS.contains(single)
    {
        TokenKind::CjkNumber
    } else if DIGITS.is_match(grapheme) {
        TokenKind::Digit
    } else if LETTERS.is_match(grapheme) {
        TokenKind::Word
    } else {
        TokenKind::Other
    }
}

/// Spaces and hyphens between the words of one number. A number ends at a
/// line break, so "twenty" and "three" on two lines stay two numbers. The
/// macOS app joins them and drops the line break.
fn is_word_connector(text: &str) -> bool {
    !text.is_empty()
        && text
            .chars()
            .all(|c| (c.is_whitespace() && !is_line_break(c)) || c == '-' || c == '\u{2011}')
}

pub(super) fn is_line_break(character: char) -> bool {
    matches!(
        character,
        '\n' | '\r' | '\u{0B}' | '\u{0C}' | '\u{85}' | '\u{2028}' | '\u{2029}'
    )
}

/// The scale words of one spoken number, such as "dos mil millones". A scale
/// larger than every one before it multiplies all that was said so far, so
/// "mil millones" is 10^9; a smaller one adds its count. The macOS app adds
/// both and reads "mil millones" as 1001000.
#[derive(Default)]
struct Scales {
    total: i64,
    last: i64,
    largest: i64,
    /// The total and the index behind the largest scale word.
    after_largest: Option<(i64, usize)>,
    ended_after_largest: bool,
}

impl Scales {
    /// Applies `scale` to `current`, the group said before it. A scale word
    /// without a group counts once where `bare_counts_one`. Returns `false`
    /// and changes nothing for a scale that cannot follow the ones before, as
    /// the second "mil" in "mil doscientos mil". The parsers then end the
    /// number before the group that counts it, so this is 1000 and 200000.
    fn push(&mut self, current: i64, scale: i64, bare_counts_one: bool) -> bool {
        if self.last == 0 || scale < self.last {
            let count = match current {
                0 if bare_counts_one => 1,
                0 => return false,
                count => count,
            };
            self.total = self.total.saturating_add(count.saturating_mul(scale));
        } else if scale > self.largest {
            self.total = self.total.saturating_add(current).saturating_mul(scale);
        } else {
            // "cinco mil millones seis mil millones": everything behind the
            // first "millones" is the next number.
            if scale > self.last
                && let Some((total, _)) = self.after_largest
            {
                self.total = total;
                self.ended_after_largest = true;
            }
            return false;
        }
        self.last = scale;
        self.largest = self.largest.max(scale);
        true
    }

    /// Records where the words behind the scale just applied start.
    fn mark(&mut self, index: usize) {
        if self.last == self.largest {
            self.after_largest = Some((self.total, index));
        }
    }

    /// Where the number ends when the scale that `push` refused also counts
    /// a smaller one before it.
    fn end_after_largest(&self) -> Option<usize> {
        self.after_largest
            .filter(|_| self.ended_after_largest)
            .map(|(_, index)| index)
    }

    /// A word that holds a thousand, as German "zweitausenddrei" or Dutch
    /// "tweeduizenddrie" with its `value`, applied as "zwei tausend drei":
    /// the thousand counts as a scale, so a "tausend" after it starts a new
    /// number. Returns the group after the thousand, or `None` where the
    /// number ends before the word, as after a group or another thousand.
    fn push_thousands_word(&mut self, current: i64, value: i64) -> Option<i64> {
        (current == 0 && self.push(value / 1_000, 1_000, true)).then_some(value % 1_000)
    }

    /// Whether `value`, said after the group `current`, fills a lower place
    /// of the same number, as "drei" after "zwanzig" or "zwanzig" after
    /// "hundert". In "zehn zwanzig" or "vingt trente" each word is a number
    /// of its own, as is a zero after a number. The group stays below the
    /// last scale, so "tausend zweitausend" is two numbers too. The macOS
    /// app adds such words and writes 30 and 3000.
    fn continues(&self, current: i64, value: i64) -> bool {
        if self.last > 0 && current.saturating_add(value) >= self.last {
            return false;
        }
        if current <= 0 {
            return true;
        }
        if value <= 0 || (10..20).contains(&(current % 100)) {
            return false;
        }
        value < lowest_place(current)
    }

    /// The group `current` with "hundred" after it: the hundred multiplies
    /// the count said last, as in "neunzehn hundert" (1900) or "zweitausend
    /// drei hundert" (2300). `None` where the group has its hundreds already
    /// or the count is too large, as in "hundert hundert": the hundred then
    /// starts a number of its own. The macOS app multiplies the whole group
    /// and writes 10000.
    fn times_hundred(&self, current: i64) -> Option<i64> {
        let count = current % 1_000;
        let thousands = current - count;
        if count >= 100 || (thousands > 0 && count >= 10) {
            return None;
        }
        let group = thousands.checked_add(count.max(1).checked_mul(100)?)?;
        (self.last == 0 || group < self.last).then_some(group)
    }

    /// The sum of the scaled groups so far.
    fn total(&self) -> i64 {
        self.total
    }

    /// The whole number, with `current` as its last group.
    fn value(&self, current: i64) -> i64 {
        self.total.saturating_add(current)
    }
}

/// The place of the last nonzero digit of `value`, which is above zero: 10
/// for 120, 1000 for 2000.
fn lowest_place(value: i64) -> i64 {
    let mut place: i64 = 1;
    while let Some(next) = place.checked_mul(10)
        && value % next == 0
    {
        place = next;
    }
    place
}

/// Lower case without accents, as Foundation's case- and
/// diacritic-insensitive folding: `Fünf` becomes `funf`.
fn fold_latin(word: &str) -> String {
    glib::normalize(word, glib::NormalizeMode::Default)
        .chars()
        .filter(|c| !('\u{300}'..='\u{36f}').contains(c))
        .collect::<String>()
        .to_lowercase()
}

/// Ported from `NumberWordNormalizerTests` in the macOS app.
#[cfg(test)]
mod tests;
