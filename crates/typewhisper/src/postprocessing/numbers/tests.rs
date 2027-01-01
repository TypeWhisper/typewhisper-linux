use std::collections::HashSet;

use crate::postprocessing::normalization::normalize_text;

use super::latin::LatinNumbers;
use super::{Kind, Words, latin_parser, normalize, tokenize};

fn n(text: &str, language: &str) -> String {
    normalize(text, language, 0, &HashSet::new())
}

fn at(text: &str, language: &str, minimum_value: u64) -> String {
    normalize(text, language, minimum_value, &HashSet::new())
}

/// Where one number ends and the next starts: every number as digits, whatever
/// the sentence around it says.
fn split(text: &str, language: &str) -> String {
    let tokens = tokenize(text);
    let parser = latin_parser(language).expect("a Latin-script language");
    let words = Words::new(&tokens, Some(parser));
    let preserved = HashSet::new();
    let numbers = LatinNumbers::new(&tokens, &words, language, parser, 0, &preserved);
    let mut result = String::new();
    let mut index = 0;
    while index < tokens.len() {
        let number = words.of_token[index]
            .and_then(|word| numbers.number(word))
            .filter(|number| number.words.kind != Kind::Unchanged);
        if let Some(number) = number {
            result.push_str(&number.words.value);
            index = words.tokens[number.end - 1] + 1;
        } else {
            result.push_str(&tokens[index].text);
            index += 1;
        }
    }
    result
}

#[derive(serde::Deserialize)]
#[serde(rename_all = "camelCase")]
struct SharedCase {
    languages: Vec<String>,
    text: String,
    expected: String,
    expected_from_ten: Option<String>,
}

/// The list all apps share. `expected` applies when every number is
/// converted, `expected_from_ten` where the default setting gives another
/// result.
#[test]
fn shared_number_word_cases() {
    let cases: Vec<SharedCase> =
        serde_json::from_str(include_str!("../../../tests/fixtures/number-words.json"))
            .expect("the shared list");
    let mut wrong = Vec::new();
    for case in &cases {
        let from_ten = case.expected_from_ten.as_ref().unwrap_or(&case.expected);
        for (minimum_value, expected) in [(0, &case.expected), (10, from_ten)] {
            let result = match case.languages.as_slice() {
                [language] => at(&case.text, language, minimum_value),
                languages => normalize_text(&case.text, languages, Some(minimum_value)),
            };
            if result != *expected {
                wrong.push(format!(
                    "{:?}, from {minimum_value}: {:?} gives {result:?}, not {expected:?}",
                    case.languages, case.text
                ));
            }
        }
    }
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
}

#[test]
fn minimum_ten_preserves_small_numbers_and_converts_whole_expressions() {
    assert_eq!(
        at(
            "I was talking to one of my clients about four hundred ninety seven files",
            "en",
            10
        ),
        "I was talking to one of my clients about 497 files"
    );
    assert_eq!(
        at("Zero, Three, nine, ten, eleven", "en", 10),
        "Zero, Three, nine, 10, 11"
    );
}

#[test]
fn minimum_hundred_preserves_entire_expression_and_original_separators() {
    assert_eq!(
        at(
            "Twenty-Three, ninety\nnine, one hundred, one hundred and one",
            "en",
            100
        ),
        "Twenty-Three, ninety\nnine, 100, 101"
    );
}

#[test]
fn threshold_applies_to_magnitude_and_ordinals() {
    assert_eq!(
        at("minus nine, minus ten, negative one hundred", "en", 10),
        "minus nine, -10, -100"
    );
    assert_eq!(
        at("fourth, ninth, tenth, twenty-first", "en", 10),
        "fourth, ninth, 10th, 21st"
    );
    assert_eq!(
        at("twenty-first, one hundred first", "en", 100),
        "twenty-first, 101st"
    );
}

#[test]
fn threshold_preserves_digit_sequences_and_their_leading_zeros() {
    for (spoken, expected) in [
        ("zero zero zero one", "0001"),
        ("zero zero zero zero", "0000"),
        ("four oh oh two", "4002"),
        ("one two three", "one two three"),
    ] {
        assert_eq!(at(spoken, "en", 100), expected);
    }
}

#[test]
fn threshold_keeps_decimals_normalized_across_languages() {
    for (language, spoken, expected) in [
        ("en", "minus two point five", "-2.5"),
        ("de", "minus zwei komma fünf", "-2,5"),
        ("fr", "deux virgule cinq", "2,5"),
        ("fr", "3 point 14", "3.14"),
        ("es", "dos coma cinco", "2,5"),
        ("nl", "twee komma vijf", "2,5"),
        ("zh", "二点五", "2.5"),
        ("ja", "二点五", "2.5"),
    ] {
        assert_eq!(at(spoken, language, 100), expected, "{}", language);
    }
}

#[test]
fn threshold_across_supported_languages() {
    for (language, spoken, expected) in [
        (
            "de",
            "drei, neun, zehn, siebenundneunzig",
            "drei, neun, 10, 97",
        ),
        ("fr", "trois, neuf, dix", "trois, neuf, 10"),
        ("es", "tres, nueve, diez", "tres, nueve, 10"),
        ("nl", "drie, negen, tien", "drie, negen, 10"),
        ("zh", "三，九，十", "三，九，10"),
        ("ja", "三、九、十", "三、九、10"),
    ] {
        assert_eq!(at(spoken, language, 10), expected, "{}", language);
    }
}

#[test]
fn always_converts_small_numbers_and_threshold_leaves_existing_digits_alone() {
    assert_eq!(at("zero, three, minus nine", "en", 0), "0, 3, -9");
    assert_eq!(
        at("1 of my clients, 3rd, -2.5, 0001", "en", 100),
        "1 of my clients, 3rd, -2.5, 0001"
    );
}

#[test]
fn english_simple_numbers_normalize_to_digits() {
    assert_eq!(n("I have two questions", "en"), "I have 2 questions");
}

#[test]
fn german_simple_numbers_normalize_to_digits() {
    assert_eq!(n("ich habe zwei Fragen", "de"), "ich habe 2 Fragen");
}

#[test]
fn english_compound_number_normalizes_to_digits() {
    assert_eq!(n("twenty three files", "en"), "23 files");
}

#[test]
fn german_compound_number_normalizes_to_digits() {
    assert_eq!(n("dreiundzwanzig Dateien", "de"), "23 Dateien");
}

#[test]
fn english_scale_number_normalizes_to_digits() {
    assert_eq!(n("one thousand two hundred thirty four", "en"), "1234");
}

#[test]
fn german_scale_number_normalizes_to_digits() {
    assert_eq!(n("eintausendzweihundertvierunddreißig", "de"), "1234");
}

#[test]
fn german_millionen_without_number_word_stays_a_word() {
    assert_eq!(
        n("erreichte 200 Millionen Euro", "de"),
        "erreichte 200 Millionen Euro"
    );
    assert_eq!(n("Millionen Menschen", "de"), "Millionen Menschen");
    assert_eq!(n("zweihundert Millionen Euro", "de"), "200000000 Euro");
}

#[test]
fn english_negative_decimal_normalizes_to_digits() {
    assert_eq!(n("minus two point five", "en"), "-2.5");
}

#[test]
fn english_and_separator_does_not_merge_independent_numbers() {
    assert_eq!(n("two and three", "en"), "2 and 3");
    assert_eq!(
        n("between two and three minutes", "en"),
        "between 2 and 3 minutes"
    );
}

