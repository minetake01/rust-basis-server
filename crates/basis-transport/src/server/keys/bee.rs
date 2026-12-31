//! Turns the password of a content file into the keys it leads to: a port of C#
//! `BasisServerBeeKeys`. Players then get keys to that one file instead of the password.
//!
//! A file is `[connector length:8][connector][section]...`. Connector and sections each begin with
//! the salt of their key; the connector is JSON that says how long the sections are.

use crate::server::keys::ledger::{Id, KEY_BYTES, MAX_ENTRIES, SALT_BYTES};
use aes::cipher::{block_padding::Pkcs7, BlockDecryptMut, KeyIvInit};
use basis_clock::Busy;
use serde_json::Value;
use std::collections::HashSet;
use std::io::Read;
use std::sync::mpsc::{channel, Receiver, Sender};
use std::sync::{Arc, Mutex};
use std::time::Duration;

const HEADER_BYTES: u64 = 8;
const IV_BYTES: usize = 16;
const ITERATIONS: u32 = 10_000;
const MAX_CONNECTOR_BYTES: u64 = 64 * 1024 * 1024;
const MAX_SKIP_BYTES: u64 = 512 * 1024 * 1024;
const WORKERS: usize = 4;

struct Job {
    content: Id,
    url: String,
    password: String,
    /// Given back once the keys are there.
    _busy: Busy,
}

pub struct Prepared {
    pub content: Id,
    pub url: String,
    pub grant: Result<Vec<u8>, String>,
}

/// With the password it was prepared from.
type Outcome = (Prepared, String);

/// Prepares keys in the background; downloading takes a while.
#[derive(Default)]
pub struct KeyMaker {
    queue: Option<(Sender<Job>, Receiver<Outcome>)>,
    preparing: HashSet<(String, String)>,
}

impl KeyMaker {
    pub fn prepare(&mut self, content: Id, url: &str, password: &str) {
        let (url, password) = (url.to_string(), password.to_string());
        if !self.preparing.insert((url.clone(), password.clone())) {
            return;
        }
        let (jobs, _) = self.queue.get_or_insert_with(start_workers);
        let _ = jobs.send(Job {
            content,
            url,
            password,
            _busy: Busy::new(),
        });
    }

    pub fn finished(&mut self) -> Option<Prepared> {
        let (prepared, password) = self.queue.as_ref()?.1.try_recv().ok()?;
        self.preparing.remove(&(prepared.url.clone(), password));
        Some(prepared)
    }
}

fn start_workers() -> (Sender<Job>, Receiver<Outcome>) {
    let (jobs, waiting) = channel::<Job>();
    let (results, finished) = channel();
    let waiting = Arc::new(Mutex::new(waiting));
    for _ in 0..WORKERS {
        let (waiting, results) = (Arc::clone(&waiting), results.clone());
        std::thread::spawn(move || loop {
            let job = waiting.lock().map(|jobs| jobs.recv());
            let Ok(Ok(job)) = job else {
                return;
            };
            let prepared = Prepared {
                content: job.content,
                grant: derive(&job.url, &job.password),
                url: job.url,
            };
            if results.send((prepared, job.password)).is_err() {
                return;
            }
        });
    }
    (jobs, finished)
}

fn derive(url: &str, password: &str) -> Result<Vec<u8>, String> {
    let lower = url.to_ascii_lowercase();
    if !lower.starts_with("http://") && !lower.starts_with("https://") {
        return Err("The server can only read content keys from http or https addresses.".into());
    }
    let agent = ureq::AgentBuilder::new()
        .timeout(Duration::from_secs(60))
        .user_agent("BasisServer/1.0 (Basis content keys)");
    // The scenarios name hosts that do not exist. Finding that out takes Windows seconds.
    #[cfg(feature = "virtual-time")]
    let agent = agent.resolver(|address: &str| {
        let known = address.parse().map(|address| vec![address]);
        known.map_err(std::io::Error::other)
    });
    let agent = agent.build();
    let read = |start: u64, length: usize| read(&agent, url, start, length);
    let mut header = [0; HEADER_BYTES as usize];
    header.copy_from_slice(&read(0, HEADER_BYTES as usize)?);
    let length = u64::from_le_bytes(header);
    if length <= (SALT_BYTES + IV_BYTES) as u64 || length > MAX_CONNECTOR_BYTES {
        return Err("The content header is invalid.".into());
    }
    let connector = read(HEADER_BYTES, length as usize)?;
    let json = decrypt(password, &connector).ok_or("The password does not unlock this content.")?;
    let sections = sections(&json)
        .filter(|sections| !sections.is_empty())
        .ok_or("The content description is damaged.")?;
    let mut salts = vec![connector[..SALT_BYTES].to_vec()];
    let mut start = HEADER_BYTES + length;
    'sections: for (end, payloads) in sections {
        for offset in std::iter::once(0).chain(payloads) {
            if salts.len() == MAX_ENTRIES {
                break 'sections;
            }
            salts.push(read(start + offset, SALT_BYTES)?);
        }
        start = start.saturating_add(end);
    }
    let mut grant = (salts.len() as u16).to_le_bytes().to_vec();
    for salt in salts {
        grant.extend_from_slice(&salt);
        grant.extend_from_slice(&key(password, &salt));
    }
    Ok(grant)
}

