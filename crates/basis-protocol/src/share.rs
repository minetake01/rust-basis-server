//! Content share messages and the checks C# runs on them before relaying
//! (`ContentShareMessage.cs`, `ContentShareFolder.cs`, `ContentShareSetting.cs`).

use basis_wire::wire::{Reader, WireResult, Writer};
use std::net::Ipv6Addr;

pub const SHARE_SUB_DROP: u8 = 0;
pub const SHARE_SUB_CLEANUP: u8 = 1;

pub const SHARE_AVATAR: u8 = 0;
pub const SHARE_PROP: u8 = 1;
pub const SHARE_WORLD: u8 = 2;
pub const SHARE_SERVER: u8 = 3;
pub const SHARE_DOLLY_TRACK: u8 = 4;
pub const SHARE_LINK: u8 = 5;
pub const SHARE_TEXT: u8 = 6;
pub const SHARE_FOLDER: u8 = 7;
pub const SHARE_SETTING: u8 = 8;
pub const SHARE_PORTAL: u8 = 9;
pub const SHARE_CAMERA_PRESET: u8 = 10;

const MAX_LENGTH: usize = 16384;
pub const MAX_TEXT_LENGTH: usize = 4096;
pub const MAX_SPHERE_ID_LENGTH: usize = 64;
pub const MAX_PASSWORD_LENGTH: usize = 1024;
const MAX_FOLDER_ITEMS: usize = 128;

/// Length as C# counts it, in UTF-16 units.
pub fn text_length(text: &str) -> usize {
    text.encode_utf16().count()
}

#[derive(Debug, Clone, PartialEq)]
pub struct ContentShare {
    pub sphere_id: String,
    pub url: String,
    pub password: String,
    pub kind: u8,
    pub position: [f32; 3],
}

impl ContentShare {
    pub fn parse(r: &mut Reader<'_>) -> WireResult<Self> {
        Ok(Self {
            sphere_id: r.get_string()?,
            url: r.get_string()?,
            password: r.get_string()?,
            kind: r.get_u8()?,
            position: [r.get_f32()?, r.get_f32()?, r.get_f32()?],
        })
    }

    /// The drop as clients receive it, including the leading sub-type.
    pub fn build(&self, sharer: u16, uuid: &str, name: &str, protected: bool) -> Vec<u8> {
        let mut w = Writer::new();
        w.put_u8(SHARE_SUB_DROP);
        w.put_u16(sharer);
        for text in [uuid, name, &self.sphere_id, &self.url, &self.password] {
            w.put_string(text);
        }
        w.put_u8(self.kind);
        for value in self.position {
            w.put_f32(value);
        }
        w.put_bool(protected);
        w.into_vec()
    }
}

pub fn build_share_cleanup(player: u16, sphere_id: &str) -> Vec<u8> {
    let mut w = Writer::new();
    w.put_u8(SHARE_SUB_CLEANUP);
    w.put_u16(player);
    w.put_string(sphere_id);
    w.into_vec()
}

pub fn max_share_length(kind: u8) -> usize {
    match kind {
        SHARE_LINK | SHARE_TEXT | SHARE_SETTING => MAX_TEXT_LENGTH,
        _ => MAX_LENGTH,
    }
}

/// Portal lifetime in seconds, 0 meaning persistent (`ContentSharePortal.TryReadLifetime`).
pub fn portal_lifetime(value: &str) -> Option<u32> {
    let digits = value.strip_suffix(":rift").unwrap_or(value);
    if digits.is_empty() || digits.len() > 6 || !digits.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    digits.parse().ok().filter(|seconds| *seconds <= 86400)
}

/// Unicode category Cf: characters that change how text reads without being visible.
fn is_format(c: char) -> bool {
    matches!(
        u32::from(c),
        0xAD | 0x600..=0x605
            | 0x61C
            | 0x6DD
            | 0x70F
            | 0x890..=0x891
            | 0x8E2
            | 0x180E
            | 0x200B..=0x200F
            | 0x202A..=0x202E
            | 0x2060..=0x2064
            | 0x2066..=0x206F
            | 0xFEFF
            | 0xFFF9..=0xFFFB
            | 0x110BD
            | 0x110CD
            | 0x13430..=0x1343F
            | 0x1BCA0..=0x1BCA3
            | 0x1D173..=0x1D17A
            | 0xE0001
            | 0xE0020..=0xE007F
    )
}