#[test]
fn english_hundred_and_scale_and_still_normalize() {
    assert_eq!(n("one hundred and twenty three", "en"), "123");
    assert_eq!(n("one thousand and five", "en"), "1005");
}

// Linux addition: "and" without a number after it is no part of the number.
#[test]
fn english_and_without_a_following_number_stays() {
    assert_eq!(n("one hundred and counting", "en"), "100 and counting");
    assert_eq!(n("one thousand and growing", "en"), "1000 and growing");
    assert_eq!(n("two hundred and", "en"), "200 and");
    assert_eq!(n("one thousand and one hundred", "en"), "1100");
}

#[test]
fn english_compound_ordinal_normalizes_to_digits() {
    assert_eq!(n("twenty eighth", "en"), "28th");
    assert_eq!(n("thirty first", "en"), "31st");
    assert_eq!(n("forty second", "en"), "42nd");
    assert_eq!(n("twenty third", "en"), "23rd");
    assert_eq!(n("twenty-third", "en"), "23rd");
    assert_eq!(n("one hundred first", "en"), "101st");
    assert_eq!(n("one hundred twenty first", "en"), "121st");
}

#[test]
fn english_standalone_ordinal_normalizes_to_digits() {
    assert_eq!(n("eighth", "en"), "8th");
    assert_eq!(n("twelfth", "en"), "12th");
    assert_eq!(n("twentieth", "en"), "20th");
    assert_eq!(n("thirtieth", "en"), "30th");
}

#[test]
fn english_ordinal_suffix_selection() {
    // st/nd/rd come from compounds; the th-exception (11–13) from teen ordinals.
    assert_eq!(n("twenty first", "en"), "21st");
    assert_eq!(n("twenty second", "en"), "22nd");
    assert_eq!(n("twenty third", "en"), "23rd");
    assert_eq!(n("fourth", "en"), "4th");
    assert_eq!(n("eleventh", "en"), "11th");
    assert_eq!(n("twelfth", "en"), "12th");
    assert_eq!(n("thirteenth", "en"), "13th");
}

#[test]
fn english_bare_first_second_third_are_left_unchanged() {
    assert_eq!(n("first", "en"), "first");
    assert_eq!(n("second", "en"), "second");
    assert_eq!(n("third", "en"), "third");
    assert_eq!(n("first, let's start", "en"), "first, let's start");
    assert_eq!(n("wait a second", "en"), "wait a second");
}

#[test]
fn english_ordinal_within_sentence_normalizes_to_digits() {
    assert_eq!(n("the thirty first of May", "en"), "the 31st of May");
    assert_eq!(n("every twenty fourth hour", "en"), "every 24th hour");
}

#[test]
fn english_ordinal_digit_output_is_idempotent() {
    assert_eq!(n("28th", "en"), "28th");
    assert_eq!(n("the 31st of May", "en"), "the 31st of May");
}

#[test]
fn english_digit_sequence_joins_bare_single_digits() {
    // A run of four or more bare single digits is read as one sequence
    // (phone numbers, PINs, codes, digit-by-digit years) instead of the
    // spaced individual digits the cardinal path would emit.
    assert_eq!(n("one nine eight four", "en"), "1984");
    assert_eq!(n("my pin is one two three four", "en"), "my pin is 1234");
    assert_eq!(
        n("call five five five one two one two now", "en"),
        "call 5551212 now"
    );
    assert_eq!(n("one two three four dogs", "en"), "1234 dogs");
}

#[test]
fn english_digit_sequence_reads_oh_as_zero_when_flanked() {
    assert_eq!(n("five five five oh one two three", "en"), "5550123");
    assert_eq!(n("four oh oh two", "en"), "4002");
    // A leading zero is preserved because the run is emitted as written.
    assert_eq!(n("zero one two three", "en"), "0123");
}

#[test]
fn english_short_digit_runs_stay_split() {
    // Below the four-digit threshold, dictated counting must not collapse.
    assert_eq!(n("one two three", "en"), "1 2 3");
    // "oh" is only zero when flanked by digits inside a qualifying run, in a
    // clock time or in a year. Elsewhere the whole expression stays.
    assert_eq!(n("four oh two", "en"), "four oh two");
}

#[test]
fn clock_times_and_years_follow_the_threshold() {
    // Clock times are below 100, years are not.
    for (text, language, from_ten, from_hundred) in [
        (
            "at one thirty in nineteen eighty four",
            "en",
            "at 1:30 in 1984",
            "at one thirty in 1984",
        ),
        ("at eleven oh five", "en", "at 11:05", "at eleven oh five"),
        (
            "um acht Uhr dreißig",
            "de",
            "um 8:30 Uhr",
            "um acht Uhr dreißig",
        ),
    ] {
        assert_eq!(at(text, language, 10), from_ten);
        assert_eq!(at(text, language, 100), from_hundred);
    }
}

#[test]
fn clock_times_and_years_end_at_a_line_break() {
    assert_eq!(n("at one\nthirty", "en"), "at one\n30");
    assert_eq!(n("um acht Uhr\ndreißig", "de"), "um 8 Uhr\n30");
    assert_eq!(n("in twenty\ntwenty six", "en"), "in 20\n26");
}

#[test]
fn english_digit_sequence_does_not_disturb_cardinals_or_ordinals() {
    assert_eq!(n("one hundred", "en"), "100");
    assert_eq!(n("two thousand", "en"), "2000");
    assert_eq!(n("twenty third", "en"), "23rd");
    assert_eq!(n("two point five", "en"), "2.5");
}

#[test]
fn english_digit_sequence_output_is_idempotent() {
    assert_eq!(n("1984", "en"), "1984");
    assert_eq!(n("5550123", "en"), "5550123");
}

#[test]
fn german_negative_decimal_normalizes_to_digits() {
    assert_eq!(n("minus zwei komma fünf", "de"), "-2,5");
}

#[test]
fn french_numbers_normalize_to_digits() {
    assert_eq!(n("J'ai deux questions", "fr"), "J'ai 2 questions");
    assert_eq!(n("vingt trois fichiers", "fr"), "23 fichiers");
    assert_eq!(n("mille deux cent trente quatre", "fr"), "1234");
    assert_eq!(n("moins deux virgule cinq", "fr"), "-2,5");
    assert_eq!(n("trois point six", "fr"), "3.6");
    assert_eq!(n("moins trois point six", "fr"), "-3.6");
}

#[test]
fn french_digit_point_decimals_normalize_to_digits() {
    assert_eq!(n("3 point 6", "fr"), "3.6");
    assert_eq!(n("2 point 75", "fr"), "2.75");
    assert_eq!(
        n("la valeur est 3 point 6 aujourd'hui", "fr"),
        "la valeur est 3.6 aujourd'hui"
    );
    assert_eq!(n("3 Point 6", "fr"), "3.6");
}

#[test]
fn french_point_is_preserved_outside_digit_decimals() {
    assert_eq!(n("point final", "fr"), "point final");
    assert_eq!(n("au point du jour", "fr"), "au point du jour");
    assert_eq!(n("3 point final", "fr"), "3 point final");
    assert_eq!(n("3 point 6", "en"), "3 point 6");
}

