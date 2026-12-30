//! Port of C# `BasisRestApiHandler` and `BasisRestApiRoutes`: the authenticated REST API on its
//! own port. It is off unless `ApiEnabled` is set and `ApiKey` is not empty.

use crate::http::{self, Request, Response};
use crate::{Players, WorldCommand, WorldCommands, Worlds};
use serde_json::{json, Map, Value};
use sha2::{Digest, Sha256};
use std::net::TcpListener;

const MAX_MESSAGE_UNITS: usize = 512;

pub struct Control {
    pub players: Players,
    pub worlds: Worlds,
    pub commands: WorldCommands,
}

/// An error means the port could not be opened; C# does not start the server then either.
pub fn start(host: &str, port: u16, key: &str, control: Control) -> std::io::Result<()> {
    let listener = TcpListener::bind((host, port)).map_err(|e| {
        std::io::Error::other(format!(
            "The REST API could not listen on {host}:{port}: {e}"
        ))
    })?;
    basis_logging::info!("REST API started at http://{host}:{port}/api/");
    let key: [u8; 32] = Sha256::digest(key.as_bytes()).into();
    std::thread::spawn(move || {
        http::serve(listener, move |request| respond(&key, &control, request))
    });
    Ok(())
}

fn respond(key: &[u8; 32], control: &Control, request: &Request) -> Response {
    if !is_authorized(key, request.header("authorization")) {
        return Response::empty(401).with("WWW-Authenticate", "Bearer realm=\"basis-server\"");
    }
    let segments: Vec<&str> = request.path.split('/').filter(|s| !s.is_empty()).collect();
    match segments.as_slice() {
        ["api", rest @ ..] if !rest.is_empty() => {
            dispatch(control, request, rest).unwrap_or_else(|refusal| refusal)
        }
        _ => Response::empty(404),
    }
}

/// Compares hashes without stopping at the first difference, so timing reveals nothing.
fn is_authorized(key: &[u8; 32], header: Option<&str>) -> bool {
    const SCHEME: &str = "Bearer ";
    let Some(token) = header
        .filter(|h| {
            h.get(..SCHEME.len())
                .is_some_and(|s| s.eq_ignore_ascii_case(SCHEME))
        })
        .map(|h| &h[SCHEME.len()..])
    else {
        return false;
    };
    let token: [u8; 32] = Sha256::digest(token.as_bytes()).into();
    key.iter().zip(token).fold(0, |diff, (a, b)| diff | (a ^ b)) == 0
}

fn dispatch(control: &Control, request: &Request, path: &[&str]) -> Result<Response, Response> {
    let method = request.method.to_ascii_uppercase();
    let id = path.get(1).copied().unwrap_or_default();
    match (path[0], id, method.as_str()) {
        ("announce", _, "POST") => announce(control, request, id),
        ("announce", ..) => Err(not_allowed("POST")),
        ("players", _, "GET") => Ok(list_players(control)),
        ("players", ..) => Err(not_allowed("GET")),
        ("worlds", "switch", "POST") => switch_world(control, request),
        ("worlds", "switch", _) => Err(not_allowed("POST")),
        ("worlds", _, "GET") => Ok(list_worlds(control)),
        ("worlds", _, "POST") => load_world(control, request),
        ("worlds", "", "DELETE") => Ok(clear_worlds(control)),
        ("worlds", _, "DELETE") => unload_world(control, id),
        ("worlds", ..) => Err(not_allowed("GET, POST, DELETE")),
        _ => Err(not_found("not found")),
    }
}

fn announce(control: &Control, request: &Request, uuid: &str) -> Result<Response, Response> {
    let body = read_body(request)?;
    let message = text(&body, "message")?.ok_or_else(|| bad("missing message"))?;
    if message.is_empty() {
        return Err(bad("message is empty"));
    }
    limit(&message, "message")?;
    let target = (!uuid.is_empty()).then(|| uuid.to_string());
    if target.is_some() && !lock(&control.players).iter().any(|p| p.uuid == uuid) {
        return Err(not_found("player not found"));
    }
    lock(&control.commands).push(WorldCommand::Announce { target, message });
    Ok(ok(json!({"ok": true})))
}

