//! Prints what this server's pure functions make of many pseudo-random inputs, one case per line:
//! `kind|input|...|output`, bytes in hex. `parity --oracle=<file>` recomputes every line with the
//! official implementation and fails on any difference.

use basis_avatar::{delta, repack};
use basis_protocol::*;
use basis_wire::{Reader, Writer};
use std::io::Write;
use std::sync::OnceLock;

/// Xorshift: the same cases in every run.
struct Random(u64);

impl Random {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0 >> 11
    }

    fn below(&mut self, limit: usize) -> usize {
        self.next() as usize % limit
    }

    fn one_in(&mut self, count: usize) -> bool {
        self.below(count) == 0
    }

    fn bytes(&mut self, length: usize) -> Vec<u8> {
        (0..length).map(|_| self.next() as u8).collect()
    }

    fn pick<'a, T>(&mut self, from: &'a [T]) -> &'a T {
        &from[self.below(from.len())]
    }

    /// Up to `length` characters: ordinary ones, look-alikes, invisible ones and long ones.
    fn text(&mut self, length: usize) -> String {
        static CHARACTERS: OnceLock<Vec<char>> = OnceLock::new();
        const POOL: &str = "aаeеoοіi1!s$5@4 .-_*AЕfсkcuthpgnrdé漢😀\u{200b}\u{301}\u{ad}\t\n\r/\\\"<>:#?%&\u{2028}\u{feff}\u{110bd}\u{0}\u{7f}\u{85}\u{3000}\u{fffd}";
        let pool = CHARACTERS.get_or_init(|| POOL.chars().collect());
        (0..self.below(length + 1))
            .map(|_| *self.pick(pool))
            .collect()
    }
}

fn hex(bytes: impl AsRef<[u8]>) -> String {
    let bytes = bytes.as_ref().iter();
    bytes.map(|byte| format!("{byte:02X}")).collect()
}

fn list(texts: &[String]) -> String {
    let texts: Vec<String> = texts.iter().map(hex).collect();
    texts.join(",")
}

fn array<const N: usize>(bytes: Vec<u8>) -> [u8; N] {
    bytes.try_into().expect("asked for this length")
}

type Section = fn(&mut Random, &mut Vec<u8>) -> std::io::Result<()>;

/// Every section is made in this many parts, each with random numbers of its own.
const PARTS: usize = 8;

fn main() -> std::io::Result<()> {
    let sections: [Section; 8] = [poses, rights, filtered, chat, logins, bundles, ids, names];
    let parts = sections.iter().flat_map(|section| [*section; PARTS]);
    let parts: Vec<Section> = parts.chain([few as Section]).collect();
    let mut out = std::io::stdout().lock();
    let words = wordfilter::default_words_vec();
    writeln!(out, "words|{}", list(&words))?;
    std::thread::scope(|scope| {
        let working: Vec<_> = (1..)
            .zip(parts)
            .map(|(seed, make)| {
                scope.spawn(move || {
                    let mut lines = Vec::new();
                    let mut random = Random(0x9E37_79B9_7F4A_7C15_u64.wrapping_mul(2 * seed + 1));
                    make(&mut random, &mut lines).map(|()| lines)
                })
            })
            .collect();
        for part in working {
            out.write_all(&part.join().expect("no case may panic")?)?;
        }
        out.flush()
    })
}

fn poses(r: &mut Random, out: &mut Vec<u8>) -> std::io::Result<()> {
    let high = AvatarQuality::High.payload_size();
    let all = [
        AvatarQuality::VeryLow,
        AvatarQuality::Low,
        AvatarQuality::Medium,
        AvatarQuality::High,
    ];

    for _ in 0..10_000 / PARTS {
        let pose = r.bytes(high);
        let lower = all[..3].iter().rev();
        let lower: String = lower
            .map(|quality| hex(repack::repack_high(&pose, *quality).unwrap()))
            .collect();
        writeln!(out, "repack|{}|{lower}", hex(&pose))?;

        let quality = *r.pick(&all);
        let before = r.bytes(quality.payload_size());
        let mut after = before.clone();
        for _ in 0..r.below(20) {
            let at = r.below(after.len());
            after[at] ^= 1 << r.below(8);
        }
        if r.one_in(10) {
            after = r.bytes(after.len());
        }
        let change = delta::build(&before, &after, quality).unwrap();
        let index = quality as u8;
        let (before, after, change) = (hex(before), hex(after), hex(change));
        writeln!(out, "delta|{index}|{before}|{after}|{change}")?;
    }
    Ok(())
}