/// Splits an absolute http or https address the way .NET's `Uri` does and returns its host.
/// `None` if there is none, or if the port is not a number up to 65535.
fn web_host(value: &str) -> Option<&str> {
    let (scheme, rest) = value.split_once("://")?;
    if !["http", "https"]
        .iter()
        .any(|s| scheme.eq_ignore_ascii_case(s))
    {
        return None;
    }
    let authority = rest.split(['/', '\\', '?', '#']).next()?;
    let host_start = authority.rfind('@').map_or(0, |at| at + 1);
    let host = &authority[host_start..];
    let end = match host.strip_prefix('[') {
        Some(address) => address.find(']')? + 2,
        None => host.find(':').unwrap_or(host.len()),
    };
    let port = &host[end..];
    let digits = port.strip_prefix(':').unwrap_or(port);
    let port_ok = digits.is_empty()
        || port.starts_with(':')
            && digits.bytes().all(|b| b.is_ascii_digit())
            && digits.parse::<u32>().is_ok_and(|port| port <= 65535);
    (port_ok && end > 0).then(|| &host[..end])
}

/// A number as `inet_aton` reads it: decimal, 0-prefixed octal or 0x-prefixed hexadecimal.
fn address_part(part: &str) -> Option<u64> {
    let hex = part.strip_prefix("0x").or_else(|| part.strip_prefix("0X"));
    let (digits, radix) = match hex {
        Some(digits) => (digits, 16),
        None if part.len() > 1 && part.starts_with('0') => (&part[1..], 8),
        None => (part, 10),
    };
    if digits.is_empty() || digits.starts_with('+') {
        return None;
    }
    u64::from_str_radix(digits, radix).ok()
}

fn is_ipv4(host: &str) -> bool {
    let parts: Option<Vec<u64>> = host.split('.').map(address_part).collect();
    let Some((last, leading)) = parts.as_deref().and_then(<[u64]>::split_last) else {
        return false;
    };
    leading.len() < 4
        && leading.iter().all(|part| *part <= 255)
        && *last < 1 << (32 - 8 * leading.len())
}

fn is_domain(host: &str) -> bool {
    let host = host.strip_suffix('.').unwrap_or(host);
    host.split('.').all(|label| {
        label.len() <= 63
            && label.starts_with(|c: char| c.is_ascii_alphanumeric())
            && label
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
    })
}

/// Browsers read a host whose last label is a number as an IPv4 address.
fn ends_in_number(host: &str) -> bool {
    let host = host.strip_suffix('.').unwrap_or(host);
    let last = host.rsplit('.').next().unwrap_or(host);
    match last.strip_prefix("0x").or_else(|| last.strip_prefix("0X")) {
        Some(hex) => hex.bytes().all(|b| b.is_ascii_hexdigit()),
        None => last.bytes().all(|b| b.is_ascii_digit()),
    }
}

/// The ASCII form of a host with international characters.
fn ascii_host(host: &str) -> Option<String> {
    if host.is_ascii() {
        return Some(host.to_string());
    }
    // Stricter than .NET only where a label begins or ends with a hyphen.
    idna::domain_to_ascii(host).ok().filter(|ascii| {
        !ascii
            .split('.')
            .any(|label| label.starts_with('-') || label.ends_with('-'))
            && !host
                .split('.')
                .any(|label| label.starts_with('-') || label.ends_with('-'))
    })
}

/// `ContentSharePayload.TryParseLink`: one plain web address that cannot be misread.
pub fn is_plain_link(value: &str) -> bool {
    let forbidden = |c: char| {
        c.is_whitespace() || c.is_control() || matches!(c, '\\' | '"' | '<' | '>') || is_format(c)
    };
    if text_length(value) > MAX_TEXT_LENGTH || value.contains(forbidden) {
        return false;
    }
    let Some(host) = web_host(value) else {
        return false;
    };
    let authority = value.split(['/', '?', '#']).nth(2).unwrap_or_default();
    if authority.rfind('@').is_some_and(|at| at > 0) {
        return false;
    }
    if let Some(address) = host.strip_prefix('[') {
        return address.trim_end_matches(']').parse::<Ipv6Addr>().is_ok();
    }
    is_ipv4(host)
        || ascii_host(host)
            .is_some_and(|host| host.len() <= 254 && is_domain(&host) && !ends_in_number(&host))
}