fn list_players(control: &Control) -> Response {
    let players: Vec<Value> = lock(&control.players)
        .iter()
        .map(|p| {
            json!({
                "netId": p.net_id, "uuid": p.uuid, "displayName": p.display_name,
                "platform": p.platform, "position": p.position,
            })
        })
        .collect();
    ok(json!({ "players": players }))
}

fn list_worlds(control: &Control) -> Response {
    let worlds: Vec<Value> = lock(&control.worlds)
        .iter()
        .map(|w| {
            json!({
                "netId": w.net_id, "url": w.url, "persistent": w.persistent,
                "adminLocked": w.admin_locked, "strategy": w.strategy,
            })
        })
        .collect();
    ok(json!({ "worlds": worlds }))
}

fn load_world(control: &Control, request: &Request) -> Result<Response, Response> {
    let body = read_body(request)?;
    let (url, password) = url_and_password(&body)?;
    let strategy = match body.get("strategy") {
        Some(Value::String(name)) => match name.as_str() {
            "immediate" => 0,
            "synchronized" => 2,
            "predownload" => 3,
            _ => return Err(bad("unknown strategy")),
        },
        Some(Value::Number(number)) => match number.as_u64() {
            Some(value @ (0 | 2 | 3)) => value as u8,
            Some(0..=255) => return Err(bad("unknown strategy")),
            _ => 0,
        },
        _ => 0,
    };
    let net_id = new_net_id();
    lock(&control.commands).push(WorldCommand::Load {
        net_id: net_id.clone(),
        url,
        password,
        persistent: body.get("persistent") == Some(&Value::Bool(true)),
        strategy,
    });
    Ok(ok(json!({"ok": true, "netId": net_id})))
}

fn unload_world(control: &Control, net_id: &str) -> Result<Response, Response> {
    if !lock(&control.worlds).iter().any(|w| w.net_id == net_id) {
        return Err(not_found("world not found"));
    }
    lock(&control.commands).push(WorldCommand::Unload {
        net_id: net_id.to_string(),
    });
    Ok(ok(json!({"ok": true})))
}

fn clear_worlds(control: &Control) -> Response {
    let unloaded = lock(&control.worlds).len();
    lock(&control.commands).push(WorldCommand::Clear);
    ok(json!({"ok": true, "unloaded": unloaded}))
}

fn switch_world(control: &Control, request: &Request) -> Result<Response, Response> {
    let body = read_body(request)?;
    let (url, password) = url_and_password(&body)?;
    let announce = text(&body, "announceMessage")?.unwrap_or_default();
    limit(&announce, "announceMessage")?;
    let delay_seconds = match body.get("delay") {
        None | Some(Value::Null) => 0,
        Some(value) => value
            .as_u64()
            .filter(|seconds| *seconds <= 300)
            .ok_or_else(|| bad("delay must be an integer 0\u{2013}300 (seconds)"))?
            as u32,
    };
    let net_id = new_net_id();
    lock(&control.commands).push(WorldCommand::Switch {
        net_id: net_id.clone(),
        url,
        password,
        persistent: body.get("persistent") == Some(&Value::Bool(true)),
        announce,
        delay_seconds,
    });
    Ok(ok(json!({"ok": true, "netId": net_id})))
}

fn lock<T>(shared: &std::sync::Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    shared.lock().unwrap_or_else(|e| e.into_inner())
}

/// C# `Guid.NewGuid().ToString("N")`.
fn new_net_id() -> String {
    format!("{:032x}", rand::random::<u128>())
}

fn read_body(request: &Request) -> Result<Map<String, Value>, Response> {
    let bytes = request
        .body
        .as_ref()
        .ok_or_else(|| error(413, "payload too large"))?;
    let body = String::from_utf8_lossy(bytes);
    if body.trim().is_empty() {
        return Ok(Map::new());
    }
    match serde_json::from_str(&body) {
        Ok(Value::Object(object)) => Ok(object),
        // C# throws when it looks up a property of anything else.
        Ok(_) => Err(error(500, "internal server error")),
        Err(_) => Err(bad("invalid JSON body")),
    }
}