// Linux addition: plural scales need a number word before them.
#[test]
fn plural_scales_without_a_number_word_stay_words() {
    for (spoken, language, expected) in [
        (
            "des millions de personnes",
            "fr",
            "des millions de personnes",
        ),
        ("200 millions d'euros", "fr", "200 millions d'euros"),
        ("50 cents", "fr", "50 cents"),
        ("deux millions d'euros", "fr", "2000000 d'euros"),
        ("trois cents euros", "fr", "300 euros"),
        ("millones de personas", "es", "millones de personas"),
        ("200 millones de euros", "es", "200 millones de euros"),
        ("dos millones de euros", "es", "2000000 de euros"),
        ("miljoenen mensen", "nl", "miljoenen mensen"),
        ("200 miljoenen euro", "nl", "200 miljoenen euro"),
        ("drie miljoen mensen", "nl", "3000000 mensen"),
    ] {
        assert_eq!(n(spoken, language), expected, "{language}: {spoken}");
    }
}

#[test]
fn french_article_one_is_preserved_outside_clear_number_constructs() {
    assert_eq!(n("j'ai un problème", "fr"), "j'ai un problème");
    assert_eq!(n("un million de lignes", "fr"), "1000000 de lignes");
}

#[test]
fn spanish_numbers_normalize_to_digits() {
    assert_eq!(n("tengo dos preguntas", "es"), "tengo 2 preguntas");
    assert_eq!(n("veintitrés archivos", "es"), "23 archivos");
    assert_eq!(n("veinte y tres archivos", "es"), "23 archivos");
    assert_eq!(n("mil doscientos treinta y cuatro", "es"), "1234");
    assert_eq!(n("menos dos coma cinco", "es"), "-2,5");
}

#[test]
fn spanish_article_one_is_preserved_outside_clear_number_constructs() {
    assert_eq!(n("tengo un problema", "es"), "tengo un problema");
    assert_eq!(n("un millón de filas", "es"), "1000000 de filas");
}

#[test]
fn dutch_numbers_normalize_to_digits() {
    assert_eq!(n("ik heb twee vragen", "nl"), "ik heb 2 vragen");
    assert_eq!(n("drieëntwintig bestanden", "nl"), "23 bestanden");
    assert_eq!(n("twee en twintig bestanden", "nl"), "22 bestanden");
    assert_eq!(n("duizend tweehonderd vierendertig", "nl"), "1234");
    assert_eq!(n("driehonderdvijfendertig", "nl"), "335");
    assert_eq!(n("min twee komma vijf", "nl"), "-2,5");
    assert_eq!(n("minus een komma vijf", "nl"), "-1,5");
}

#[test]
fn dutch_article_one_is_preserved_outside_clear_number_constructs() {
    assert_eq!(n("ik heb een probleem", "nl"), "ik heb een probleem");
    assert_eq!(n("een miljoen regels", "nl"), "1000000 regels");
    assert_eq!(n("een komma vijf seconden", "nl"), "1,5 seconden");
}

// Linux addition: "en" joins a number only after "honderd" or a scale, and
// in a unit before the tens. The macOS app reads "tien en elf" as 21.
#[test]
fn dutch_en_joins_only_hundreds_scales_and_tens() {
    for (spoken, expected) in [
        ("tien en elf", "10 en 11"),
        ("tien en een hond", "10 en een hond"),
        ("twintig en twaalf", "20 en 12"),
        ("duizend tien en een", "1010 en een"),
        ("honderd en een", "101"),
        ("tweehonderd en twaalf", "212"),
        ("duizend en een nacht", "1001 nacht"),
        ("een en twintig", "21"),
        ("drie en twintig", "23"),
    ] {
        assert_eq!(n(spoken, "nl"), expected, "{spoken}");
    }
    assert_eq!(at("tien en elf", "nl", 10), "10 en 11");
}

#[test]
fn polish_numbers_normalize_to_digits() {
    for (spoken, expected) in [
        ("mam dziesięć plików", "mam 10 plików"),
        ("dwadzieścia trzy", "23"),
        ("sto dwadzieścia", "120"),
        ("tysiąc", "1000"),
        ("dwa tysiące pięćset", "2500"),
        ("Dziewiętnaście, dwieście, milion", "19, 200, 1000000"),
        ("dwa przecinek pięć", "2,5"),
        ("dwa przecinek dwadzieścia pięć", "2,25"),
        ("trzy przecinek czternaście", "3,14"),
        ("zero przecinek zero pięć", "0,05"),
        ("zero przecinek zero dwadzieścia pięć", "0,025"),
        ("minus jeden przecinek pięć", "-1,5"),
    ] {
        assert_eq!(n(spoken, "pl"), expected, "{}", spoken);
    }
}

#[test]
fn polish_keeps_declined_forms_lone_one_or_zero_and_plural_scales() {
    for text in [
        "dla dziesięciu osób",
        "jeden z nich",
        "tysiące ludzi",
        "piec jest gorący",
        "zero błędów",
    ] {
        assert_eq!(n(text, "pl"), text);
    }
}

#[test]
fn chinese_han_numbers_normalize_to_digits() {
    assert_eq!(n("我有二十三个文件", "zh"), "我有23个文件");
    assert_eq!(n("一千二百三十四", "zh"), "1234");
    assert_eq!(n("负二点五", "zh"), "-2.5");
}

#[test]
fn chinese_mixed_ascii_digits_and_large_units_normalize() {
    assert_eq!(n("10万", "zh"), "100000");
    assert_eq!(n("100万", "zh"), "1000000");
    assert_eq!(n("1億", "zh"), "100000000");
    assert_eq!(n("1万2千", "zh"), "12000");
    assert_eq!(n("十萬", "zh"), "100000");
    assert_eq!(n("負二點五", "zh"), "-2.5");
}

#[test]
fn chinese_spoken_tail_numbers_normalize() {
    assert_eq!(n("一萬五", "zh"), "15000");
    assert_eq!(n("兩萬三", "zh"), "23000");
    assert_eq!(n("千二", "zh"), "1200");
    assert_eq!(n("一百二", "zh"), "120");
    assert_eq!(n("一百零二", "zh"), "102");
    assert_eq!(n("一千零二", "zh"), "1002");
    assert_eq!(n("一千二百三十四", "zh"), "1234");
    assert_eq!(n("一萬五千", "zh"), "15000");
    assert_eq!(n("一萬零五", "zh"), "10005");
    assert_eq!(n("一萬零二", "zh"), "10002");
    assert_eq!(n("1万5", "zh"), "15000");
}

#[test]
fn chinese_spoken_tail_does_not_scale_multi_digit_tails() {
    assert_eq!(n("1万05", "zh"), "10005");
    assert_eq!(n("1万005", "zh"), "10005");
    assert_eq!(n("1万2345", "zh"), "12345");
    assert_eq!(n("1万23", "zh"), "10023");
    assert_eq!(n("2千345", "zh"), "2345");
    assert_eq!(n("10万5", "zh"), "105000");
}

// Linux addition: Han digits in a row are places of one number, while
// neighbouring digits next to a unit give a range and stay as said.
#[test]
fn han_digits_in_a_row_are_places_of_one_number() {
    assert_eq!(n("二〇二六点五", "zh"), "2026.5");
    assert_eq!(n("二零二六点五", "ja"), "2026.5");
    assert_eq!(n("两千零二十六", "zh"), "2026");
    assert_eq!(n("一千零五十", "zh"), "1050");
}

#[test]
fn han_digit_ranges_next_to_units_stay_unchanged() {
    for spoken in ["一二三万", "五六万人", "三四十个", "七八百", "一百二三"] {
        assert_eq!(n(spoken, "zh"), spoken);
        assert_eq!(n(spoken, "ja"), spoken);
    }
}

