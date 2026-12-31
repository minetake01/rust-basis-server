//! Text the way .NET writes and reads it, for messages that must read the same from both servers.

/// `{scientific}` is Rust's `{:e}` form, which has the same shortest digits .NET uses.
fn number(plain: String, scientific: String, largest_exponent: i32) -> String {
    let Some((digits, exponent)) = scientific.split_once('e') else {
        return match plain.as_str() {
            "inf" => "\u{221E}".into(),
            "-inf" => "-\u{221E}".into(),
            _ => "NaN".into(),
        };
    };
    let exponent: i32 = exponent.parse().unwrap_or(0);
    if (-4..=largest_exponent).contains(&exponent) {
        return plain;
    }
    let sign = if exponent < 0 { '-' } else { '+' };
    format!("{digits}E{sign}{:02}", exponent.abs())
}

pub fn float(value: f32) -> String {
    let (mut plain, mut scientific) = (value.to_string(), format!("{value:e}"));
    // Of two shortest forms equally far from the value, .NET takes the one that ends in an even
    // digit and Rust the greater one.
    let digits = scientific.split('e').next().unwrap_or_default();
    let places = digits.split_once('.').map_or(0, |(_, places)| places.len());
    let even = format!("{:.places$e}", f64::from(value));
    if value.is_finite() && even != scientific && even.parse() == Ok(value) {
        plain = even.parse::<f64>().map_or(plain, |value| value.to_string());
        scientific = even;
    }
    number(plain, scientific, 8)
}

pub fn boolean(value: bool) -> &'static str {
    if value {
        "True"
    } else {
        "False"
    }
}

/// `Substring(0, max)` in UTF-16 units, without cutting a character in half.
pub fn truncate(text: &str, max: usize) -> String {
    let mut units = 0;
    let fits = |c: &char| {
        units += c.len_utf16();
        units <= max
    };
    text.chars().take_while(fits).collect()
}

/// Standard Base64 with its padding, as `Convert.FromBase64String` takes it.
pub fn from_base64(input: &str) -> Option<Vec<u8>> {
    let padding = input.bytes().rev().take_while(|b| *b == b'=').count();
    if !input.len().is_multiple_of(4) || padding > 2 {
        return None;
    }
    let digits = &input.as_bytes()[..input.len() - padding];
    let mut out = Vec::with_capacity(input.len() / 4 * 3);
    let (mut buffer, mut bits) = (0u32, 0);
    for digit in digits {
        let value = match digit {
            b'A'..=b'Z' => digit - b'A',
            b'a'..=b'z' => digit - b'a' + 26,
            b'0'..=b'9' => digit - b'0' + 52,
            b'+' => 62,
            b'/' => 63,
            _ => return None,
        };
        buffer = buffer << 6 | u32::from(value);
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            out.push((buffer >> bits) as u8);
        }
    }
    Some(out)
}

/// Unicode category Format: characters that only affect how others look.
pub fn is_format(c: char) -> bool {
    matches!(c,
        '\u{AD}' | '\u{600}'..='\u{605}' | '\u{61C}' | '\u{6DD}' | '\u{70F}' | '\u{890}'
        | '\u{891}' | '\u{8E2}' | '\u{180E}' | '\u{200B}'..='\u{200F}'
        | '\u{202A}'..='\u{202E}' | '\u{2060}'..='\u{2064}' | '\u{2066}'..='\u{206F}'
        | '\u{FEFF}' | '\u{FFF9}'..='\u{FFFB}' | '\u{110BD}' | '\u{110CD}'
        | '\u{13430}'..='\u{1343F}' | '\u{1BCA0}'..='\u{1BCA3}'
        | '\u{1D173}'..='\u{1D17A}' | '\u{E0001}' | '\u{E0020}'..='\u{E007F}')
}

/// C# `BasisDisplayNameSanitizer`: empty if nothing visible is left.
pub fn sanitize_display_name(name: &str) -> String {
    // C# looks at UTF-16 units one by one, so it does not recognise those beyond U+FFFF.
    let hidden = |c: char| c.len_utf16() == 1 && is_format(c);
    // Glyphs that render as nothing.
    let blank = |c: char| {
        matches!(
            c,
            '\u{115F}' | '\u{1160}' | '\u{3164}' | '\u{FFA0}' | '\u{2800}'
        )
    };
    let kept = name
        .chars()
        .filter(|c| !c.is_control() && !hidden(*c) && !blank(*c));
    let spaced: String = kept
        .map(|c| if c.is_whitespace() { ' ' } else { c })
        .collect();
    spaced.trim().to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    // Halfway between two shorter numbers, which is the point.
    #[allow(clippy::excessive_precision)]
    fn halfway_numbers_end_in_an_even_digit() {
        for (value, text) in [
            (3_009_898.25, "3009898.2"),
            (-1_918_443.25, "-1918443.2"),
            (-4.451_823_8e-38, "-4.4518238E-38"),
        ] {
            assert_eq!(float(value), text);
        }
    }

    #[test]
    fn numbers_read_like_dotnet() {
        for (value, text) in [
            (0.1, "0.1"),
            (100.0, "100"),
            (123_456_789.0, "123456790"),
            (1e9, "1E+09"),
            (1.5e10, "1.5E+10"),
            (0.0001, "0.0001"),
            (0.00001, "1E-05"),
            (-9.81, "-9.81"),
            (0.0, "0"),
            (f32::MAX, "3.4028235E+38"),
            (f32::NAN, "NaN"),
            (f32::NEG_INFINITY, "-\u{221E}"),
        ] {
            assert_eq!(float(value), text);
        }
    }

    #[test]
    fn invisible_names_become_empty() {
        assert_eq!(sanitize_display_name(" \u{200B}\u{3164}\t"), "");
        assert_eq!(sanitize_display_name(" A\u{3000}\u{202E}b\n "), "A b");
        assert_eq!(truncate("a\u{1F600}b", 2), "a");
        assert_eq!(truncate("a\u{1F600}b", 3), "a\u{1F600}");
    }
}
