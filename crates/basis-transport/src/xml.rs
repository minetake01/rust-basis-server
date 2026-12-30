//! The little XML the moderation files need: flat records of text elements.

/// Text of the first `name` element, empty if there is none.
pub fn text(xml: &str, name: &str) -> String {
    let Some((_, rest)) = xml.split_once(&format!("<{name}>")) else {
        return String::new();
    };
    let Some((value, _)) = rest.split_once(&format!("</{name}>")) else {
        return String::new();
    };
    value
        .trim()
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
        .replace("&apos;", "'")
        .replace("&amp;", "&")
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
    let value = value
        .replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
        .replace('\'', "&apos;");
    format!("<{name}>{value}</{name}>")
}

/// Whether XML can hold a text at all: most control characters have no place in it. .NET refuses
/// to write them, and one file with them keeps C# from loading any in the same folder.
pub fn check(xml: &str) -> std::io::Result<()> {
    let bad = |c: char| c < ' ' && !matches!(c, '\t' | '\n' | '\r');
    if xml.contains(|c: char| bad(c) || matches!(c, '\u{FFFE}' | '\u{FFFF}')) {
        let message = "There was an error generating the XML document.";
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            message,
        ));
    }
    Ok(())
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

pub fn write(path: &std::path::Path, content: &str) {
    if let Some(parent) = path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    if let Err(e) = std::fs::write(path, content) {
        basis_logging::error!("Could not save {}: {e}", path.display());
    }
}