#[test]
fn chinese_han_number_overflow_is_preserved() {
    let oversized = "万9223372036854775807";
    assert_eq!(n(oversized, "zh"), oversized);
    let overflowing_unit = "9223372036854775807万";
    assert_eq!(n(overflowing_unit, "zh"), overflowing_unit);
    let overflowing_large_unit = "922337203685477580億";
    assert_eq!(n(overflowing_large_unit, "zh"), overflowing_large_unit);
    assert_eq!(n("10万", "zh"), "100000");
}

#[test]
fn chinese_ascending_large_units_compose_multiplicatively() {
    assert_eq!(n("1万亿", "zh"), "1000000000000");
    assert_eq!(n("一万亿", "zh"), "1000000000000");
    assert_eq!(n("万亿", "zh"), "1000000000000");
    assert_eq!(n("一万二千亿", "zh"), "1200000000000");
    assert_eq!(n("一千二百万亿", "zh"), "1200000000000000");
    // Descending large units stay additive.
    assert_eq!(n("1亿2万", "zh"), "100020000");
}

#[test]
fn chinese_lexical_words_stay_intact_before_ascii_digits() {
    assert_eq!(n("万一5个人都来了", "zh"), "万一5个人都来了");
    assert_eq!(n("萬一5個人都來了", "zh"), "萬一5個人都來了");
    assert_eq!(n("萬能5", "zh"), "萬能5");
    // Mixed numerals that do not form lexical words keep merging.
    assert_eq!(n("1万5", "zh"), "15000");
    // Numerals after a protected lexical word still merge and normalize.
    assert_eq!(n("万一5个人，10万", "zh"), "万一5个人，100000");
    assert_eq!(n("萬一5個人，10萬", "zh"), "萬一5個人，100000");
}

#[test]
fn chinese_count_label_suffixes_still_normalize() {
    assert_eq!(n("总数一百", "zh"), "总数100");
    assert_eq!(n("總數一百", "zh"), "總數100");
    assert_eq!(n("人数三千", "zh"), "人数3000");
    assert_eq!(n("訂單數兩千", "zh"), "訂單數2000");
    // Genuine approximations of bare units stay unchanged.
    assert_eq!(n("數百", "zh"), "數百");
    assert_eq!(n("數千", "zh"), "數千");
    assert_eq!(n("幾千", "zh"), "幾千");
    assert_eq!(n("上百", "zh"), "上百");
    assert_eq!(n("成千上萬", "zh"), "成千上萬");
    // 上 and 成 only approximate with 百, 千 and 万; before 十 they end
    // ordinary words and the number still normalizes.
    assert_eq!(n("完成十项任务", "zh"), "完成10项任务");
    assert_eq!(n("分成十组", "zh"), "分成10组");
    assert_eq!(n("楼上十个人", "zh"), "楼上10个人");
    assert_eq!(n("加上十块", "zh"), "加上10块");
}

#[test]
fn chinese_decimals_before_large_units_stay_unchanged() {
    // The Han parser cannot represent fractional unit scaling, so leave
    // the decimal text unchanged instead of producing a wrong value.
    assert_eq!(n("1.5万元", "zh"), "1.5万元");
    assert_eq!(n("1.五万元", "zh"), "1.五万元");
    assert_eq!(n("1.五万", "zh"), "1.五万");
    assert_eq!(n("1.二五萬億", "zh"), "1.二五萬億");
    assert_eq!(n("1.2千円", "ja"), "1.2千円");
    assert_eq!(n("2.3亿", "zh"), "2.3亿");
    assert_eq!(n("2.三亿", "zh"), "2.三亿");
}

#[test]
fn han_numbered_list_prefix_does_not_block_unit_first_numerals() {
    assert_eq!(n("1.十个人", "zh"), "1.10个人");
    assert_eq!(n("1.十個人", "zh"), "1.10個人");
    assert_eq!(n("2.百名參與者", "zh"), "2.100名參與者");
    assert_eq!(n("1.十人", "ja"), "1.10人");
}

#[test]
fn han_numbered_list_prefix_does_not_block_digit_first_numerals() {
    assert_eq!(n("1.二十個人", "zh"), "1.20個人");
    assert_eq!(n("2.兩百名參與者", "zh"), "2.200名參與者");
    assert_eq!(n("3.一萬二千人", "zh"), "3.12000人");
    assert_eq!(n("1.二十人", "ja"), "1.20人");
}

#[test]
fn han_decimal_after_period_does_not_create_an_extra_decimal_point() {
    assert_eq!(n("1.二點五公尺", "zh"), "1.二點五公尺");
    assert_eq!(n("1.十点五公尺", "zh"), "1.十点五公尺");
    assert_eq!(n("1. 二點五公尺", "zh"), "1. 2.5公尺");
}

#[test]
fn chinese_unit_characters_inside_words_are_preserved() {
    assert_eq!(n("萬能", "zh"), "萬能");
    assert_eq!(n("万能", "zh"), "万能");
    assert_eq!(n("幾千", "zh"), "幾千");
    assert_eq!(n("几千", "zh"), "几千");
    assert_eq!(n("數千", "zh"), "數千");
    assert_eq!(n("幾千萬", "zh"), "幾千萬");
    assert_eq!(n("數百", "zh"), "數百");
    assert_eq!(n("成千上萬", "zh"), "成千上萬");
    assert_eq!(n("百姓", "zh"), "百姓");
}

#[test]
fn chinese_number_normalization_output_is_idempotent() {
    for text in [
        "10万",
        "100万",
        "1億",
        "1万2千",
        "一萬五",
        "兩萬三",
        "千二",
        "一萬零五",
        "萬能",
        "幾千",
        "幾千萬",
        "成千上萬",
    ] {
        let once = n(text, "zh");
        assert_eq!(n(&once, "zh"), once, "{text}");
    }
}

#[test]
fn japanese_han_numbers_normalize_to_digits() {
    assert_eq!(n("二十三個のファイル", "ja"), "23個のファイル");
    assert_eq!(n("千二百三十四", "ja"), "1234");
    assert_eq!(n("千二", "ja"), "1002");
    assert_eq!(n("負二点五", "ja"), "-2.5");
}

#[test]
fn japanese_single_kanji_in_words_is_preserved() {
    assert_eq!(n("一緒に行く", "ja"), "一緒に行く");
}

#[test]
fn unsupported_language_is_no_op() {
    assert_eq!(n("twenty three", "it"), "twenty three");
}

#[test]
fn already_digit_text_is_no_op() {
    assert_eq!(n("I have 23 files", "en"), "I have 23 files");
}

#[test]
fn german_article_one_is_preserved_outside_clear_number_constructs() {
    assert_eq!(n("ich habe ein Problem", "de"), "ich habe ein Problem");
    assert_eq!(n("ein hundert Euro", "de"), "100 Euro");
}

// Linux addition: a word with a thousand in it counts that scale, so a
// thousand after it starts a new number, as after "zwei tausend". The macOS
// app adds the words and writes 2003000 and 2000000.
#[test]
fn a_word_with_a_thousand_counts_that_scale() {
    for (spoken, language, expected) in [
        ("zweitausend drei tausend", "de", "2000 3000"),
        ("zweitausend tausend", "de", "2000 1000"),
        ("zweitausend dreitausend", "de", "2000 3000"),
        ("drei zweitausend", "de", "3 2000"),
        ("zweitausend drei hundert", "de", "2300"),
        ("zweitausend dreihundert vier", "de", "2304"),
        ("zweitausend Millionen", "de", "2000000000"),
        ("drei Millionen zweitausend", "de", "3002000"),
        ("tausendneunzehnhundert", "de", "tausendneunzehnhundert"),
        ("tweeduizend drie duizend", "nl", "2000 3000"),
        ("tweeduizend duizend", "nl", "2000 1000"),
        ("tweeduizend en een", "nl", "2001"),
        ("tweeduizend drie honderd", "nl", "2300"),
        ("drie miljoen tweeduizend", "nl", "3002000"),
        // A thousand after such a word ends the number after the word,
        // which keeps what it holds after its thousand.
        ("zweitausenddreihundert tausend", "de", "2300 1000"),
        ("zweitausenddrei tausend", "de", "2003 1000"),
        ("tweeduizenddriehonderd duizend", "nl", "2300 1000"),
    ] {
        assert_eq!(split(spoken, language), expected, "{language}: {spoken}");
    }
}

