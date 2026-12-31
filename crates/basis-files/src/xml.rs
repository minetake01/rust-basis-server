//! The little XML the server's own files need: flat records of text elements, and tags with
//! attributes. config.xml, which people edit, is read with a real parser instead.

use std::io;

pub fn escape(text: &str) -> String {
    text.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
        .replace('\'', "&apos;")
}

/// For the value of an attribute, in which a reader would take these for spaces.
pub fn escape_attribute(text: &str) -> String {
    escape(text)
        .replace('\t', "&#x9;")
        .replace('\n', "&#xA;")
        .replace('\r', "&#xD;")
}

/// The character `&name;` stands for.
fn named(name: &str) -> Option<char> {
    Some(match name {
        "amp" => '&',
        "lt" => '<',
        "gt" => '>',
        "quot" => '"',
        "apos" => '\'',
        _ => return None,
    })
}

/// Like [`named`], or by its number.
fn named_or_numbered(name: &str) -> Option<char> {
    named(name).or_else(|| {
        let number = name.strip_prefix('#')?;
        let code = match number.strip_prefix('x') {
            Some(hex) => u32::from_str_radix(hex, 16),
            None => number.parse(),
        };
        char::from_u32(code.ok()?)
    })
}

/// Undoes escaping. What `meaning` does not know stays as it is.
fn unescape(text: &str, meaning: fn(&str) -> Option<char>) -> String {
    let mut parts = text.split('&');
    let mut out = parts.next().unwrap_or_default().to_string();
    for part in parts {
        let known = part.split_once(';');
        match known.and_then(|(name, rest)| Some((meaning(name)?, rest))) {
            Some((c, rest)) => {
                out.push(c);
                out.push_str(rest);
            }
            None => {
                out.push('&');
                out.push_str(part);
            }
        }
    }
    out
}

/// Text of the first `name` element, empty if there is none.
pub fn text(xml: &str, name: &str) -> String {
    let Some((_, rest)) = xml.split_once(&format!("<{name}>")) else {
        return String::new();
    };
    let Some((value, _)) = rest.split_once(&format!("</{name}>")) else {
        return String::new();
    };
    unescape(value.trim(), named)
}

/// The value of an attribute in a tag, empty if there is none.
pub fn attribute(tag: &str, name: &str) -> String {
    let Some((_, rest)) = tag.split_once(&format!("{name}=")) else {
        return String::new();
    };
    let quote = rest.chars().next().filter(|c| matches!(c, '"' | '\''));
    let value = quote.and_then(|quote| rest[1..].split_once(quote));
    value.map_or_else(String::new, |(value, _)| unescape(value, named_or_numbered))
}

/// The contents of every `name` element.
pub fn records<'a>(xml: &'a str, name: &str) -> Vec<&'a str> {
    let close = format!("</{name}>");
    xml.split(&format!("<{name}>"))
        .skip(1)
        .filter_map(|record| Some(record.split_once(&close)?.0))
        .collect()
}

/// `<name>value</name>`.
pub fn element(name: &str, value: &str) -> String {
    format!("<{name}>{}</{name}>", escape(value))
}

/// A file about one thing: `kind` with an element for each of its fields.
pub fn document(kind: &str, fields: &[String]) -> String {
    let fields = fields.join("\n  ");
    format!("<?xml version=\"1.0\" encoding=\"utf-8\"?>\n<{kind}>\n  {fields}\n</{kind}>")
}

/// A list as .NET's `XmlSerializer` writes it: `ArrayOf{kind}` with one record per item.
pub fn list(kind: &str, records: impl Iterator<Item = Vec<String>>) -> String {
    let mut xml = format!("<?xml version=\"1.0\"?>\n<ArrayOf{kind}>\n");
    for fields in records {
        let fields = fields.join("\n    ");
        xml.push_str(&format!("  <{kind}>\n    {fields}\n  </{kind}>\n"));
    }
    xml.push_str(&format!("</ArrayOf{kind}>\n"));
    xml
}

/// Whether XML can hold a text at all: most control characters have no place in it. .NET refuses
/// to write them, and one file with them keeps C# from loading any in the same folder.
pub fn check(xml: &str) -> io::Result<()> {
    let bad = |c: char| c < ' ' && !matches!(c, '\t' | '\n' | '\r');
    if xml.contains(|c: char| bad(c) || matches!(c, '\u{FFFE}' | '\u{FFFF}')) {
        let message = "There was an error generating the XML document.";
        return Err(io::Error::new(io::ErrorKind::InvalidData, message));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn what_was_escaped_reads_back() {
        let tricky = "a & b < c > \"d\" 'e' &lt; &amp;amp; &x; &#65; &";
        assert_eq!(text(&element("T", tricky), "T"), tricky);
        let value = "tab\tline\r\n & 'quotes'";
        let tag = format!("Node value=\"{}\"", escape_attribute(value));
        assert!(!tag.contains(['\t', '\r', '\n']));
        assert_eq!(attribute(&tag, "value"), value);
    }

    #[test]
    fn attributes_take_either_quote_and_numbers() {
        assert_eq!(attribute("Group name='a&#65;&#x42;'", "name"), "aAB");
        assert_eq!(attribute("Group name=\"&#xZZ;&no;\"", "name"), "&#xZZ;&no;");
        for broken in ["Group", "Group name=", "Group name=a", "Group name=\"a"] {
            assert_eq!(attribute(broken, "name"), "", "{broken}");
        }
    }

    #[test]
    fn records_are_told_apart() {
        let xml = "<A><string>one</string><string> two </string><string>cut";
        assert_eq!(records(xml, "string"), ["one", " two "]);
    }
}