fn rights(r: &mut Random, out: &mut Vec<u8>) -> std::io::Result<()> {
    let mut nodes: Vec<String> = permission_bitset::INDEX_TO_NODE
        .iter()
        .map(ToString::to_string)
        .collect();
    nodes.extend(
        [
            "basis.chat.lockbypass",
            "custom.node",
            "BASIS.moderation.KICK",
        ]
        .map(Into::into),
    );
    for _ in 0..10_000 / PARTS {
        let mut some = |one_in| -> Vec<String> {
            let chosen = nodes.iter().filter(|_| r.one_in(one_in));
            chosen.cloned().collect()
        };
        let (allowed, denied) = (some(4), some(8));
        let (bits, extras) = permission_bitset::encode(&allowed, &denied);
        let packed = hex(permission_compression::compress(&allowed));
        let (allowed, denied, extras) = (list(&allowed), list(&denied), list(&extras));
        writeln!(
            out,
            "rights|{allowed}|{denied}|{}/{extras}|{packed}",
            hex(bits)
        )?;
    }
    Ok(())
}

fn filtered(r: &mut Random, out: &mut Vec<u8>) -> std::io::Result<()> {
    let words = wordfilter::default_words_vec();
    for _ in 0..30_000 / PARTS {
        let mut text = String::new();
        for _ in 0..=r.below(5) {
            let word = r.pick(&words).clone();
            match r.below(3) {
                0 => text.push_str(&word),
                1 => {
                    for letter in word.chars() {
                        if r.one_in(5) {
                            text.push_str(&r.text(1));
                        } else {
                            text.push(letter);
                        }
                    }
                }
                _ => text.push_str(&r.text(7)),
            }
            if r.one_in(2) {
                text.push(' ');
            }
        }
        let filtered = wordfilter::filter(&text, &words);
        writeln!(out, "filter|{}|{}", hex(&text), hex(filtered))?;
    }
    Ok(())
}

fn chat(r: &mut Random, out: &mut Vec<u8>) -> std::io::Result<()> {
    for number in 0..30_000 / PARTS {
        let mut body = Vec::new();
        let length = r.below(700);
        while body.len() < length {
            if number % 3 == 0 {
                body.extend(r.bytes(1));
            } else {
                body.extend_from_slice(r.text(3).as_bytes());
            }
        }
        let declared = if r.one_in(10) {
            r.below(800)
        } else {
            body.len()
        };
        let mut message = (declared as u16).to_le_bytes().to_vec();
        message.append(&mut body);
        if !r.one_in(4) {
            message.push(r.below(3) as u8);
        }
        let relayed = parse_chat(&message).map_or("error".into(), |(text, sound)| {
            hex(build_server_chat(7, &text, sound))
        });
        writeln!(out, "chat|{}|{relayed}", hex(message))?;
    }
    Ok(())
}

fn logins(r: &mut Random, out: &mut Vec<u8>) -> std::io::Result<()> {
    for _ in 0..504 / PARTS {
        let (own, other) = (array(r.bytes(32)), array(r.bytes(32)));
        let client = basis_crypto::public_key(&other);
        let server = basis_crypto::public_key(&own);
        let (nonce, payload) = (r.bytes(32), array(r.bytes(32)));
        let (did, id) = (
            format!("did:key:z{}", r.next()),
            format!("server{}", r.next()),
        );
        let transcript =
            basis_crypto::build_login_transcript(&did, &id, &nonce, &client, &server, &payload);
        let key = basis_crypto::derive_server_key(&own, &client, &server).unwrap();
        let input = [&nonce[..], &client, &server, &payload, &own].map(hex);
        let output = [hex(transcript), hex(key)].join("/");
        writeln!(out, "login|{did}|{id}|{}|{output}", input.join("|"))?;
    }
    Ok(())
}