// Linux addition: a run of words without punctuation is read once, not once
// per word. Building each candidate from the whole rest of the run took
// minutes for this text. The parsers now see a bounded number of words for
// each word of it, twice for the word after a number, which the test counts
// instead of timing it.
#[test]
fn a_long_transcript_without_punctuation_takes_bounded_work() {
    let words = [
        "we", "talked", "about", "the", "plan", "for", "twenty", "minutes",
    ];
    let spoken = words
        .iter()
        .cycle()
        .take(40_000)
        .copied()
        .collect::<Vec<_>>()
        .join(" ");
    super::CANDIDATE_WORDS.with(|count| count.set(0));
    let normalized = n(&spoken, "en");
    let candidate_words = super::CANDIDATE_WORDS.with(std::cell::Cell::get);
    assert_eq!(normalized.matches("for 20 minutes").count(), 5_000);
    assert!(
        candidate_words <= 2 * 40_000 * super::MAX_NUMBER_WORDS,
        "{candidate_words}"
    );
}

// Linux addition: a number ends after `MAX_NUMBER_WORDS` words, so a longer
// run of spoken digits becomes two numbers.
#[test]
fn a_number_takes_a_bounded_number_of_words() {
    let digits = ["one", "two", "three", "four"].repeat(20).join(" ");
    let first = "1234".repeat(16);
    let second = "1234".repeat(4);
    assert_eq!(n(&digits, "en"), format!("{first} {second}"));
}

// Linux addition: a word that repeats a scale is no number, however long it
// is. The macOS app reads the part after each "tausend" as a number of its
// own, one call deeper each time, so a long enough word overflows the stack.
#[test]
fn words_that_repeat_a_scale_stay_words_at_any_length() {
    for (scale, language) in [
        ("tausend", "de"),
        ("zweitausenddrei", "de"),
        ("hundert", "de"),
        ("duizend", "nl"),
        ("tweeduizenddrie", "nl"),
        ("honderd", "nl"),
    ] {
        let word = scale.repeat(20_000);
        assert_eq!(n(&word, language), word, "{language}: {scale}");
        let words = [scale; 5_000].join(" ");
        assert!(!n(&words, language).is_empty(), "{language}: {scale}");
    }
    assert_eq!(n("tausendtausend", "de"), "tausendtausend");
    assert_eq!(n("zweitausenddreitausend", "de"), "zweitausenddreitausend");
    assert_eq!(n("honderdtweehonderd", "nl"), "honderdtweehonderd");
    assert_eq!(n("duizendtweeduizend", "nl"), "duizendtweeduizend");
    // Words with one scale of each kind stay numbers.
    for (spoken, language, expected) in [
        ("zweitausenddreihundertvierundzwanzig", "de", "2324"),
        ("dreihunderttausend", "de", "300000"),
        ("tausendeins", "de", "1001"),
        ("tweeduizenddriehonderdvierentwintig", "nl", "2324"),
        ("driehonderdduizend", "nl", "300000"),
        ("duizendeneen", "nl", "1001"),
        ("honderdeneen", "nl", "101"),
    ] {
        assert_eq!(n(spoken, language), expected, "{language}: {spoken}");
    }
}

// Linux addition: the macOS app adds an ascending scale, so "mil millones"
// becomes 1001000 there.
#[test]
fn ascending_scales_multiply_what_was_said_before() {
    for (spoken, language, expected) in [
        ("mil millones de euros", "es", "1000000000 de euros"),
        ("dos mil millones", "es", "2000000000"),
        ("dos mil trescientos millones", "es", "2300000000"),
        ("doscientos mil millones", "es", "200000000000"),
        ("mil millones doscientos mil", "es", "1000200000"),
        ("un millón doscientos mil", "es", "1200000"),
        ("mille millions", "fr", "1000000000"),
        ("deux mille millions d'euros", "fr", "2000000000 d'euros"),
        ("duizend miljoen", "nl", "1000000000"),
        ("twee duizend miljoen", "nl", "2000000000"),
        ("tausend Millionen", "de", "1000000000"),
        ("zwei tausend Millionen", "de", "2000000000"),
        ("one thousand million", "en", "1000000000"),
        ("two thousand three hundred million", "en", "2300000000"),
        // Scales without a parser keep their words and the count its value.
        ("mille milliards", "fr", "1000 milliards"),
        ("tausend Milliarden", "de", "1000 Milliarden"),
        ("tysiąc milionów", "pl", "1000 milionów"),
        ("dwa tysiące miliardów", "pl", "2000 miliardów"),
    ] {
        assert_eq!(n(spoken, language), expected, "{language}: {spoken}");
    }
}

// Linux addition: a scale that cannot follow the ones before ends the
// number before the group that counts it, and the separator between the
// two numbers stays. The macOS app adds the scales and writes 3000 for "one
// thousand two thousand"; its Polish parser writes "1002 tysiące".
#[test]
fn repeated_scales_end_the_number() {
    for (spoken, language, expected) in [
        ("one thousand-two thousand euros", "en", "1000-2000 euros"),
        ("one thousand two thousand", "en", "1000 2000"),
        ("one thousand and two thousand", "en", "1000 and 2000"),
        (
            "two million three hundred thousand four thousand",
            "en",
            "2300000 4000",
        ),
        ("mil-dos mil euros", "es", "1000-2000 euros"),
        ("mil doscientos mil", "es", "1000 200000"),
        ("mille-deux mille euros", "fr", "1000-2000 euros"),
        ("mille deux cents mille", "fr", "1000 200000"),
        ("tausend-zwei tausend Euro", "de", "1000-2000 Euro"),
        ("tausend zwei tausend", "de", "1000 2000"),
        ("tausend zweihundert tausend", "de", "1000 200000"),
        ("duizend-twee duizend euro", "nl", "1000-2000 euro"),
        ("duizend en twee duizend", "nl", "1000 en 2000"),
        ("tysiąc-dwa tysiące złotych", "pl", "1000-2000 złotych"),
        ("tysiąc dwa tysiące", "pl", "1000 2000"),
        ("milion dwa tysiące trzy tysiące", "pl", "1002000 3000"),
        ("one million thousand", "en", "1000000 thousand"),
        ("zero thousand", "en", "0 thousand"),
        // Numbers that are one still are.
        ("one thousand two hundred", "en", "1200"),
        ("two million three thousand", "en", "2003000"),
        ("mil doscientos", "es", "1200"),
        ("dos millones tres mil", "es", "2003000"),
        ("mille deux cents", "fr", "1200"),
        ("deux millions trois mille", "fr", "2003000"),
        ("tausend zwei", "de", "1002"),
        ("zwei Millionen drei tausend", "de", "2003000"),
        ("duizend twee", "nl", "1002"),
        ("twee miljoen drie duizend", "nl", "2003000"),
        ("tysiąc dwieście", "pl", "1200"),
        ("dwa miliony trzy tysiące", "pl", "2003000"),
        // Polish reads no ascending scale, so the count before it keeps
        // its value.
        ("dwa tysiące trzysta milionów", "pl", "2300 milionów"),
    ] {
        assert_eq!(split(spoken, language), expected, "{language}: {spoken}");
    }
    // At the default threshold, too.
    assert_eq!(
        at("one thousand-two thousand euros", "en", 10),
        "1000-2000 euros"
    );
}