/// `ContentShareFolder.IsShareableUrl`, which is laxer about the host than a link.
fn is_shareable_url(value: &str) -> bool {
    if text_length(value) > MAX_LENGTH || value.contains(char::is_control) {
        return false;
    }
    let value = value.trim();
    let authority = value.split(['/', '?', '#']).nth(2).unwrap_or_default();
    let Some(host) = web_host(value).filter(|_| !authority.contains('\\')) else {
        return false;
    };
    if let Some(address) = host.strip_prefix('[') {
        let address = address.trim_end_matches(']');
        let address = address.split('%').next().unwrap_or(address);
        return address.parse::<Ipv6Addr>().is_ok();
    }
    let host = host.strip_suffix('.').unwrap_or(host);
    host.split(['.', '。', '．', '｡']).all(|label| {
        !label.is_empty()
            && label
                .chars()
                .all(|c| !c.is_ascii() || c.is_ascii_alphanumeric() || matches!(c, '-' | '_'))
    })
}
/// Undoes the escapes of `ContentShareFolder.AppendField`.
fn read_field(field: &str) -> String {
    let mut out = String::with_capacity(field.len());
    let mut rest = field;
    while let Some(at) = rest.find('%') {
        out.push_str(&rest[..at]);
        rest = &rest[at..];
        let decoded = match rest.as_bytes().get(1..3) {
            Some(b"25") => Some('%'),
            Some(b"09") => Some('\t'),
            Some(b"0A" | b"0a") => Some('\n'),
            Some(b"0D" | b"0d") => Some('\r'),
            _ => None,
        };
        out.push(decoded.unwrap_or('%'));
        rest = &rest[if decoded.is_some() { 3 } else { 1 }..];
    }
    out + rest
}

fn lines_after<'a>(payload: &'a str, header: &str) -> Option<Vec<&'a str>> {
    let lines: Vec<&str> = payload
        .split('\n')
        .map(|line| line.trim_end_matches('\r'))
        .collect();
    (lines.len() >= 3 && lines[0] == header).then(|| lines[1..].to_vec())
}

/// Content types listed in a shared folder, or `None` if C# would refuse it
/// (`ContentShareFolder.TryRead`).
pub fn folder_item_kinds(payload: &str) -> Option<Vec<u8>> {
    if text_length(payload) > MAX_LENGTH {
        return None;
    }
    let lines = lines_after(payload, "basis-folder:1")?;
    let id = read_field(lines[0].split('\t').next()?);
    let id_ok = |b: u8| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_');
    if id.is_empty() || id.len() > 64 || !id.bytes().all(id_ok) {
        return None;
    }
    let mut kinds = Vec::new();
    for line in lines[1..].iter().filter(|line| !line.is_empty()) {
        if kinds.len() == MAX_FOLDER_ITEMS {
            return None;
        }
        let fields: Vec<&str> = line.split('\t').collect();
        if fields.len() < 3 || !fields[0].bytes().all(|b| b.is_ascii_digit()) {
            return None;
        }
        let kind = fields[0].parse().ok().filter(|kind| *kind <= SHARE_WORLD)?;
        if !is_shareable_url(&read_field(fields[1])) || fields[2].is_empty() {
            return None;
        }
        kinds.push(kind);
    }
    (!kinds.is_empty()).then_some(kinds)
}

fn is_plain_text(value: &str) -> bool {
    !value.contains(|c: char| c.is_control() || is_format(c))
}

fn is_number(value: &str) -> bool {
    // .NET accepts trailing NULs.
    let value = value.trim_end_matches('\0');
    value
        .bytes()
        .all(|b| b.is_ascii_digit() || matches!(b, b'+' | b'-' | b'.' | b'e' | b'E'))
        && value.parse::<f64>().is_ok_and(f64::is_finite)
}

