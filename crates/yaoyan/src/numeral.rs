//! Chinese numerals: the number notation of the Yaoyan surface language.
//!
//! Yaoyan writes integers the way Chinese prose does — `四十二` rather than
//! `42` — and prints them the same way. Arabic digits are still accepted on
//! input because they are numerals, not a foreign alphabet.

use alloc::string::String;
use alloc::vec::Vec;

/// Parses `零`/`〇一…九`/`十百千万亿` or plain ASCII digits into an integer.
pub fn parse_number(text: &str) -> Option<i64> {
    if text.is_empty() {
        return None;
    }
    if let Some(rest) = text.strip_prefix('负') {
        return parse_number(rest)?.checked_neg();
    }
    if text.bytes().all(|byte| byte.is_ascii_digit()) {
        return text.parse::<i64>().ok();
    }
    let mut total: i128 = 0;
    let mut section: i128 = 0;
    let mut number: i128 = 0;
    for character in text.chars() {
        match character {
            '零' | '〇' => number = 0,
            '一' => number = 1,
            '二' | '两' => number = 2,
            '三' => number = 3,
            '四' => number = 4,
            '五' => number = 5,
            '六' => number = 6,
            '七' => number = 7,
            '八' => number = 8,
            '九' => number = 9,
            '十' | '百' | '千' => {
                let unit = match character {
                    '十' => 10,
                    '百' => 100,
                    _ => 1000,
                };
                if number == 0 {
                    number = 1;
                }
                section += number * unit;
                number = 0;
            }
            '万' => {
                section += number;
                total += section * 10_000;
                section = 0;
                number = 0;
            }
            '亿' => {
                section += number;
                total = (total + section) * 100_000_000;
                section = 0;
                number = 0;
            }
            _ => return None,
        }
    }
    let value = total + section + number;
    i64::try_from(value).ok()
}

const DIGITS: [char; 10] = ['零', '一', '二', '三', '四', '五', '六', '七', '八', '九'];
const PLACES: [&str; 4] = ["千", "百", "十", ""];
const SECTIONS: [&str; 5] = ["", "万", "亿", "万亿", "亿亿"];

/// Formats an integer the way Chinese prose writes it.
pub fn number_text(value: i64) -> String {
    if value == 0 {
        return String::from("零");
    }
    let negative = value < 0;
    let mut rest = value.unsigned_abs();
    let mut groups: Vec<u32> = Vec::new();
    while rest > 0 {
        groups.push((rest % 10_000) as u32);
        rest /= 10_000;
    }
    let highest = groups.len();
    let mut text = String::new();
    if negative {
        text.push('负');
    }
    let mut pending_zero = false;
    let mut written = false;
    for index in (0..highest).rev() {
        let group = groups[index];
        if group == 0 {
            pending_zero = written;
            continue;
        }
        if written && (pending_zero || group < 1000) {
            text.push('零');
        }
        pending_zero = false;
        push_group(&mut text, group, index + 1 == highest);
        text.push_str(SECTIONS[index]);
        written = true;
    }
    text
}

fn push_group(text: &mut String, group: u32, leading: bool) {
    if leading && (10..20).contains(&group) {
        text.push('十');
        let ones = group % 10;
        if ones != 0 {
            text.push(DIGITS[ones as usize]);
        }
        return;
    }
    let digits = [group / 1000 % 10, group / 100 % 10, group / 10 % 10, group % 10];
    let mut pending_zero = false;
    let mut started = false;
    for position in 0..4 {
        let digit = digits[position] as usize;
        if digit == 0 {
            if started {
                pending_zero = true;
            }
            continue;
        }
        if pending_zero {
            text.push('零');
            pending_zero = false;
        }
        text.push(DIGITS[digit]);
        text.push_str(PLACES[position]);
        started = true;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use alloc::string::ToString;

    #[test]
    fn numerals_round_trip() {
        for value in [
            0, 1, 2, 9, 10, 12, 20, 21, 99, 100, 101, 110, 115, 120, 1000, 1001, 1010,
            10_000, 10_001, 10_010, 12_345, 100_000, 1_000_000, 100_000_000, 1_000_000_001,
            1_000_000_000_000, -42, -1_000, 3_628_800,
        ] {
            let text = number_text(value);
            assert_eq!(parse_number(&text), Some(value), "{value} -> {text}");
        }
    }

    #[test]
    fn prose_forms_are_accepted() {
        assert_eq!(parse_number("零"), Some(0));
        assert_eq!(parse_number("十"), Some(10));
        assert_eq!(parse_number("十二"), Some(12));
        assert_eq!(parse_number("二十"), Some(20));
        assert_eq!(parse_number("一百零五"), Some(105));
        assert_eq!(parse_number("一万二千"), Some(12_000));
        assert_eq!(parse_number("42"), Some(42));
        assert_eq!(parse_number("四十二"), Some(42));
        assert_eq!(parse_number(number_text(42).as_str()), Some(42));
        assert_eq!(parse_number("你好"), None);
    }

    #[test]
    fn tiny_numbers_use_the_short_form() {
        assert_eq!(number_text(12), "十二");
        assert_eq!(number_text(120), "一百二十");
        assert_eq!(number_text(1005), "一千零五");
        assert_eq!(number_text(0).to_string(), "零");
    }
}
