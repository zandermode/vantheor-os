//! Number-to-string conversion matching the ECMAScript `ToString` thresholds.
//!
//! Rust's `{}` for `f64` already produces the shortest round-trip digits; this
//! module only rearranges those digits into the positional or exponential form
//! JavaScript picks (exponential at `>= 1e21` or `< 1e-6`).

use alloc::format;
use alloc::string::{String, ToString};

#[allow(unused_imports)]
use crate::math::F64Ext;

pub fn number_to_string(value: f64) -> String {
    if value.is_nan() {
        return "NaN".to_string();
    }
    if value == 0.0 {
        return "0".to_string();
    }
    if value.is_infinite() {
        return if value > 0.0 {
            "Infinity".to_string()
        } else {
            "-Infinity".to_string()
        };
    }
    let negative = value < 0.0;
    let magnitude = if negative { -value } else { value };
    let body = format_magnitude(magnitude);
    if negative {
        format!("-{body}")
    } else {
        body
    }
}

fn format_magnitude(value: f64) -> String {
    // `{:e}` gives shortest round-trip digits with a decimal exponent.
    let scientific = format!("{value:e}");
    let (mantissa, exponent_text) = match scientific.split_once('e') {
        Some(parts) => parts,
        None => return scientific,
    };
    let exponent: i32 = exponent_text.parse().unwrap_or(0);
    let digits: String = mantissa.chars().filter(|c| *c != '.').collect();
    let digits = digits.trim_end_matches('0');
    let digits = if digits.is_empty() { "0" } else { digits };
    let digit_count = digits.len() as i32;
    // JavaScript uses positional notation for 1e-6 <= |x| < 1e21.
    if exponent >= 21 || exponent <= -7 {
        let first = &digits[..1];
        let rest = &digits[1..];
        let sign = if exponent >= 0 { "+" } else { "-" };
        let magnitude = exponent.abs();
        if rest.is_empty() {
            format!("{first}e{sign}{magnitude}")
        } else {
            format!("{first}.{rest}e{sign}{magnitude}")
        }
    } else if exponent >= 0 {
        let integer_digits = exponent + 1;
        if integer_digits >= digit_count {
            let zeros = (integer_digits - digit_count) as usize;
            let mut out = String::from(digits);
            for _ in 0..zeros {
                out.push('0');
            }
            out
        } else {
            let split = integer_digits as usize;
            format!("{}.{}", &digits[..split], &digits[split..])
        }
    } else {
        let zeros = (-exponent - 1) as usize;
        let mut out = String::from("0.");
        for _ in 0..zeros {
            out.push('0');
        }
        out.push_str(digits);
        out
    }
}

/// Parses a string the way `Number(string)` does, returning `None` for NaN.
pub fn parse_number(text: &str) -> Option<f64> {
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return Some(0.0);
    }
    if trimmed == "Infinity" || trimmed == "+Infinity" {
        return Some(f64::INFINITY);
    }
    if trimmed == "-Infinity" {
        return Some(f64::NEG_INFINITY);
    }
    let lower = trimmed.to_ascii_lowercase();
    if let Some(hex) = lower.strip_prefix("0x") {
        return parse_radix(hex, 16);
    }
    if let Some(bin) = lower.strip_prefix("0b") {
        return parse_radix(bin, 2);
    }
    if let Some(oct) = lower.strip_prefix("0o") {
        return parse_radix(oct, 8);
    }
    if trimmed.ends_with('n') && trimmed.len() > 1 {
        return parse_number(&trimmed[..trimmed.len() - 1]);
    }
    trimmed.parse::<f64>().ok()
}

fn parse_radix(digits: &str, radix: u32) -> Option<f64> {
    if digits.is_empty() {
        return None;
    }
    let mut value = 0.0f64;
    for c in digits.chars() {
        let digit = c.to_digit(radix)?;
        value = value * radix as f64 + digit as f64;
    }
    Some(value)
}

/// Formats a number in an arbitrary radix (2..=36) for `Number#toString`.
pub fn number_to_radix_string(value: f64, radix: u32) -> Option<String> {
    if !(2..=36).contains(&radix) {
        return None;
    }
    if value.is_nan() || value.is_infinite() {
        return Some(number_to_string(value));
    }
    if radix == 10 {
        return Some(number_to_string(value));
    }
    if value == 0.0 {
        return Some("0".to_string());
    }
    let negative = value < 0.0;
    let magnitude = if negative { -value } else { value };
    let integer = magnitude.trunc();
    let fraction = magnitude - integer;
    let mut integer_text = String::new();
    if integer < 9.0e15 {
        let mut n = integer as u64;
        if n == 0 {
            integer_text.push('0');
        }
        while n > 0 {
            let digit = (n % radix as u64) as u32;
            integer_text.insert(0, digit_char(digit));
            n /= radix as u64;
        }
    } else {
        // Large values fall back to decimal, the way a double loses exact
        // integer precision well before this point anyway.
        integer_text = format!("{integer}");
    }
    if fraction > 0.0 {
        integer_text.push('.');
        let mut remaining = fraction;
        for _ in 0..16 {
            if remaining <= 0.0 {
                break;
            }
            remaining *= radix as f64;
            let digit = remaining.trunc() as u32;
            integer_text.push(digit_char(digit.min(radix - 1)));
            remaining -= digit as f64;
        }
    }
    if negative {
        Some(format!("-{integer_text}"))
    } else {
        Some(integer_text)
    }
}

fn digit_char(digit: u32) -> char {
    if digit < 10 {
        char::from_u32('0' as u32 + digit).unwrap_or('0')
    } else {
        char::from_u32('a' as u32 + digit - 10).unwrap_or('a')
    }
}