/// `ContentShareSetting.TryRead`.
pub fn is_setting(payload: &str) -> bool {
    if text_length(payload) > MAX_TEXT_LENGTH {
        return false;
    }
    let Some(lines) = lines_after(payload, "basis-setting:1") else {
        return false;
    };
    let place: Vec<String> = lines[0].split('\t').map(read_field).collect();
    if place.len() < 3 {
        return false;
    }
    let menu_ok = |b: u8| b.is_ascii_digit() || b.is_ascii_lowercase() || b"-_.".contains(&b);
    let menu = &place[0];
    let key_ok =
        |key: &String| !key.trim().is_empty() && text_length(key) <= 128 && is_plain_text(key);
    if menu.is_empty() || menu.len() > 32 || !menu.bytes().all(menu_ok) {
        return false;
    }
    if !place[1..3].iter().all(key_ok) {
        return false;
    }
    let Some(line) = lines.get(2).filter(|line| !line.is_empty()) else {
        return true;
    };
    let value: Vec<String> = line.split('\t').map(read_field).collect();
    if value.len() < 2 || text_length(&value[1]) > 256 {
        return false;
    }
    match value[0].as_str() {
        "bool" => matches!(value[1].as_str(), "true" | "false"),
        "number" => value[1].len() <= 64 && is_number(&value[1]),
        "text" => is_plain_text(&value[1]),
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn links_must_be_plain_web_addresses() {
        for link in [
            "https://example.com/watch?v=abc&list=x#t=10",
            "http://localhost:8080/",
            "https://bücher.example/straße",
            "http://192.168.1.1/admin",
            "https://[2001:db8::1]:8443/x",
            "https://example.com/a|b{c}",
            "https://exa_mple.com/",
            "http://2130706433/",
        ] {
            assert!(is_plain_link(link), "{link}");
        }
        let long = format!("https://example.com/{}", "a".repeat(MAX_TEXT_LENGTH));
        for link in [
            "file:///C:/Windows/System32/calc.exe",
            "javascript:alert(1)",
            "steam://run/440",
            "https://example.com/a b",
            " https://example.com",
            "https://example.com/\u{202E}gpj.exe",
            "https://example.com/\u{E0041}x",
            "https://",
            "example.com",
            "",
            "https://trusted.example@evil.example/",
            "https://user:pass@example.com/",
            "https://evil.example\\@trusted.example/",
            "https://example.com/\"onmouseover",
            "https://example.com/<script>",
            "http://0x/",
            "http://1.2.3.4.5/",
            "http://[fe80::1%25eth0]/",
            "http://-example.com/",
            "http://ä-.com/",
            &long,
        ] {
            assert!(!is_plain_link(link), "{link}");
        }
    }

    #[test]
    fn portal_lifetimes() {
        assert_eq!(portal_lifetime("0"), Some(0));
        assert_eq!(portal_lifetime("60:rift"), Some(60));
        for bad in [
            "",
            "-1",
            "abc",
            "86401",
            " 60",
            ":rift",
            "60:orb",
            "60:rift:rift",
        ] {
            assert_eq!(portal_lifetime(bad), None, "{bad}");
        }
    }

    #[test]
    fn folders_list_their_item_types() {
        let folder = |items: &str| format!("basis-folder:1\nabc-1\tKit\n{items}");
        assert_eq!(
            folder_item_kinds(&folder(
                "1\thttps://e.io/my a.BEE\tp%09w\tN\n0\thttp://e.io/b\tx\r\n"
            )),
            Some(vec![1, 0])
        );
        let item = "1\thttps://e.io/a\tp\n";
        assert!(folder_item_kinds(&folder(&item.repeat(128))).is_some());
        for bad in [
            "",
            "3\thttps://e.io/a\tp",
            "1\tfile:///C:/x\tp",
            "1\thttps://e.io/a%0Ab\tp",
            "1\thttps://e.io/a\t",
            "1\thttps://e.io/a",
            "+1\thttps://e.io/a\tp",
            &item.repeat(129),
        ] {
            assert_eq!(folder_item_kinds(&folder(bad)), None, "{bad}");
        }
    }

    #[test]
    fn settings_name_a_place_and_maybe_a_value() {
        let setting = |value: &str| format!("basis-setting:1\nsettings\ttab\tkey\nTitle{value}");
        for good in [
            "",
            "\nbool\ttrue",
            "\nnumber\t-1E-05\tx",
            "\ntext\ta%09b%",
            "\n\n>a\tzz\tb",
        ] {
            let ok = good != "\ntext\ta%09b%";
            assert_eq!(is_setting(&setting(good)), ok, "{good}");
        }
        for bad in [
            "\nbool\tTrue",
            "\nnumber\tinf",
            "\nnumber\t1e400",
            "\ncolor\t#fff",
            "\nbool",
        ] {
            assert!(!is_setting(&setting(bad)), "{bad}");
        }
        assert!(!is_setting("basis-setting:1\nsettings\ttab\t \nTitle"));
    }

    #[test]
    fn drops_carry_the_sharer_the_server_knows() {
        let mut w = Writer::new();
        for text in ["id", "https://e.io", "pw"] {
            w.put_string(text);
        }
        w.put_u8(SHARE_LINK);
        for value in [1.0, 2.0, 3.0] {
            w.put_f32(value);
        }
        let sent = w.into_vec();
        let share = ContentShare::parse(&mut Reader::new(&sent)).unwrap();
        let built = share.build(7, "did", "Name", true);
        let mut r = Reader::new(&built);
        assert_eq!((r.get_u8().unwrap(), r.get_u16().unwrap()), (0, 7));
        assert_eq!(r.get_string().unwrap(), "did");
        assert_eq!(r.get_string().unwrap(), "Name");
        assert_eq!(built[r.position()..], [&sent[..], &[1]].concat());
    }
}