/// `None` when the field is absent; anything but a string is refused.
fn text(body: &Map<String, Value>, field: &str) -> Result<Option<String>, Response> {
    match body.get(field) {
        None => Ok(None),
        Some(Value::String(value)) => Ok(Some(value.clone())),
        Some(_) => Err(bad(&format!("{field} must be a string"))),
    }
}

fn limit(value: &str, field: &str) -> Result<(), Response> {
    if value.encode_utf16().count() > MAX_MESSAGE_UNITS {
        return Err(bad(&format!(
            "{field} exceeds {MAX_MESSAGE_UNITS} characters"
        )));
    }
    Ok(())
}

fn url_and_password(body: &Map<String, Value>) -> Result<(String, String), Response> {
    let raw = text(body, "url")?.ok_or_else(|| bad("missing url"))?;
    let (url, embedded) = split_fragment(raw.trim());
    let password = text(body, "password")?.or(embedded).unwrap_or_default();
    if url.is_empty() {
        return Err(bad("url must not be empty"));
    }
    let https = url
        .get(..8)
        .is_some_and(|scheme| scheme.eq_ignore_ascii_case("https://"));
    if !https || url.len() == 8 {
        return Err(bad("url must use https://"));
    }
    if password.is_empty() {
        return Err(bad(
            "password required (provide password field or embed in url as #fragment)",
        ));
    }
    Ok((url, password))
}

/// Splits `url#password`; the password may be Base64.
fn split_fragment(raw: &str) -> (String, Option<String>) {
    let (at, skip) = match (raw.find('#'), raw.find("%23")) {
        (Some(at), _) => (at, 1),
        (None, Some(at)) => (at, 3),
        (None, None) => return (raw.to_string(), None),
    };
    let fragment = &raw[at + skip..];
    let password = (!fragment.is_empty()).then(|| {
        base64_decode(fragment).map_or_else(
            || fragment.to_string(),
            |bytes| String::from_utf8_lossy(&bytes).into_owned(),
        )
    });
    (raw[..at].to_string(), password)
}

/// Standard Base64 with its padding, as C# `Convert.FromBase64String` takes it.
pub fn base64_decode(input: &str) -> Option<Vec<u8>> {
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

fn ok(body: Value) -> Response {
    Response::json(200, body.to_string())
}

fn error(status: u16, message: &str) -> Response {
    Response::json(status, json!({ "error": message }).to_string())
}

fn bad(message: &str) -> Response {
    error(400, message)
}

fn not_found(message: &str) -> Response {
    error(404, message)
}

fn not_allowed(allow: &'static str) -> Response {
    Response::empty(405).with("Allow", allow)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_the_exact_bearer_token_is_accepted() {
        let key: [u8; 32] = Sha256::digest(b"secret").into();
        for header in [
            None,
            Some(""),
            Some("secret"),
            Some("Bearer"),
            Some("Bearer "),
            Some("Bearer secre"),
            Some("Bearer secret "),
            Some("Basic secret"),
        ] {
            assert!(!is_authorized(&key, header), "{header:?}");
        }
        assert!(is_authorized(&key, Some("Bearer secret")));
        assert!(is_authorized(&key, Some("bearer secret")));
    }

    #[test]
    fn passwords_come_from_the_fragment_as_text_or_base64() {
        let split = |raw| split_fragment(raw).1;
        assert_eq!(split("https://a/w#aGVsbG8="), Some("hello".into()));
        assert_eq!(split("https://a/w%23not base64"), Some("not base64".into()));
        assert_eq!(split("https://a/w#"), None);
        assert_eq!(split("https://a/w"), None);
    }

    #[test]
    fn values_are_read_from_the_named_field_only() {
        // The previous text search found "password" inside another value.
        let body: Map<String, Value> =
            serde_json::from_str(r#"{"url":"https://a/\"password\":\"x","note":1}"#).unwrap();
        assert!(url_and_password(&body).is_err());
    }
}