#[test]
fn leading_one_with_a_decimal_part_is_a_number() {
    for (spoken, language, expected) in [
        ("un virgule cinq", "fr", "1,5"),
        (
            "il reste un virgule cinq litres",
            "fr",
            "il reste 1,5 litres",
        ),
        ("uno coma cinco", "es", "1,5"),
        ("quedan uno coma cinco litros", "es", "quedan 1,5 litros"),
        ("een komma vijf", "nl", "1,5"),
        // Without a digit after the separator, or where it is an article
        // and a noun, the one stays a word.
        ("un virgule", "fr", "un virgule"),
        ("mets une virgule ici", "fr", "mets une virgule ici"),
        (
            "on a marqué un point deux fois",
            "fr",
            "on a marqué un point 2 fois",
        ),
        ("uno coma", "es", "uno coma"),
        ("pon una coma aquí", "es", "pon una coma aquí"),
        (
            "estuvo en un coma cinco semanas",
            "es",
            "estuvo en un coma 5 semanas",
        ),
        ("zet hier een komma", "nl", "zet hier een komma"),
    ] {
        assert_eq!(n(spoken, language), expected, "{language}: {spoken}");
    }
}

// Linux addition: a scale word after digits keeps the expression it starts,
// as the speech model wrote its count already. The macOS app writes "20
// 1000 euros".
#[test]
fn scale_words_after_digits_stay_words() {
    for (spoken, language, expected) in [
        ("20 mil euros", "es", "20 mil euros"),
        ("20 mil quinientos euros", "es", "20 mil quinientos euros"),
        ("20 mille euros", "fr", "20 mille euros"),
        ("20 tausend Euro", "de", "20 tausend Euro"),
        ("1,5 Million Menschen", "de", "1,5 Million Menschen"),
        ("20 duizend euro", "nl", "20 duizend euro"),
        ("20-tausend", "de", "20-tausend"),
        // After other words, or as the count's own words, they still convert.
        ("20 y mil euros", "es", "20 y 1000 euros"),
        ("veinte mil euros", "es", "20000 euros"),
        ("mil euros", "es", "1000 euros"),
        ("20 zwanzig", "de", "20 20"),
    ] {
        assert_eq!(n(spoken, language), expected, "{language}: {spoken}");
    }
    assert_eq!(at("20 mil euros", "es", 10), "20 mil euros");
}

// Linux addition: a compound ordinal is read as a whole. The macOS app joins
// only the unit ordinals and writes "100 20th" and "two 100th".
#[test]
fn english_compound_ordinals_are_read_as_a_whole() {
    for (spoken, expected) in [
        ("one hundred twentieth anniversary", "120th anniversary"),
        ("two hundredth anniversary", "200th anniversary"),
        ("one hundred tenth", "110th"),
        ("one hundred and twentieth", "120th"),
        ("two hundred and first", "201st"),
        ("nineteen hundredth", "1900th"),
        ("two thousandth visitor", "2000th visitor"),
        ("one hundred thousandth", "100000th"),
        ("three millionth", "3000000th"),
        ("minus two hundredth", "-200th"),
        // No ordinal this parser reads: the words stay.
        ("twenty two hundredth", "twenty two hundredth"),
        // "One hundredth" may be a fraction.
        ("one hundredth of a second", "one hundredth of a second"),
        // The ordinal does not continue the number before it.
        (
            "the top ten first-round picks",
            "the top 10 first-round picks",
        ),
        ("two hundredths", "two hundredths"),
    ] {
        assert_eq!(n(spoken, "en"), expected, "{spoken}");
    }
    assert_eq!(split("five twentieth", "en"), "5 20th");
    assert_eq!(
        at("two hundredth anniversary", "en", 10),
        "200th anniversary"
    );
}

// Linux addition: a Han numeral inside a word or name stays. The macOS app
// writes 1000葉県 and 10分に.
#[test]
fn han_numerals_inside_words_stay() {
    for (spoken, language) in [
        ("千葉県に住んでいます", "ja"),
        ("十分に確認してください", "ja"),
        ("万が一のために", "ja"),
        ("万歳と叫んだ", "ja"),
        ("五十嵐さんと八百屋に行った", "ja"),
        ("千歳空港", "ja"),
        ("这个问题十分重要", "zh"),
        ("他对她十分钟情", "zh"),
        ("你千万别忘了", "zh"),
        ("我们去荡秋千", "zh"),
        ("百分之", "zh"),
        ("用百度搜索", "zh"),
    ] {
        assert_eq!(n(spoken, language), spoken, "{language}: {spoken}");
    }
}

#[test]
fn han_numbers_before_counters_kana_and_punctuation_convert() {
    for (spoken, language, expected) in [
        ("千円です", "ja", "1000円です"),
        ("三十分後に", "ja", "30分後に"),
        ("十時に会いましょう", "ja", "10時に会いましょう"),
        ("二十三の例", "ja", "23の例"),
        ("百人以上", "ja", "100人以上"),
        ("一万人", "ja", "10000人"),
        ("十。", "ja", "10。"),
        ("十分钟", "zh", "10分钟"),
        ("二十分钟", "zh", "20分钟"),
        ("一百多个人", "zh", "100多个人"),
        ("百分之五十", "zh", "百分之50"),
        ("第十名", "zh", "第10名"),
        ("三千米", "zh", "3000米"),
        ("マイナス 十", "ja", "-10"),
    ] {
        assert_eq!(n(spoken, language), expected, "{language}: {spoken}");
    }
}

// Linux addition: words that cannot continue one number start the next,
// and the separator between them stays. The macOS app adds them: 30 Euro,
// 50 minutes.
#[test]
fn words_that_cannot_continue_a_number_start_the_next() {
    for (spoken, language, expected) in [
        ("zehn-zwanzig Euro", "de", "10-20 Euro"),
        ("fünf-zehn Minuten", "de", "5-10 Minuten"),
        ("zwanzig dreißig", "de", "20 30"),
        ("drei zwanzig", "de", "3 20"),
        ("tausend zweitausend", "de", "1000 2000"),
        ("hundert hundert", "de", "100 100"),
        ("zweihundert drei hundert", "de", "200 300"),
        ("zwanzig null", "de", "20 0"),
        ("vingt-trente minutes", "fr", "20-30 minutes"),
        ("dix vingt", "fr", "10 20"),
        ("cent cent", "fr", "100 100"),
        ("deux cent trois cents", "fr", "200 300"),
        ("diez veinte", "es", "10 20"),
        ("doscientos trescientos", "es", "200 300"),
        ("tien twintig", "nl", "10 20"),
        ("honderd honderd", "nl", "100 100"),
        ("one hundred two hundred", "en", "100 200"),
        ("one hundred and two hundred", "en", "100 and 200"),
        // Numbers that are one still are.
        ("zwanzig drei", "de", "23"),
        ("neunzehn hundert neunzig", "de", "1990"),
        ("zweitausend drei hundert", "de", "2300"),
        ("tausend neun hundert", "de", "1900"),
        ("drei und zwanzig", "de", "23"),
        ("mille neuf cent quatre vingt dix", "fr", "1990"),
        ("deux cent trois", "fr", "203"),
        ("ciento veinte", "es", "120"),
        ("honderd en een", "nl", "101"),
        ("one hundred twenty three", "en", "123"),
        ("nineteen hundred", "en", "1900"),
    ] {
        assert_eq!(split(spoken, language), expected, "{language}: {spoken}");
    }
}