fn key(password: &str, salt: &[u8]) -> [u8; KEY_BYTES] {
    pbkdf2::pbkdf2_hmac_array::<sha1::Sha1, KEY_BYTES>(password.as_bytes(), salt, ITERATIONS)
}

/// `[salt][iv][AES-256-CBC]`; `None` if the password is wrong.
fn decrypt(password: &str, blob: &[u8]) -> Option<Vec<u8>> {
    let (salt, rest) = blob.split_at_checked(SALT_BYTES)?;
    let (iv, sealed) = rest.split_at_checked(IV_BYTES)?;
    let cipher = cbc::Decryptor::<aes::Aes256>::new_from_slices(&key(password, salt), iv).ok()?;
    cipher.decrypt_padded_vec_mut::<Pkcs7>(sealed).ok()
}

/// Length of every section, and where in it further salts are.
fn sections(json: &[u8]) -> Option<Vec<(u64, Vec<u64>)>> {
    // C# stops reading after the first value.
    let mut values = serde_json::Deserializer::from_slice(json).into_iter::<Value>();
    let root = values.next()?.ok()?;
    let root = root.get("Value").filter(|v| v.is_object()).unwrap_or(&root);
    let number = |value: &Value, name: &str| value.get(name)?.as_u64().filter(|n| *n > 0);
    let sections = root.get("BasisBundleGenerated")?.as_array()?.iter();
    sections
        .map(|section| {
            let end = number(section, "EndByte")?;
            let payloads = section.get("GraphicsStatePayloads");
            let payloads = payloads.and_then(Value::as_array).into_iter().flatten();
            let offsets = payloads.filter_map(|payload| {
                number(payload, "Length")?;
                number(payload, "Offset").filter(|offset| *offset < end)
            });
            Some((end, offsets.collect()))
        })
        .collect()
}

fn read(agent: &ureq::Agent, url: &str, start: u64, length: usize) -> Result<Vec<u8>, String> {
    const SHORT: &str = "The content file is shorter than its description.";
    let range = format!("bytes={start}-{}", start + length as u64 - 1);
    let response = match agent.get(url).set("Range", &range).call() {
        Ok(response) => response,
        Err(ureq::Error::Status(status, _)) => {
            return Err(format!("The content host answered {status}."));
        }
        Err(e) => return Err(e.to_string()),
    };
    // 200 means the host ignores ranges and sends everything.
    let skip = match response.status() {
        206 => 0,
        200 => start,
        status => return Err(format!("The content host answered {status}.")),
    };
    if skip > MAX_SKIP_BYTES {
        return Err("The content host does not support partial downloads.".into());
    }
    let mut body = response.into_reader();
    let skipped = std::io::copy(&mut body.by_ref().take(skip), &mut std::io::sink());
    if skipped.map_err(|e| e.to_string())? < skip {
        return Err(SHORT.into());
    }
    let mut data = Vec::new();
    let taken = body.take(length as u64).read_to_end(&mut data);
    if taken.map_err(|e| e.to_string())? < length {
        return Err(SHORT.into());
    }
    Ok(data)
}

#[cfg(test)]
mod tests {
    use super::*;
    use aes::cipher::BlockEncryptMut;
    use std::io::Write;
    use std::net::TcpListener;