fn bundles(r: &mut Random, out: &mut Vec<u8>) -> std::io::Result<()> {
    for _ in 0..5000 / PARTS {
        let mut groups = Vec::new();
        for channel in [6u8, 10, 12, 30] {
            if r.one_in(2) {
                let filler = r.next() as u8;
                let messages = (0..=r.below(4)).map(|_| {
                    let length = 1 + r.below(180);
                    if r.one_in(2) {
                        vec![filler; length]
                    } else {
                        r.bytes(length)
                    }
                });
                groups.push((channel, messages.collect::<Vec<_>>()));
            }
        }
        if groups.is_empty() {
            continue;
        }
        let zstd = bundle::Zstd {
            enabled: r.one_in(2),
            deltas: r.one_in(2),
            level: -2,
        };
        let flat = groups.iter().flat_map(|(channel, messages)| {
            let messages = messages.iter();
            messages.map(|message| bundle::Message::from((*channel, &message[..])))
        });
        let flat: Vec<bundle::Message<'_>> = flat.collect();
        let packed = hex(bundle::Builder::default().build(&flat, zstd).unwrap());
        let messages = groups.iter().flat_map(|(channel, messages)| {
            let named = messages.iter();
            named.map(move |message| format!("{channel}:{}", hex(message)))
        });
        let messages: Vec<String> = messages.collect();
        writeln!(out, "bundle|{packed}|{}", messages.join(","))?;
    }
    Ok(())
}

fn ids(r: &mut Random, out: &mut Vec<u8>) -> std::io::Result<()> {
    for _ in 0..20_000 / PARTS {
        let digits = |r: &mut Random, count: usize, pool: &[u8]| -> String {
            (0..count).map(|_| char::from(*r.pick(pool))).collect()
        };
        let (lower, upper) = (b"0123456789abcdef", b"0123456789ABCDEF");
        let case = if r.one_in(2) { &lower[..] } else { &upper[..] };
        let id = match r.below(7) {
            0 => {
                let plain = digits(r, 32, case);
                let (a, rest) = plain.split_at(8);
                let parts = [&rest[..4], &rest[4..8], &rest[8..12], &rest[12..]];
                format!("{a}-{}", parts.join("-"))
            }
            1 => digits(r, 32, case),
            2 => {
                let count = 1 + r.below(21);
                digits(r, count, b"0123456789")
            }
            3 => {
                let count = r.below(70);
                digits(r, count, case)
            }
            4 => {
                let count = r.below(60);
                format!("did:key:{}", digits(r, count, b"z6MkabcXYZ123"))
            }
            5 => digits(r, 32, b"0123456789abCD-"),
            _ => r.text(40),
        };
        let mut w = Writer::new();
        write_compact_id(&mut w, &id);
        let back = read_compact_id(&mut Reader::new(w.as_slice())).unwrap();
        assert_eq!(back, id);
        writeln!(out, "id|{}|{}", hex(id), hex(w.as_slice()))?;
    }
    Ok(())
}