// Linux addition: Han numbers that only a hyphen or a space separates are
// a range or a list where the second cannot continue the first, and the
// separator stays. The macOS app adds them: 50人.
#[test]
fn han_words_that_cannot_continue_a_number_start_the_next() {
    for (spoken, language, expected) in [
        ("二十-三十人", "zh", "20-30人"),
        ("二十-三十人", "ja", "20-30人"),
        ("一百-二百个", "zh", "100-200个"),
        ("五千-一万元", "zh", "5000-10000元"),
        ("一万-两万人", "zh", "10000-20000人"),
        ("二十 三十个", "zh", "20 30个"),
        ("三点五-四点五米", "zh", "3.5-4.5米"),
        // Range words separate the numbers anyway.
        ("二十到三十人", "zh", "20到30人"),
        ("二十至三十人", "zh", "20至30人"),
        ("二十から三十人", "ja", "20から30人"),
        ("十から二十人", "ja", "10から20人"),
        ("二十～三十人", "ja", "20～30人"),
        // Words that go on with the number before them still join it.
        ("一万 二千", "zh", "12000"),
        ("一千 二百 三十 四", "zh", "1234"),
        ("一 万人", "zh", "10000人"),
        ("一万 亿", "zh", "1000000000000"),
        ("マイナス 二十", "ja", "-20"),
    ] {
        assert_eq!(n(spoken, language), expected, "{language}: {spoken}");
    }
    // One word with two numbers in it stays as said.
    for spoken in ["二十三十人", "一百二百个", "一万两万人"] {
        assert_eq!(n(spoken, "zh"), spoken);
    }
}

// Linux addition: a number ends at a line break. The macOS app joins the
// lines and writes "23 attendees".
#[test]
fn numbers_end_at_a_line_break() {
    assert_eq!(n("twenty\nthree attendees", "en"), "20\n3 attendees");
    assert_eq!(n("twenty\r\nthree", "en"), "20\r\n3");
    assert_eq!(n("twenty three", "en"), "23");
    assert_eq!(n("twenty-three", "en"), "23");
    assert_eq!(n("twenty\u{2011}three", "en"), "23");
    assert_eq!(n("twenty \t three", "en"), "23");
}

// Linux addition: German "komma" between digits is a decimal comma, which
// the spoken comma would otherwise split.
#[test]
fn german_digits_with_komma_are_a_decimal() {
    assert_eq!(
        at("Temperatur 3 komma 5 Grad", "de", 10),
        "Temperatur 3,5 Grad"
    );
    assert_eq!(at("3 Komma 25", "de", 100), "3,25");
    assert_eq!(at("hallo komma welt", "de", 10), "hallo komma welt");
    assert_eq!(at("3 komma welt", "de", 10), "3 komma welt");
}

// Linux addition: a zero is a number of its own and counts no scale. The
// macOS app writes 20 for "cero veinte" and 1000 for "null tausend".
#[test]
fn a_zero_is_a_number_of_its_own() {
    for (spoken, language, expected) in [
        ("null tausend", "de", "null tausend"),
        ("null hundert", "de", "null hundert"),
        ("cero mil", "es", "cero mil"),
        ("zéro mille", "fr", "zéro mille"),
        ("nul duizend", "nl", "nul duizend"),
        // A bare scale word still counts once.
        ("tausend", "de", "1000"),
        ("mil", "es", "1000"),
    ] {
        assert_eq!(at(spoken, language, 10), expected, "{language}: {spoken}");
    }
    for (spoken, language, expected) in [
        ("null tausend", "de", "null tausend"),
        ("cero coma cinco", "es", "0,5"),
        ("null komma fünf", "de", "0,5"),
        ("zéro virgule cinq", "fr", "0,5"),
        ("nul komma vijf", "nl", "0,5"),
        ("zero thousand", "en", "0 thousand"),
    ] {
        assert_eq!(n(spoken, language), expected, "{language}: {spoken}");
    }
    for (spoken, language, expected) in [
        ("cero veinte", "es", "0 20"),
        ("null zwanzig", "de", "0 20"),
        ("zéro vingt", "fr", "0 20"),
        ("nul twintig", "nl", "0 20"),
        ("mil cero", "es", "1000 0"),
        ("tausend null", "de", "1000 0"),
    ] {
        assert_eq!(split(spoken, language), expected, "{language}: {spoken}");
    }
}

// Linux addition: the macOS app joins "und" only to a number below ten and
// writes "103 und 20".
#[test]
fn german_und_joins_the_unit_after_hundreds() {
    for (spoken, expected) in [
        ("hundert drei und zwanzig", "123"),
        ("zweihundert drei und zwanzig", "223"),
        ("tausend drei und zwanzig", "1023"),
        ("drei und zwanzig", "23"),
        ("hundert und zwanzig", "100 und 20"),
        ("zwanzig drei und zwanzig", "23 und 20"),
    ] {
        assert_eq!(n(spoken, "de"), expected, "{spoken}");
    }
}

// Linux addition: plural "quatre-vingts" ends the number. The macOS app
// writes "81 ami".
#[test]
fn french_plural_vingts_ends_the_number() {
    assert_eq!(
        n("Il en a quatre-vingts et un ami en a dix", "fr"),
        "Il en a 80 et un ami en a 10"
    );
    assert_eq!(n("quatre-vingt-un", "fr"), "81");
    assert_eq!(n("quatre-vingts", "fr"), "80");
    assert_eq!(n("quatre-vingt-dix-sept", "fr"), "97");
}

// Linux addition: the last digit of a sequence that counts a scale after it
// starts the next number. The macOS app writes "1234 hundred".
#[test]
fn a_digit_sequence_leaves_the_count_of_a_scale() {
    assert_eq!(n("one two three four five hundred", "en"), "1234 500");
    assert_eq!(n("one two three oh four five thousand", "en"), "12304 5000");
    assert_eq!(n("one two three four hundred", "en"), "1 2 3 400");
    assert_eq!(n("one two three four", "en"), "1234");
    assert_eq!(n("one two three four apples", "en"), "1234 apples");
}

// Linux addition: "één" with its accents is the numeral, "een" also the
// article. On its own it is a pronoun as often as a number and stays.
#[test]
fn dutch_een_with_accents_is_the_numeral() {
    assert_eq!(split("Ik heb er één", "nl"), "Ik heb er 1");
    assert_eq!(split("Ik heb er e\u{301}e\u{301}n", "nl"), "Ik heb er 1");
    assert_eq!(n("Ik heb er één", "nl"), "Ik heb er één");
    assert_eq!(n("één twee drie", "nl"), "1 2 3");
    assert_eq!(n("een boek", "nl"), "een boek");
    assert_eq!(n("eenentwintig", "nl"), "21");
    assert_eq!(n("één komma vijf", "nl"), "1,5");
    assert_eq!(at("Ik heb er één", "nl", 10), "Ik heb er één");
}