    fn seal(password: &str, salt: [u8; 16], data: &[u8]) -> Vec<u8> {
        let iv = [9; 16];
        let cipher =
            cbc::Encryptor::<aes::Aes256>::new_from_slices(&key(password, &salt), &iv).unwrap();
        let sealed = cipher.encrypt_padded_vec_mut::<Pkcs7>(data);
        [&salt[..], &iv, &sealed].concat()
    }

    fn file() -> Vec<u8> {
        let json = br#"{"Value":{"BasisBundleGenerated":[
            {"EndByte":100,"GraphicsStatePayloads":[{"Length":5,"Offset":50},{"Length":5,"Offset":100}]},
            {"EndByte":40}]}}"#;
        let connector = seal("pw", [1; 16], json);
        let mut first = vec![0; 100];
        first[..16].fill(2);
        first[50..66].fill(3);
        let mut second = vec![0; 40];
        second[..16].fill(4);
        let length = (connector.len() as u64).to_le_bytes();
        [&length[..], &connector, &first, &second].concat()
    }

    /// A web server for one file, with or without support for ranges.
    fn serve(file: Vec<u8>, ranges: bool) -> String {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}/a.bee", listener.local_addr().unwrap());
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                let mut stream = stream.unwrap();
                let (mut request, mut byte) = (Vec::new(), [0]);
                while !request.ends_with(b"\r\n\r\n") {
                    stream.read_exact(&mut byte).unwrap();
                    request.push(byte[0]);
                }
                let request = String::from_utf8(request).unwrap();
                let range = request.split_once("bytes=").unwrap().1;
                let (start, end) = range.lines().next().unwrap().split_once('-').unwrap();
                let (start, end): (usize, usize) = (start.parse().unwrap(), end.parse().unwrap());
                let (status, body) = if ranges {
                    (
                        "206 Partial Content",
                        &file[start.min(file.len())..file.len().min(end + 1)],
                    )
                } else {
                    ("200 OK", &file[..])
                };
                let length = body.len();
                let head = format!(
                    "HTTP/1.1 {status}\r\nContent-Length: {length}\r\nConnection: close\r\n\r\n"
                );
                let _ = stream.write_all(&[head.as_bytes(), body].concat());
            }
        });
        url
    }

    #[test]
    fn every_salt_in_a_file_gets_its_key() {
        for ranges in [true, false] {
            let grant = derive(&serve(file(), ranges), "pw").unwrap();
            assert!(crate::server::keys::ledger::is_grant(&grant));
            let salts: Vec<u8> = grant[2..].chunks(48).map(|entry| entry[0]).collect();
            assert_eq!(salts, [1, 2, 3, 4]);
            assert_eq!(grant[2 + 48 + 16..2 + 96], key("pw", &[2; 16]));
        }
    }

    #[test]
    fn what_cannot_be_read_is_explained() {
        let url = serve(file(), true);
        let wrong = derive(&url, "nope").unwrap_err();
        assert_eq!(wrong, "The password does not unlock this content.");
        let short = derive(&serve(file()[..150].to_vec(), true), "pw").unwrap_err();
        assert_eq!(short, "The content file is shorter than its description.");
        assert!(derive("file:///a", "pw")
            .unwrap_err()
            .contains("http or https"));
        let empty = derive(&serve(vec![0; 50], true), "pw").unwrap_err();
        assert_eq!(empty, "The content header is invalid.");
    }

    #[test]
    fn keys_match_rfc_6070() {
        // PBKDF2-HMAC-SHA1 of "password" and "salt" with 4096 iterations begins 4b007901b765489a.
        let known: [u8; 20] =
            pbkdf2::pbkdf2_hmac_array::<sha1::Sha1, 20>(b"password", b"salt", 4096);
        assert_eq!(known[..8], [0x4b, 0x00, 0x79, 0x01, 0xb7, 0x65, 0x48, 0x9a]);
    }

    #[test]
    fn the_same_file_is_prepared_once_at_a_time() {
        let mut maker = KeyMaker::default();
        let url = serve(file(), true);
        maker.prepare([1; 16], &url, "pw");
        maker.prepare([1; 16], &url, "pw");
        let prepared = loop {
            if let Some(prepared) = maker.finished() {
                break prepared;
            }
            std::thread::sleep(Duration::from_millis(5));
        };
        assert!(prepared.grant.is_ok());
        std::thread::sleep(Duration::from_millis(100));
        assert!(maker.finished().is_none());
        assert!(maker.preparing.is_empty());
    }
}