fn names(r: &mut Random, out: &mut Vec<u8>) -> std::io::Result<()> {
    for _ in 0..30_000 / PARTS {
        let name = r.text(30);
        let clean = dotnet::sanitize_display_name(&name);
        writeln!(out, "name|{}|{}", hex(name), hex(clean))?;
        let number = f32::from_bits(r.next() as u32);
        let number = if r.one_in(2) {
            number
        } else {
            (r.next() as i32 % 100_000) as f32 / 100.0
        };
        writeln!(
            out,
            "number|{:08X}|{}",
            number.to_bits(),
            dotnet::float(number)
        )?;
        let link = match r.below(3) {
            0 => format!("https://{}", r.text(12)),
            1 => format!("http://example.org/{}", r.text(12)),
            _ => r.text(20),
        };
        writeln!(out, "link|{}|{}", hex(&link), share::is_plain_link(&link))?;
        let folder = shared_folder(r);
        let kinds = share::folder_item_kinds(&folder);
        let kinds = kinds.map_or("error".into(), hex);
        writeln!(out, "folder|{}|{kinds}", hex(folder))?;
        let setting = shared_setting(r);
        let valid = share::is_setting(&setting);
        writeln!(out, "setting|{}|{valid}", hex(setting))?;
    }
    Ok(())
}

/// Cases that are not drawn at random, or hardly.
fn few(r: &mut Random, out: &mut Vec<u8>) -> std::io::Result<()> {
    let high = AvatarQuality::High.payload_size();
    for interval in -100..4000 {
        let byte = encode_avatar_interval(interval, 50);
        let decoded = decode_avatar_interval(byte, 50);
        writeln!(out, "interval|{interval}|{byte}/{decoded}")?;
    }

    for sender in [0u16, 1, 255, 256, 300, 65535] {
        for length in [0, 1, 40] {
            let frame = r.bytes(length);
            let message = hex(build_server_voice(sender, 5, 2, &frame));
            writeln!(out, "voice|{sender}|{}|{message}", hex(frame))?;
        }
        let pose = r.bytes(high);
        let mut message = build_avatar_relay(sender, 9, &pose, &[]);
        let channel = avatar_channel(AvatarQuality::High, false, sender);
        message[interval_offset(channel, sender)] = 3;
        writeln!(out, "pose|{sender}|{}|{}", hex(pose), hex(message))?;
    }
    Ok(())
}

fn field(r: &mut Random, usual: &str) -> String {
    match r.below(12) {
        0 => r.text(20),
        1 => String::new(),
        2 => format!("{usual}{}", r.text(2)),
        3 => "x".repeat(60 + r.below(80)),
        _ => usual.into(),
    }
}

fn shared_folder(r: &mut Random) -> String {
    let mut lines = vec![
        field(r, "basis-folder:1"),
        format!("{}\t{}", field(r, "id-1"), field(r, "Kit")),
    ];
    for _ in 0..r.below(4) {
        let kind = r.pick(&["0", "1", "2", "3", "01", "+1", " 1"]).to_string();
        let (kind, url) = (field(r, &kind), field(r, "https://a.io/x"));
        let mut item = vec![kind, url, field(r, "pw"), field(r, "Item")];
        item.truncate(if r.one_in(8) { r.below(5) } else { 4 });
        lines.push(item.join("\t"));
    }
    let end = *r.pick(&["\n", "\n", "\n", "\r\n"]);
    lines.join(end)
}

fn shared_setting(r: &mut Random) -> String {
    let value = |r: &mut Random| {
        let (kind, value) = *r.pick(&[
            ("b", "1"),
            ("b", "true"),
            ("n", "-1.5e3"),
            ("n", "1,5"),
            ("n", "NaN"),
            ("n", "1e999"),
            ("n", " 1"),
            ("n", ".5"),
            ("n", "5."),
            ("t", "text"),
            ("x", "1"),
        ]);
        (field(r, kind), field(r, value))
    };
    let place = [field(r, "settings"), field(r, "tab"), field(r, "key")];
    let mut lines = vec![
        field(r, "basis-setting:1"),
        place.join("\t"),
        format!("{}\t{}", field(r, "Title"), field(r, "Path")),
    ];
    if r.one_in(2) {
        let (kind, value) = value(r);
        lines.push(format!("{kind}\t{value}\t{}", field(r, "Shown")));
    } else if r.one_in(2) {
        lines.push(String::new());
        for _ in 0..r.below(4) {
            let (kind, value) = value(r);
            lines.push(format!("{}\t{kind}\t{value}", field(r, "key")));
        }
    }
    lines.join("\n")
}