// Linux addition: a counter longer than the end of a word such as 十分 makes
// the numeral a number at the default threshold.
#[test]
fn han_minutes_after_a_lexical_word_convert() {
    for (spoken, expected) in [
        ("十分钟", "10分钟"),
        ("十二分钟后", "12分钟后"),
        ("十分鐘", "10分鐘"),
        ("十个", "10个"),
        // The words themselves stay.
        ("这个问题十分重要", "这个问题十分重要"),
        ("他对她十分钟情", "他对她十分钟情"),
        ("用百度搜索", "用百度搜索"),
    ] {
        assert_eq!(at(spoken, "zh", 10), expected, "{spoken}");
    }
}

// Linux addition: a sign or a decimal marker on its own joins the words
// around it, as the macOS app joins all words of a run.
#[test]
fn han_signs_and_decimal_markers_between_spaces_join_the_number() {
    for (spoken, language, expected) in [
        ("二十 点 五", "zh", "20.5"),
        ("二十点 五", "zh", "20.5"),
        ("負 二十", "zh", "-20"),
        ("负 二十 点 五", "zh", "-20.5"),
        // A decimal marker takes only digits after it.
        ("二十 点 三十", "zh", "20 点 30"),
        ("三点", "zh", "三点"),
        ("负责", "zh", "负责"),
        ("二十 三十", "zh", "20 30"),
    ] {
        assert_eq!(n(spoken, language), expected, "{language}: {spoken}");
    }
}

// Linux addition: a large unit that does not compose with all before it
// starts a second number, so the word stays as said. The macOS app
// multiplies the total by it.
#[test]
fn han_large_units_repeat_only_inside_a_larger_one() {
    assert_eq!(n("一億二萬三億", "zh"), "一億二萬三億");
    assert_eq!(n("一万两万", "zh"), "一万两万");
    assert_eq!(n("一萬億二萬", "zh"), "1000000020000");
    assert_eq!(n("一萬億", "zh"), "1000000000000");
    assert_eq!(n("一億二萬", "zh"), "100020000");
}

// Linux addition: a zero before a unit counts no unit, so the numeral stays
// as said. The macOS app reads the unit on its own and writes 10000 and
// 1000.
#[test]
fn han_zero_counts_no_unit() {
    for (spoken, language, expected) in [
        ("0万", "zh", "0万"),
        ("0千", "zh", "0千"),
        ("零万", "zh", "零万"),
        ("0万元", "zh", "0万元"),
        ("〇千円", "ja", "〇千円"),
        // A zero that holds a place or ends a number still counts.
        ("一千零五十", "zh", "1050"),
        ("一萬零五", "zh", "10005"),
        ("10万", "zh", "100000"),
        ("零点五", "zh", "0.5"),
        ("万", "zh", "10000"),
        ("一万", "zh", "10000"),
    ] {
        assert_eq!(n(spoken, language), expected, "{language}: {spoken}");
    }
}

// Linux addition: "cien" is a hundred on its own or before a scale; only
// "ciento" takes the rest. The macOS app reads both alike and writes 101
// for "cien una".
#[test]
fn spanish_cien_takes_only_a_scale_after_it() {
    for (spoken, expected) in [
        ("cien una", "100 una"),
        ("cien dos", "100 2"),
        ("cien veinte", "100 20"),
        ("ciento una", "101"),
        ("ciento veinte", "120"),
        ("cien", "100"),
        ("cien mil", "100000"),
        ("cien mil una", "100001"),
        ("cien millones", "100000000"),
        ("mil cien", "1100"),
    ] {
        assert_eq!(split(spoken, "es"), expected, "{spoken}");
    }
}

// Linux addition: "first" that starts "first aid" is no part of the number
// before it. The macOS app writes "21st aid".
#[test]
fn english_first_aid_keeps_its_first() {
    for (spoken, expected) in [
        ("twenty first aid", "20 first aid"),
        (
            "we bought twenty first aid kits",
            "we bought 20 first aid kits",
        ),
        ("one hundred first aid stations", "100 first aid stations"),
        ("first aid", "first aid"),
        ("twenty first", "21st"),
        ("the twenty first century", "the 21st century"),
        ("the twenty first of May", "the 21st of May"),
    ] {
        assert_eq!(n(spoken, "en"), expected, "{spoken}");
    }
}

// Linux addition: a decimal part said as a number below a hundred, as is
// usual in these languages. The macOS app reads only digits said one by
// one and writes "een komma 25" and "2 komma 25".
#[test]
fn decimal_parts_said_as_a_number() {
    for (spoken, language, expected) in [
        ("een komma vijfentwintig", "nl", "1,25"),
        ("twee komma vijf en twintig", "nl", "2,25"),
        ("twee komma vijf twee", "nl", "2,52"),
        ("nul komma nul vijfentwintig", "nl", "0,025"),
        ("zwei komma fünfundzwanzig", "de", "2,25"),
        ("eins komma zwölf Meter", "de", "1,12 Meter"),
        ("drei komma eins vier", "de", "3,14"),
        ("null komma null fünf", "de", "0,05"),
        ("deux virgule vingt-cinq", "fr", "2,25"),
        ("un virgule quatre-vingt-dix", "fr", "1,90"),
        ("trois virgule quatorze", "fr", "3,14"),
        ("dos coma veinticinco", "es", "2,25"),
        ("uno coma treinta y cinco", "es", "1,35"),
        // Without a number after the separator, the one stays an article.
        ("zet hier een komma", "nl", "zet hier een komma"),
        ("pon una coma aquí", "es", "pon una coma aquí"),
    ] {
        assert_eq!(n(spoken, language), expected, "{language}: {spoken}");
    }
}

// Linux addition: English reads a decimal part said as a number below a
// hundred too, and "oh" before a digit as a zero. The macOS app reads only
// "zero" to "nine" and writes "2 point 25" and "1 point oh 5".
#[test]
fn english_decimal_parts_said_as_a_number() {
    for (spoken, expected) in [
        ("two point twenty five", "2.25"),
        ("three point fourteen", "3.14"),
        ("one point twenty one", "1.21"),
        ("nine point ninety nine percent", "9.99 percent"),
        ("minus four point seventy five", "-4.75"),
        ("one hundred point twenty five", "100.25"),
        ("one point zero five", "1.05"),
        ("zero point zero twenty five", "0.025"),
        ("one point oh five", "1.05"),
        ("one point oh oh five", "1.005"),
        ("two point oh twenty five", "2.025"),
        // Digits said one by one still read as before.
        ("two point two five", "2.25"),
        ("three point one four one five nine", "3.14159"),
        ("two point five thousand", "2.5 thousand"),
        // Without a number before it or a digit after it, "point" stays.
        ("the point is twenty five", "the point is 25"),
        ("a point twenty five times", "a point 25 times"),
        ("two points", "2 points"),
        ("version two point oh", "version 2 point oh"),
        ("two point five oh", "2.5 oh"),
    ] {
        assert_eq!(n(spoken, "en"), expected, "{spoken}");
    }
}

#[test]
fn english_ranges_find_the_and_that_separates_them() {
    for (text, expected) in [
        (
            "between one hundred and fifty dollars per person per night and two hundred dollars",
            "between 150 dollars per person per night and 200 dollars",
        ),
        (
            "between one hundred and fifty dollars per person per night and 200 dollars",
            "between 150 dollars per person per night and 200 dollars",
        ),
        (
            "between one hundred and fifty thousand dollars a year and two hundred thousand",
            "between 150000 dollars a year and 200000",
        ),
        (
            "between one hundred and one thousand people came and two left",
            "between 100 and 1000 people came and 2 left",
        ),
        (
            "between one hundred and one thousand people",
            "between 100 and 1000 people",
        ),
    ] {
        assert_eq!(n(text, "en"), expected);
    }
}
