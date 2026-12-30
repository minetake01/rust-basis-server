use basis_wire::wire::{Reader, WireError, WireResult, Writer};
use ed25519_dalek::VerifyingKey;

pub const PROTOCOL_VERSION: u16 = 59;
/// C# `OldestClientVersion`: 57 and older still put unlock passwords in records.
pub const OLDEST_CLIENT_VERSION: u16 = 58;
pub const SERVER_INFO_QUERY_MAGIC: u32 = 0xBA51_5101;
pub const SERVER_INFO_RESPONSE_MAGIC: u32 = 0xBA51_5102;
pub const SERVER_INFO_PROTOCOL_VERSION: u16 = 1;
pub const SERVER_INFO_MIN_REQUEST_BYTES: usize = 384;
pub const SERVER_INFO_NAME_MAX: usize = 64;
pub const SERVER_INFO_MOTD_MAX: usize = 256;
pub const MAX_PEER_ID_SMALL: u16 = 255;

pub const AUTH_IDENTITY_CHANNEL: u8 = 0;
pub const METADATA_CHANNEL: u8 = 1;
pub const DISCONNECTION_CHANNEL: u8 = 2;
pub const VOICE_CHANNEL: u8 = 3;
pub const ANNOUNCE_VOICE_CHANNEL: u8 = 4;
pub const AUDIO_RECIPIENTS_CHANNEL: u8 = 5;
pub const GET_CURRENT_OWNER_CHANNEL: u8 = 19;
pub const CHANGE_CURRENT_OWNER_CHANNEL: u8 = 20;
pub const REMOVE_CURRENT_OWNER_CHANNEL: u8 = 21;
pub const AUDIO_RECIPIENTS_LARGE_CHANNEL: u8 = 39;
pub const AUDIO_RECIPIENTS_INVERTED_CHANNEL: u8 = 49;
pub const AUDIO_RECIPIENTS_INVERTED_LARGE_CHANNEL: u8 = 50;
pub const AUDIO_RECIPIENTS_BITFIELD_CHANNEL: u8 = 51;
pub const PLAYER_AVATAR_VERY_LOW_CHANNEL: u8 = 6;
pub const PLAYER_AVATAR_VERY_LOW_ADDITIONAL_CHANNEL: u8 = 7;
pub const PLAYER_AVATAR_LOW_CHANNEL: u8 = 8;
pub const PLAYER_AVATAR_LOW_ADDITIONAL_CHANNEL: u8 = 9;
pub const PLAYER_AVATAR_MEDIUM_CHANNEL: u8 = 10;
pub const PLAYER_AVATAR_MEDIUM_ADDITIONAL_CHANNEL: u8 = 11;
pub const PLAYER_AVATAR_HIGH_CHANNEL: u8 = 12;
pub const PLAYER_AVATAR_HIGH_ADDITIONAL_CHANNEL: u8 = 13;
pub const AVATAR_CHANGE_CHANNEL: u8 = 14;
pub const AVATAR_CHANGE_KIND_FULL: u8 = 0;
pub const AVATAR_CHANGE_KIND_BODY_FIT: u8 = 1;
pub const AVATAR_CHANNEL: u8 = 15;
pub const NET_ID_ASSIGN_CHANNEL: u8 = 22;
pub const NET_ID_ASSIGNS_CHANNEL: u8 = 23;
pub const SERVER_BOUND_CHANNEL: u8 = 31;
pub const STORAGE_CHANNEL: u8 = 32;
pub const STATISTICS_CHANNEL: u8 = 35;
pub const EVENTS_CHANNEL: u8 = 38;
pub const SCENE_CHANNEL: u8 = 24;
pub const CONTENT_SHARE_CHANNEL: u8 = 29;
pub const CAMERA_STATE_CHANNEL: u8 = 36;
pub const CAMERA_POSITION_CHANNEL: u8 = 37;
pub const MODIFY_RESOURCE_CHANNEL: u8 = 55;
pub const DIRECT_SCENE_CHANNEL: u8 = 57;
pub const DIRECT_AVATAR_CHANNEL: u8 = 59;
pub const ADMIN_CHANNEL: u8 = 34;
pub const SERVER_LIBRARY_CHANNEL: u8 = 53;
pub const ADMIN_MESSAGE_PLAYER: u8 = 3;
pub const ADMIN_MESSAGE_ALL: u8 = 4;

pub const LOAD_RESOURCE_CHANNEL: u8 = 25;
pub const UNLOAD_RESOURCE_CHANNEL: u8 = 26;
pub const PRELOAD_READY_CHANNEL: u8 = 27;
pub const SPAWN_PRELOADED_CHANNEL: u8 = 28;
pub const CREATE_REMOTE_PLAYER_CHANNEL: u8 = 16;
pub const CREATE_REMOTE_PLAYERS_FOR_NEW_PEER_CHANNEL: u8 = 17;
pub const CHAT_CHANNEL: u8 = 18;
pub const DELTA_AVATAR_CHANNEL: u8 = 30;
pub const LARGE_AVATAR_VERY_LOW_CHANNEL: u8 = 41;
pub const LARGE_AVATAR_LOW_CHANNEL: u8 = 43;
pub const LARGE_AVATAR_MEDIUM_CHANNEL: u8 = 45;
pub const LARGE_AVATAR_HIGH_CHANNEL: u8 = 47;
pub const LARGE_AVATAR_HIGH_ADDITIONAL_CHANNEL: u8 = 48;
pub const VOICE_LARGE_CHANNEL: u8 = 40;
pub const COMPRESSED_AVATAR_BUNDLE_CHANNEL: u8 = 52;
pub const REGISTRY_CONTROL_CHANNEL: u8 = 60;
pub const PLUGIN_RELIABLE_CHANNEL: u8 = 61;
pub const PLUGIN_UNRELIABLE_CHANNEL: u8 = 63;

/// Frames of the delta channel that are not deltas.
pub const DELTA_CONTROL: u8 = 0x80;
pub const DELTA_KEYFRAME_REQUEST: u8 = 0x80;
pub const DELTA_UPLINK_KEYFRAME_REQUEST: u8 = 0xC0;

pub const REGISTRY_SUB_SUPPLY: u8 = 0;
pub const REGISTRY_SUB_SUBSCRIBE: u8 = 1;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum AvatarQuality {
    VeryLow = 0,
    Low = 1,
    Medium = 2,
    High = 3,
}

impl AvatarQuality {
    pub fn from_u8(v: u8) -> Option<Self> {
        match v {
            0 => Some(Self::VeryLow),
            1 => Some(Self::Low),
            2 => Some(Self::Medium),
            3 => Some(Self::High),
            _ => None,
        }
    }

    pub fn payload_size(self) -> usize {
        match self {
            Self::VeryLow => 74,
            Self::Low => 83,
            Self::Medium => 97,
            Self::High => 159,
        }
    }
}

#[derive(Debug, Clone, Default)]
pub struct ClientMetadata {
    pub uuid: String,
    pub display_name: String,
    pub platform: String,
}

/// What C# writes in place of missing metadata.
const UNSET: &str = "Failure";

impl ClientMetadata {
    fn read(r: &mut Reader<'_>) -> WireResult<Self> {
        Ok(Self {
            uuid: read_compact_id(r)?,
            display_name: r.get_string()?,
            platform: read_platform(r)?,
        })
    }

    pub fn write(&self, w: &mut Writer) {
        let or_unset = |text: &str| if text.is_empty() { UNSET } else { text }.to_string();
        write_compact_id(w, &or_unset(&self.uuid));
        w.put_string(&or_unset(&self.display_name));
        let platform = or_unset(&self.platform);
        match KNOWN_PLATFORMS.iter().position(|known| *known == platform) {
            Some(index) => w.put_u8(index as u8 + 1),
            None => {
                w.put_u8(0);
                w.put_string(&platform);
            }
        }
    }

    /// C# `ResolveUnauthenticatedUuid`: true if the client did not name itself.
    pub fn is_anonymous(&self) -> bool {
        self.uuid.is_empty() || self.uuid == UNSET
    }

    /// C# `BasisHeadlessConnectionPolicyManager.IsHeadlessPlatform`.
    pub fn is_headless(&self) -> bool {
        ["Headless", "WindowsServer", "LinuxServer", "OSXServer"]
            .iter()
            .any(|name| name.eq_ignore_ascii_case(&self.platform))
    }
}

/// A full-quality pose and what avatar scripts attached to it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Pose {
    pub payload: Vec<u8>,
    /// `[count][linked avatar][entries]`, or empty.
    pub additional: Vec<u8>,
}

impl Pose {
    /// `with_additional` comes from the channel or delta header the pose arrived with.
    pub fn read(r: &mut Reader<'_>, with_additional: bool) -> WireResult<Self> {
        let payload = r.get_bytes(AvatarQuality::High.payload_size())?.to_vec();
        let additional = if with_additional {
            Self::read_additional(r)?
        } else {
            Vec::new()
        };
        Ok(Self {
            payload,
            additional,
        })
    }

    pub fn read_additional(r: &mut Reader<'_>) -> WireResult<Vec<u8>> {
        let start = r.position();
        let count = r.get_u8()?;
        if count == 0 {
            return Ok(Vec::new());
        }
        let _linked = r.get_u8()?;
        for _ in 0..count {
            let size = r.get_u8()?;
            let _index = r.get_u8()?;
            r.get_bytes(usize::from(size))?;
        }
        Ok(r.raw()[start..r.position()].to_vec())
    }
}

/// C# `BasisNetworkApplication.TryRead`: company and product name.
pub fn read_application(r: &mut Reader<'_>) -> WireResult<(String, String)> {
    match r.get_u8()? {
        0 => Ok((r.get_string()?, r.get_string()?)),
        1 => Ok(("Basis Unity".into(), "Basis Unity".into())),
        other => Err(WireError(format!("unknown company tag {other}"))),
    }
}

/// What a client says about itself after the password.
#[derive(Debug, Clone)]
pub struct Login {
    /// Needed to prove an identity.
    pub client_public: Option<[u8; 32]>,
    pub payload_hash: [u8; 32],
    pub metadata: ClientMetadata,
    /// C# `ClientAvatarChangeMessage`.
    pub avatar_change: Vec<u8>,
    pub pose: Pose,
    /// C# `BasisNetworkVersion.ClientCapabilities`.
    pub capabilities: u8,
}

impl Login {
    /// The error is the reason C# gives the client. Without `identity` its key does not matter.
    pub fn read(r: &mut Reader<'_>, identity: bool) -> Result<Self, &'static str> {
        let payload_hash = basis_crypto::hash_connection_payload(&r.raw()[r.position()..]);
        let key = r.get_bytes_with_length().ok();
        let client_public = key.and_then(|key| key.try_into().ok());
        if identity && client_public.is_none() {
            return Err("Invalid connection key.");
        }
        let unreadable = |_| "Connection could not be processed.";
        let metadata = ClientMetadata::read(r).map_err(unreadable)?;
        let (avatar_change, has_avatar) = read_avatar_change(r).map_err(unreadable)?;
        let invalid = "Invalid ReadyMessage received.";
        // Clients only ever send the full quality.
        if r.get_u8() != Ok(AvatarQuality::High as u8) || !has_avatar {
            return Err(invalid);
        }
        let pose = Pose::read(r, true).map_err(|_| invalid)?;
        Ok(Self {
            client_public,
            payload_hash,
            metadata,
            avatar_change,
            pose,
            capabilities: r.get_u8().unwrap_or(0),
        })
    }
}

/// Bytes of a `ClientAvatarChangeMessage`, and whether it names an avatar. Its last six bytes are
/// the arm, leg and torso scale of a `ClientBodyFitMessage`.
pub fn read_avatar_change(r: &mut Reader<'_>) -> WireResult<(Vec<u8>, bool)> {
    let start = r.position();
    let _load_mode = r.get_u8()?;
    let avatar = r.get_bytes_with_length()?;
    let _index = r.get_u8()?;
    r.get_bytes(BODY_FIT_BYTES)?;
    Ok((r.raw()[start..r.position()].to_vec(), !avatar.is_empty()))
}

pub const BODY_FIT_BYTES: usize = 6;

pub fn read_compact_id(r: &mut Reader<'_>) -> WireResult<String> {
    let tag = r.get_u8()?;
    match tag {
        0 => r.get_string(),
        1 => {
            let format = r.get_u8()?;
            let raw = r.get_bytes(16)?;
            Ok(render_uuid(raw, format))
        }
        2 => Ok(r.get_u64()?.to_string()),
        3 => {
            let flags = r.get_u8()?;
            let len = r.get_u8()? as usize;
            let bytes = r.get_bytes(len)?;
            let mut s = String::with_capacity(len * 2);
            for b in bytes {
                if flags & 1 != 0 {
                    s.push_str(&format!("{b:02X}"));
                } else {
                    s.push_str(&format!("{b:02x}"));
                }
            }
            Ok(s)
        }
        4 => {
            let len = r.get_u8()? as usize;
            let body = r.get_bytes(len)?;
            Ok(format!("did:key:{}", String::from_utf8_lossy(body)))
        }
        other => Err(WireError(format!("unknown compact id tag {other}"))),
    }
}

fn render_uuid(bytes: &[u8], format: u8) -> String {
    if bytes.len() != 16 {
        return String::new();
    }
    let mut b = [0u8; 16];
    b.copy_from_slice(bytes);
    // .NET Guid.ToByteArray() stores the first three fields little-endian.
    let d1 = u32::from_le_bytes([b[0], b[1], b[2], b[3]]);
    let d2 = u16::from_le_bytes([b[4], b[5]]);
    let d3 = u16::from_le_bytes([b[6], b[7]]);
    let dashed = format!(
        "{d1:08x}-{d2:04x}-{d3:04x}-{:02x}{:02x}-{:02x}{:02x}{:02x}{:02x}{:02x}{:02x}",
        b[8], b[9], b[10], b[11], b[12], b[13], b[14], b[15]
    );
    match format {
        1 => dashed.to_uppercase(),
        2 => dashed.replace('-', ""),
        3 => dashed.replace('-', "").to_uppercase(),
        _ => dashed,
    }
}

/// C# `BasisCompactId.Write`: the shortest form that reads back as the same text.
pub fn write_compact_id(w: &mut Writer, value: &str) {
    let hex = |text: &str| {
        let upper = text.bytes().any(|c| c.is_ascii_uppercase());
        let lower = text.bytes().any(|c| c.is_ascii_lowercase());
        let digits = text.as_bytes();
        if text.is_empty() || !digits.len().is_multiple_of(2) || upper && lower {
            return None;
        }
        let digit = |c: u8| char::from(c).to_digit(16);
        let bytes: Option<Vec<u8>> = digits
            .chunks(2)
            .map(|pair| Some((digit(pair[0])? << 4 | digit(pair[1])?) as u8))
            .collect();
        Some((upper, bytes?))
    };
    let plain = value.replace('-', "");
    if let (32, Some((upper, bytes))) = (plain.len(), hex(&plain)) {
        let format = u8::from(upper) + if value.len() == 32 { 2 } else { 0 };
        // .NET stores the first three fields little-endian.
        let order = [3, 2, 1, 0, 5, 4, 7, 6, 8, 9, 10, 11, 12, 13, 14, 15];
        let guid = order.map(|index| bytes[index]);
        if render_uuid(&guid, format) == value {
            w.put_u8(1);
            w.put_u8(format);
            w.put_bytes(&guid);
            return;
        }
    }
    if let Ok(number) = value.parse::<u64>() {
        if number.to_string() == value {
            w.put_u8(2);
            w.put_u64(number);
            return;
        }
    }
    if let Some(body) = value.strip_prefix("did:key:") {
        if !body.is_empty() && body.len() <= 255 {
            w.put_u8(4);
            w.put_u8(body.len() as u8);
            w.put_bytes(body.as_bytes());
            return;
        }
    }
    if let Some((upper, bytes)) = hex(value).filter(|(_, bytes)| bytes.len() <= 255) {
        w.put_u8(3);
        w.put_bool(upper);
        w.put_u8(bytes.len() as u8);
        w.put_bytes(&bytes);
        return;
    }
    w.put_u8(0);
    w.put_string(value);
}

pub fn read_platform(r: &mut Reader<'_>) -> WireResult<String> {
    let id = r.get_u8()?;
    if id == 0 {
        return r.get_string();
    }
    let known = KNOWN_PLATFORMS.get((id - 1) as usize);
    Ok(known.copied().unwrap_or("").to_string())
}

const KNOWN_PLATFORMS: &[&str] = &[
    "WindowsPlayer",
    "WindowsEditor",
    "WindowsServer",
    "OSXPlayer",
    "OSXEditor",
    "OSXServer",
    "LinuxPlayer",
    "LinuxEditor",
    "LinuxServer",
    "Android",
    "IPhonePlayer",
    "VisionOS",
    "WebGLPlayer",
    "PS4",
    "PS5",
    "XboxOne",
    "GameCoreXboxOne",
    "GameCoreXboxSeries",
    "Switch",
    "tvOS",
    "WSAPlayerX86",
    "WSAPlayerX64",
    "WSAPlayerARM",
    "EmbeddedLinuxArm64",
    "EmbeddedLinuxArm32",
    "EmbeddedLinuxX64",
    "EmbeddedLinuxX86",
    "QNXArm32",
    "QNXArm64",
    "QNXX64",
    "QNXX86",
    "Stadia",
    "CloudRendering",
    "LinuxHeadlessSimulation",
    "Lumin",
    "Headless",
];

pub fn did_to_verifying_key(did: &str) -> Result<VerifyingKey, String> {
    let body = did
        .strip_prefix("did:key:")
        .ok_or_else(|| format!("not a did:key: {did}"))?;
    let body = body
        .strip_prefix('z')
        .ok_or_else(|| "did:key is not base58btc (missing z)".to_string())?;
    let decoded = bs58::decode(body)
        .into_vec()
        .map_err(|e| format!("base58 decode failed: {e}"))?;
    // did:key ed25519 multicodec is 0xed 0x01.
    if decoded.len() != 34 || decoded[0] != 0xed || decoded[1] != 0x01 {
        return Err(format!(
            "unsupported did:key multicodec (len={})",
            decoded.len()
        ));
    }
    let mut key = [0u8; 32];
    key.copy_from_slice(&decoded[2..]);
    VerifyingKey::from_bytes(&key).map_err(|e| format!("invalid ed25519 key: {e}"))
}

pub fn build_challenge_v2(nonce: &[u8], server_public: &[u8; 32], server_uuid: &str) -> Vec<u8> {
    let mut w = Writer::new();
    w.put_bytes_with_length(nonce);
    w.put_bytes_with_length(server_public);
    w.put_bytes_with_length(server_uuid.as_bytes());
    w.into_vec()
}

pub fn parse_auth_response(data: &[u8]) -> WireResult<(Vec<u8>, String)> {
    let mut r = Reader::new(data);
    let sig = r.get_bytes_with_length()?.to_vec();
    let frag = r.get_bytes_with_length()?;
    let frag = String::from_utf8_lossy(frag).into_owned();
    Ok((sig, frag))
}

/// C# `ServerMetaDataMessage`. Zero counts as unset for the first four numbers.
pub struct ServerMetadata<'a> {
    pub client: &'a ClientMetadata,
    pub sync_interval: i32,
    pub base_multiplier: i32,
    pub increase_rate: f32,
    pub slowest_send_rate: f32,
    pub peer_limit: i32,
    pub permissions: Vec<u8>,
    pub extra_permissions: Vec<String>,
    pub uplink_delta: bool,
    pub image_egress_mbps: i32,
    pub image_pickup_range: f32,
    pub server_uuid: &'a str,
}

impl ServerMetadata<'_> {
    pub fn build(&self) -> Vec<u8> {
        let or = |value: f32, fallback: f32| if value == 0.0 { fallback } else { value };
        let mut w = Writer::with_capacity(256);
        self.client.write(&mut w);
        w.put_i32(if self.sync_interval == 0 {
            50
        } else {
            self.sync_interval
        });
        w.put_i32(if self.base_multiplier == 0 {
            1
        } else {
            self.base_multiplier
        });
        w.put_f32(or(self.increase_rate, 0.005));
        w.put_f32(or(self.slowest_send_rate, 2.55));
        w.put_i32(self.peer_limit);
        w.put_bytes_with_length(&self.permissions);
        w.put_u16(self.extra_permissions.len() as u16);
        if !self.extra_permissions.is_empty() {
            let packed = crate::permission_compression::compress(&self.extra_permissions);
            w.put_bytes_with_length(&packed);
        }
        w.put_bool(self.uplink_delta);
        w.put_i32(self.image_egress_mbps);
        w.put_f32(self.image_pickup_range);
        write_compact_id(&mut w, self.server_uuid);
        w.into_vec()
    }
}

/// C# `BasisMessageCatalog`: the messages of every server, as `(channel, name)`.
const CORE_MESSAGES: &[(u8, &str)] = &[
    (0, "basis.core.auth.identity"),
    (1, "basis.core.metadata"),
    (2, "basis.core.disconnection"),
    (3, "basis.core.voice"),
    (4, "basis.core.voice.announce"),
    (5, "basis.core.voice.recipients"),
    (6, "basis.core.avatar.verylow"),
    (7, "basis.core.avatar.verylow.additional"),
    (8, "basis.core.avatar.low"),
    (9, "basis.core.avatar.low.additional"),
    (10, "basis.core.avatar.medium"),
    (11, "basis.core.avatar.medium.additional"),
    (12, "basis.core.avatar.high"),
    (13, "basis.core.avatar.high.additional"),
    (14, "basis.core.avatar.change"),
    (15, "basis.core.avatar.data"),
    (16, "basis.core.player.create"),
    (17, "basis.core.player.create.bulk"),
    (18, "basis.core.chat"),
    (19, "basis.core.ownership.get"),
    (20, "basis.core.ownership.change"),
    (21, "basis.core.ownership.remove"),
    (22, "basis.core.netid.assign"),
    (23, "basis.core.netid.assigns"),
    (24, "basis.core.scene.data"),
    (25, "basis.core.resource.load"),
    (26, "basis.core.resource.unload"),
    (27, "basis.core.resource.preloadready"),
    (28, "basis.core.resource.spawnpreloaded"),
    (29, "basis.core.contentshare"),
    (30, "basis.core.avatar.delta"),
    (31, "basis.core.serverbound"),
    (32, "basis.core.storage"),
    (34, "basis.core.admin"),
    (35, "basis.core.statistics"),
    (36, "basis.core.camera.pip.state"),
    (37, "basis.core.camera.pip.position"),
    (38, "basis.core.events"),
    (39, "basis.core.voice.recipients.large"),
    (40, "basis.core.voice.large"),
    (41, "basis.core.avatar.verylow.large"),
    (42, "basis.core.avatar.verylow.additional.large"),
    (43, "basis.core.avatar.low.large"),
    (44, "basis.core.avatar.low.additional.large"),
    (45, "basis.core.avatar.medium.large"),
    (46, "basis.core.avatar.medium.additional.large"),
    (47, "basis.core.avatar.high.large"),
    (48, "basis.core.avatar.high.additional.large"),
    (49, "basis.core.voice.recipients.inverted"),
    (50, "basis.core.voice.recipients.inverted.large"),
    (51, "basis.core.voice.recipients.bitfield"),
    (52, "basis.core.avatar.bundle.compressed"),
    (53, "basis.core.library"),
    (54, "basis.core.p2p"),
    (55, "basis.core.resource.modify"),
    (56, "basis.core.scene.direct"),
    (57, "basis.core.scene.direct.server"),
    (58, "basis.core.avatar.direct"),
    (59, "basis.core.avatar.direct.server"),
    (60, "basis.core.registry.control"),
];

/// C# `BasisMessageSupply`: tells the client which messages the server knows, and which ids its
/// plugin messages `(id, channel, name)` have.
pub fn build_registry_supply(plugins: &[(u16, u8, &str)]) -> Vec<u8> {
    let mut w = Writer::new();
    w.put_u8(REGISTRY_SUB_SUPPLY);
    w.put_u16((CORE_MESSAGES.len() + plugins.len()) as u16);
    let mut put = |id: u16, channel: u8, multiplexed: bool, name: &str| {
        w.put_u16(id);
        w.put_u8(1); // version
        w.put_u8(channel);
        w.put_bool(multiplexed);
        w.put_string(name);
    };
    for (channel, name) in CORE_MESSAGES {
        put(u16::from(*channel), *channel, false, name);
    }
    for (id, channel, name) in plugins {
        put(*id, *channel, true, name);
    }
    w.into_vec()
}

/// C# `BasisMessageSubscribe`; unreadable means none.
pub fn parse_subscription(r: &mut Reader<'_>) -> Vec<u16> {
    let count = r.get_u16().unwrap_or(0);
    if usize::from(count) * 2 > r.remaining() {
        return Vec::new();
    }
    (0..count).filter_map(|_| r.get_u16().ok()).collect()
}

pub fn build_ready_batch(records: &[(u16, Vec<u8>)]) -> Vec<u8> {
    use flate2::write::DeflateEncoder;
    use flate2::Compression;
    use std::io::Write;

    let mut payload = Writer::new();
    for (id, ready) in records {
        payload.put_u16(*id);
        payload.put_bytes(ready);
    }
    let payload = payload.into_vec();
    let mut framed = payload;
    let mut compressed = false;
    if framed.len() >= 256 {
        let mut encoder = DeflateEncoder::new(Vec::new(), Compression::default());
        if encoder.write_all(&framed).is_ok() {
            if let Ok(candidate) = encoder.finish() {
                if candidate.len() < framed.len() {
                    framed = candidate;
                    compressed = true;
                }
            }
        }
    }
    let mut w = Writer::new();
    w.put_u16(records.len() as u16);
    w.put_bool(compressed);
    w.put_i32(framed.len() as i32);
    w.put_bytes(&framed);
    w.into_vec()
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AvatarData {
    pub player_id: u16,
    pub avatar_link_index: u8,
    pub message_index: u8,
    pub recipients: Vec<u16>,
    pub payload: Vec<u8>,
}

/// Recipients and payload of scene and avatar data. A message may end before either.
fn parse_recipients(r: &mut Reader<'_>) -> WireResult<(Vec<u16>, Vec<u8>)> {
    if r.remaining() < 2 {
        return Ok((Vec::new(), Vec::new()));
    }
    let count = usize::from(r.get_u16()?);
    if count > r.remaining() / 2 {
        return Err(WireError("recipient count exceeds payload".into()));
    }
    let recipients = (0..count).map(|_| r.get_u16()).collect::<WireResult<_>>()?;
    Ok((recipients, r.get_bytes(r.remaining())?.to_vec()))
}

pub fn parse_avatar_data(data: &[u8]) -> WireResult<AvatarData> {
    let mut r = Reader::new(data);
    let player_id = r.get_u16()?;
    let avatar_link_index = r.get_u8()?;
    let message_index = r.get_u8()?;
    let (recipients, payload) = parse_recipients(&mut r)?;
    Ok(AvatarData {
        player_id,
        avatar_link_index,
        message_index,
        recipients,
        payload,
    })
}

pub fn build_server_avatar_data(sender: u16, data: &AvatarData) -> Vec<u8> {
    let mut w = Writer::new();
    w.put_u16(sender);
    w.put_u16(data.player_id);
    w.put_u8(data.avatar_link_index);
    w.put_u8(data.message_index);
    w.put_bytes(&data.payload);
    w.into_vec()
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SceneData {
    pub message_index: u16,
    pub recipients: Vec<u16>,
    pub payload: Vec<u8>,
}

/// Longer ids of owned objects and network ids read as empty.
const MAX_ID_LENGTH: usize = 256;

pub fn parse_ownership(data: &[u8]) -> WireResult<(u16, String)> {
    let mut r = Reader::new(data);
    let owner = r.get_u16()?;
    let id = r.get_string_up_to(MAX_ID_LENGTH)?;
    Ok((owner, id))
}

pub fn build_ownership(owner: u16, id: &str) -> Vec<u8> {
    let mut w = Writer::new();
    w.put_u16(owner);
    w.put_string(id);
    w.into_vec()
}

#[derive(Debug, Clone, PartialEq)]
pub struct ResourceSummary {
    pub mode: u8,
    pub id: String,
    pub password: String,
    pub url: String,
    pub creator: String,
    pub persistent: bool,
    pub admin_locked: bool,
    pub is_static: bool,
    pub static_admin: bool,
    pub strategy: u8,
}

pub struct WorldResource {
    pub net_id: String,
    pub url: String,
    pub password: String,
    pub persistent: bool,
    pub strategy: u8,
}

pub fn build_load_resource(world: &WorldResource) -> Vec<u8> {
    let mut w = Writer::new();
    w.put_u8(1);
    w.put_string(&world.net_id);
    w.put_string(&world.password);
    w.put_string(&world.url);
    w.put_string("server");
    // C# `BasisServerControl.BuildResource`: only moderators may remove these.
    w.put_bool(true);
    w.put_bool(world.persistent);
    w.put_bool(false);
    w.put_bool(false);
    w.put_bool(false);
    w.put_u8(world.strategy);
    w.into_vec()
}

pub fn parse_preload_ready(data: &[u8]) -> WireResult<(String, bool)> {
    let mut r = Reader::new(data);
    let net_id = r.get_string()?;
    let ready = r.get_bool()?;
    Ok((net_id, ready))
}

pub fn build_spawn_preloaded(net_id: &str, swap: u8) -> Vec<u8> {
    let mut w = Writer::new();
    w.put_string(net_id);
    w.put_u8(swap);
    w.into_vec()
}

pub fn build_unload_resource(mode: u8, net_id: &str) -> Vec<u8> {
    let mut w = Writer::new();
    w.put_u8(mode);
    w.put_string(net_id);
    w.into_vec()
}

pub fn parse_resource_summary(data: &[u8]) -> WireResult<ResourceSummary> {
    let mut r = Reader::new(data);
    let mode = r.get_u8()?;
    let id = r.get_string()?;
    let password = r.get_string()?;
    let url = r.get_string()?;
    let creator = r.get_string()?;
    let admin_locked = r.get_bool()?;
    let persistent = r.get_bool()?;
    let is_static = r.get_bool()?;
    let static_admin = r.get_bool()?;
    let _modify_scale = r.get_bool()?;
    let strategy = r.get_u8()?;
    if mode == 0 {
        for _ in 0..10 {
            let _ = r.get_f32()?;
        }
    }
    Ok(ResourceSummary {
        mode,
        id,
        password,
        url,
        creator,
        persistent,
        admin_locked,
        is_static,
        static_admin,
        strategy,
    })
}

/// Replaces what a client may not decide in its LoadResource payload: the creator is the sender,
/// and only a moderator's object is admin-locked and may persist or be static.
pub fn authorize_resource(data: &[u8], creator: &str, moderator: bool) -> WireResult<Vec<u8>> {
    let mut r = Reader::new(data);
    r.get_u8()?;
    for _ in 0..3 {
        r.get_string()?;
    }
    let creator_at = data.len() - r.remaining();
    r.get_string()?;
    let _admin_locked = r.get_bool()?;
    let mut w = Writer::new();
    w.put_bytes(&data[..creator_at]);
    w.put_string(creator);
    w.put_bool(moderator);
    // Persist, Static, StaticAdminLocked.
    for _ in 0..3 {
        w.put_bool(r.get_bool()? && moderator);
    }
    w.put_bytes(r.get_bytes(r.remaining())?);
    Ok(w.into_vec())
}
pub const MODIFY_STATIC: u8 = 0;
pub const MODIFY_SAVE_TO_DISK: u8 = 1;
pub const MODIFY_REMOVE_FROM_DISK: u8 = 2;

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ModifyResource {
    pub id: String,
    pub mode: u8,
    pub is_static: bool,
    pub static_admin: bool,
    pub op: u8,
    pub saved: bool,
    /// Position, rotation and scale, relayed unread.
    pub transform: Vec<u8>,
}

impl ModifyResource {
    pub fn parse(data: &[u8]) -> WireResult<Self> {
        let mut r = Reader::new(data);
        let mut message = Self {
            id: r.get_string()?,
            mode: r.get_u8()?,
            is_static: r.get_bool()?,
            static_admin: r.get_bool()?,
            ..Self::default()
        };
        // The rest is optional: older clients only toggle the static flags.
        if r.remaining() >= 3 {
            message.op = r.get_u8()?;
            message.saved = r.get_bool()?;
            if r.get_bool()? {
                message.transform = r.get_bytes(40).unwrap_or_default().to_vec();
            }
        }
        Ok(message)
    }

    pub fn build(&self) -> Vec<u8> {
        let mut w = Writer::new();
        w.put_string(&self.id);
        w.put_u8(self.mode);
        w.put_bool(self.is_static);
        w.put_bool(self.static_admin);
        w.put_u8(self.op);
        w.put_bool(self.saved);
        w.put_bool(!self.transform.is_empty());
        w.put_bytes(&self.transform);
        w.into_vec()
    }
}

/// Overwrites the static flags of a stored LoadResource payload.
pub fn set_resource_static(data: &mut [u8], is_static: bool, static_admin: bool) -> WireResult<()> {
    let mut r = Reader::new(data);
    r.get_u8()?;
    for _ in 0..4 {
        r.get_string()?;
    }
    r.get_bytes(2)?; // admin-locked, persist
    let at = r.position();
    r.get_bytes(2)?;
    data[at] = u8::from(is_static);
    data[at + 1] = u8::from(static_admin);
    Ok(())
}

/// Overwrites the server-decided fields of a client's LoadResource payload.
pub fn set_resource_fields(data: &mut [u8], admin_locked: bool, strategy: u8) -> WireResult<()> {
    let mut r = Reader::new(data);
    r.get_u8()?;
    for _ in 0..4 {
        r.get_string()?;
    }
    let locked_at = data.len() - r.remaining();
    for _ in 0..5 {
        r.get_bool()?;
    }
    let strategy_at = data.len() - r.remaining();
    r.get_u8()?;
    data[locked_at] = u8::from(admin_locked);
    data[strategy_at] = strategy;
    Ok(())
}

pub fn parse_unload_resource(data: &[u8]) -> WireResult<(u8, String)> {
    let mut r = Reader::new(data);
    Ok((r.get_u8()?, r.get_string()?))
}

pub fn parse_scene_data(data: &[u8]) -> WireResult<SceneData> {
    let mut r = Reader::new(data);
    let message_index = r.get_u16()?;
    let (recipients, payload) = parse_recipients(&mut r)?;
    Ok(SceneData {
        message_index,
        recipients,
        payload,
    })
}

pub fn build_server_scene_data(sender: u16, data: &SceneData) -> Vec<u8> {
    let mut w = Writer::new();
    w.put_u16(sender);
    w.put_u16(data.message_index);
    w.put_bytes(&data.payload);
    w.into_vec()
}

pub fn parse_net_id(data: &[u8]) -> WireResult<String> {
    Reader::new(data).get_string_up_to(MAX_ID_LENGTH)
}

pub fn build_net_id(id: &str, value: u16) -> Vec<u8> {
    let mut w = Writer::new();
    w.put_string(id);
    w.put_u16(value);
    w.into_vec()
}

/// C# `ChatMessage.Deserialize`. The text is not sanitized yet: the word filter comes first.
pub fn parse_chat(data: &[u8]) -> WireResult<(String, bool)> {
    let mut r = Reader::new(data);
    let declared = r.get_u16()? as usize;
    let size = declared.min(MAX_CHAT_BYTES);
    if r.remaining() < size {
        // A truncated body becomes an empty message that still plays the sound.
        return Ok((String::new(), true));
    }
    let text = String::from_utf8_lossy(r.get_bytes(size)?).into_owned();
    r.get_bytes((declared - size).min(r.remaining()))?;
    let sound = r.is_empty() || r.get_bool()?;
    Ok((text, sound))
}

const MAX_CHAT_BYTES: usize = 512;

pub fn sanitize_chat(text: &str) -> String {
    // C# clamps to 256 UTF-16 code units, then trims scalars until the UTF-8 length fits 512.
    let mut out = String::with_capacity(text.len().min(512));
    let mut units = 0usize;
    for ch in text.chars() {
        let width = ch.len_utf16();
        if units + width > 256 {
            break;
        }
        units += width;
        out.push(ch);
    }
    while out.len() > MAX_CHAT_BYTES {
        if out.pop().is_none() {
            break;
        }
    }
    out
}

pub fn build_server_chat(sender: u16, text: &str, sound: bool) -> Vec<u8> {
    let mut w = Writer::new();
    w.put_u16(sender);
    let text = sanitize_chat(text);
    let bytes = text.as_bytes();
    let len = bytes.len().min(512);
    w.put_u16(len as u16);
    w.put_bytes(&bytes[..len]);
    w.put_bool(sound);
    w.into_vec()
}

/// Admin message whose text was already validated by the REST API (up to 512 characters).
pub fn build_admin_text(mode: u8, message: &str) -> Vec<u8> {
    let mut w = Writer::new();
    w.put_u8(mode);
    w.put_string(message);
    w.into_vec()
}

#[derive(Debug, Clone)]
pub struct ServerLibraryItem {
    pub mode: u8,
    pub url: String,
    pub password: String,
}

/// `None` if the list does not fit into a message.
pub fn build_server_library(items: &[ServerLibraryItem]) -> Option<Vec<u8>> {
    let mut raw = Writer::new();
    raw.put_u16(items.len() as u16);
    for item in items {
        raw.put_u8(item.mode);
        raw.put_string(&item.url);
        raw.put_string(&item.password);
    }
    let raw = raw.into_vec();
    let mut wire = Writer::new();
    wire.put_u16(u16::try_from(raw.len()).ok()?);
    wire.put_u16(0); // not compressed
    wire.put_bytes(&raw);
    Some(wire.into_vec())
}

pub fn parse_voice(data: &[u8]) -> WireResult<(u8, u8, Vec<u8>)> {
    let mut r = Reader::new(data);
    let seq = r.get_u8()?;
    let silence = r.get_u8()?;
    let frame = r.remaining();
    let body = r.get_bytes(frame)?.to_vec();
    Ok((seq, silence, body))
}

/// C# `VoiceReceiversMessage.Deserialize`: `None` when the list is cut short, which is not the
/// same as an empty list.
pub fn parse_voice_recipients(data: &[u8], large: bool) -> Option<Vec<u16>> {
    let mut r = Reader::new(data);
    if data.len() < if large { 2 } else { 1 } {
        return Some(Vec::new());
    }
    let count = if large {
        r.get_u16().ok()?
    } else {
        u16::from(r.get_u8().ok()?)
    };
    if r.remaining() < usize::from(count) * 2 {
        return None;
    }
    (0..count).map(|_| r.get_u16().ok()).collect()
}

/// C# `PlayerIdMessage` with `largeId`: one byte up to 255, two above. The channel (or the delta
/// header) tells the client which one it is.
fn put_player_id(w: &mut Writer, id: u16) {
    match u8::try_from(id) {
        Ok(id) => w.put_u8(id),
        Err(_) => w.put_u16(id),
    }
}

/// True when messages about `id` go out on the large-id variant of their channel.
pub fn is_large_id(id: u16) -> bool {
    id > u16::from(u8::MAX)
}

pub fn voice_channel(sender: u16) -> u8 {
    if is_large_id(sender) {
        VOICE_LARGE_CHANNEL
    } else {
        VOICE_CHANNEL
    }
}

/// Voice for [`voice_channel`].
pub fn build_server_voice(sender: u16, seq: u8, silence: u8, frame: &[u8]) -> Vec<u8> {
    let mut w = Writer::with_capacity(frame.len() + 4);
    put_player_id(&mut w, sender);
    w.put_u8(seq);
    w.put_u8(silence);
    w.put_bytes(frame);
    w.into_vec()
}

/// Voice for `AnnounceVoiceChannel`, whose sender id always has two bytes.
pub fn build_announce_voice(sender: u16, seq: u8, silence: u8, frame: &[u8]) -> Vec<u8> {
    let mut w = Writer::with_capacity(frame.len() + 4);
    w.put_u16(sender);
    w.put_u8(seq);
    w.put_u8(silence);
    w.put_bytes(frame);
    w.into_vec()
}

pub fn encode_avatar_interval(interval_ms: i32, base_ms: i32) -> u8 {
    let relative = interval_ms - base_ms;
    if relative <= 0 {
        return 0;
    }
    if relative < 200 {
        return relative as u8;
    }
    let steps = (relative - 200 + 6) / 12;
    (200 + steps.min(55)) as u8
}

pub fn decode_avatar_interval(encoded: u8, base_ms: i32) -> i32 {
    if encoded < 200 {
        base_ms + encoded as i32
    } else {
        base_ms + 200 + (encoded as i32 - 200) * 12
    }
}

/// Channel of an avatar keyframe about `sender`.
pub fn avatar_channel(quality: AvatarQuality, has_additional: bool, sender: u16) -> u8 {
    let first = if is_large_id(sender) {
        LARGE_AVATAR_VERY_LOW_CHANNEL
    } else {
        PLAYER_AVATAR_VERY_LOW_CHANNEL
    };
    first + quality as u8 * 2 + u8::from(has_additional)
}

/// `[player][interval][sequence][pose][additional?]`.
pub fn build_avatar_relay(sender: u16, seq: u8, payload: &[u8], additional: &[u8]) -> Vec<u8> {
    let mut w = Writer::with_capacity(payload.len() + additional.len() + 4);
    put_player_id(&mut w, sender);
    w.put_u8(0);
    w.put_u8(seq);
    w.put_bytes(payload);
    w.put_bytes(additional);
    w.into_vec()
}

/// Where both of the above hold the interval until the next update, which depends on the receiver.
pub fn interval_offset(channel: u8, sender: u16) -> usize {
    usize::from(channel == DELTA_AVATAR_CHANNEL) + if is_large_id(sender) { 2 } else { 1 }
}

/// `[header][player][interval][sequence][keyframe sequence][delta][additional?]`.
pub fn build_delta_relay(
    sender: u16,
    quality: AvatarQuality,
    sequences: (u8, u8),
    delta: &[u8],
    additional: &[u8],
) -> Vec<u8> {
    let mut w = Writer::with_capacity(delta.len() + additional.len() + 6);
    let with_additional = if additional.is_empty() { 0 } else { 0x04 };
    let large = if is_large_id(sender) { 0x08 } else { 0 };
    w.put_u8(quality as u8 | with_additional | large);
    put_player_id(&mut w, sender);
    w.put_u8(0);
    w.put_u8(sequences.0);
    w.put_u8(sequences.1);
    w.put_bytes(delta);
    w.put_bytes(additional);
    w.into_vec()
}

#[cfg(test)]
mod interval_tests {
    use super::*;

    #[test]
    fn avatar_interval_round_trips_base_and_extended_ranges() {
        for encoded in [0u8, 50, 199, 200, 220, 255] {
            let milliseconds = decode_avatar_interval(encoded, 50);
            assert_eq!(encode_avatar_interval(milliseconds, 50), encoded);
        }
    }

    #[test]
    fn avatar_interval_encodes_distance_scaled_values() {
        assert_eq!(encode_avatar_interval(50, 50), 0);
        assert_eq!(encode_avatar_interval(75, 50), 25);
        assert_eq!(decode_avatar_interval(25, 50), 75);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn did_key_decodes_ed25519_multicodec() {
        // A syntactically valid did:key generated from 32 zero bytes (key validity is checked
        // separately; this asserts the multicodec/base58 framing).
        let raw = [0u8; 32];
        let mut bytes = vec![0xed, 0x01];
        bytes.extend_from_slice(&raw);
        let did = format!("did:key:z{}", bs58::encode(bytes).into_string());
        let key = did_to_verifying_key(&did).unwrap();
        assert_eq!(key.to_bytes(), raw);
    }

    #[test]
    fn chat_sanitizer_clamps_characters_and_bytes() {
        assert_eq!(sanitize_chat("hello"), "hello");
        let long = "a".repeat(300);
        assert_eq!(sanitize_chat(&long).len(), 256);
        let wide = "あ".repeat(300);
        assert_eq!(sanitize_chat(&wide).len(), 510);
        let emoji = "😀".repeat(200);
        let clamped = sanitize_chat(&emoji);
        assert_eq!(clamped.encode_utf16().count(), 256);
        assert!(clamped.len() <= 512);
    }

    #[test]
    fn ready_batch_round_trip_shape() {
        let ready = vec![1, 2, 3, 4];
        let batch = build_ready_batch(&[(7, ready.clone())]);
        let mut r = Reader::new(&batch);
        assert_eq!(r.get_u16().unwrap(), 1);
        assert!(!r.get_bool().unwrap());
        let len = r.get_i32().unwrap() as usize;
        let body = r.get_bytes(len).unwrap();
        let mut br = Reader::new(body);
        assert_eq!(br.get_u16().unwrap(), 7);
        assert_eq!(br.get_bytes(4).unwrap(), &ready);
    }

    #[test]
    fn ready_batch_compresses_large_join_fills() {
        use flate2::read::DeflateDecoder;
        use std::io::Read;
        let ready = vec![0x41u8; 4096];
        let batch = build_ready_batch(&[(1, ready.clone()), (2, ready.clone())]);
        let mut r = Reader::new(&batch);
        assert_eq!(r.get_u16().unwrap(), 2);
        assert!(r.get_bool().unwrap());
        let len = r.get_i32().unwrap() as usize;
        let body = r.get_bytes(len).unwrap();
        let mut decoder = DeflateDecoder::new(body);
        let mut inflated = Vec::new();
        decoder.read_to_end(&mut inflated).unwrap();
        let mut br = Reader::new(&inflated);
        assert_eq!(br.get_u16().unwrap(), 1);
        assert_eq!(br.get_bytes(4096).unwrap(), ready.as_slice());
        assert_eq!(br.get_u16().unwrap(), 2);
        assert_eq!(br.get_bytes(4096).unwrap(), ready.as_slice());
    }

    #[test]
    fn resource_summary_parses_world() {
        let mut w = Writer::new();
        w.put_u8(1);
        w.put_string("world-1");
        w.put_string("");
        w.put_string("https://example.invalid/world.bee");
        w.put_string("did:key:creator");
        w.put_bool(false);
        w.put_bool(true);
        w.put_bool(false);
        w.put_bool(false);
        w.put_bool(true);
        w.put_u8(0);
        let summary = parse_resource_summary(&w.into_vec()).unwrap();
        assert_eq!(summary.mode, 1);
        assert_eq!(summary.id, "world-1");
        assert_eq!(summary.url, "https://example.invalid/world.bee");
        assert!(summary.persistent);
        assert!(!summary.admin_locked);
        assert_eq!(summary.strategy, 0);
    }

    #[test]
    fn preload_ready_round_trip() {
        let mut w = Writer::new();
        w.put_string("world-1");
        w.put_bool(true);
        let (net_id, ready) = parse_preload_ready(&w.into_vec()).unwrap();
        assert_eq!(net_id, "world-1");
        assert!(ready);
        let spawn = build_spawn_preloaded("world-1", 1);
        let mut r = Reader::new(&spawn);
        assert_eq!(r.get_string().unwrap(), "world-1");
        assert_eq!(r.get_u8().unwrap(), 1, "protocol 59 swap byte");
    }

    #[test]
    fn server_library_wire_round_trip() {
        let wire = build_server_library(&[ServerLibraryItem {
            mode: 2,
            url: "https://example.invalid/prop.bee".into(),
            password: "pw".into(),
        }])
        .unwrap();
        let raw_len = u16::from_le_bytes([wire[0], wire[1]]) as usize;
        let compressed = u16::from_le_bytes([wire[2], wire[3]]);
        assert_eq!(compressed, 0);
        assert_eq!(wire.len(), raw_len + 4);
    }

    #[test]
    fn built_world_resource_summarizes() {
        let payload = build_load_resource(&WorldResource {
            net_id: "world-1".into(),
            url: "https://example.invalid/world.bee".into(),
            password: String::new(),
            persistent: true,
            strategy: 0,
        });
        let summary = parse_resource_summary(&payload).unwrap();
        assert_eq!(summary.mode, 1);
        assert_eq!(summary.id, "world-1");
        assert_eq!(summary.url, "https://example.invalid/world.bee");
        assert!(summary.persistent);
        assert_eq!(
            parse_unload_resource(&build_unload_resource(1, "world-1")).unwrap(),
            (1, "world-1".to_string())
        );
    }

    #[test]
    fn ownership_round_trip() {
        let message = build_ownership(7, "prop-1");
        let (owner, object) = parse_ownership(&message).unwrap();
        assert_eq!(owner, 7);
        assert_eq!(object, "prop-1");
    }

    #[test]
    fn scene_round_trip() {
        let mut data = Vec::new();
        data.extend_from_slice(&7u16.to_le_bytes());
        data.extend_from_slice(&0u16.to_le_bytes());
        data.extend_from_slice(b"payload");
        let scene = parse_scene_data(&data).unwrap();
        assert_eq!(scene.message_index, 7);
        assert_eq!(scene.payload, b"payload");
        let relay = build_server_scene_data(3, &scene);
        assert_eq!(u16::from_le_bytes([relay[0], relay[1]]), 3);
        assert_eq!(u16::from_le_bytes([relay[2], relay[3]]), 7);
        assert_eq!(&relay[4..], b"payload");
    }

    #[test]
    fn net_id_round_trip() {
        let message = build_net_id("BasisImagePickup", 42);
        assert_eq!(parse_net_id(&message).unwrap(), "BasisImagePickup");
        assert_eq!(
            u16::from_le_bytes([message[message.len() - 2], message[message.len() - 1]]),
            42
        );
    }

    #[test]
    fn chat_round_trip() {
        let data = build_server_chat(3, "hello", true);
        let mut r = Reader::new(&data);
        assert_eq!(r.get_u16().unwrap(), 3);
        assert_eq!(r.get_u16().unwrap(), 5);
        assert_eq!(r.get_bytes(5).unwrap(), b"hello");
        assert!(r.get_bool().unwrap());
    }

    #[test]
    fn ids_take_their_shortest_form_and_read_back_unchanged() {
        for (id, tag) in [
            ("0123456789abcdef0123456789abcdef", 1),
            ("0123456789ABCDEF0123456789ABCDEF", 1),
            ("01234567-89ab-cdef-0123-456789abcdef", 1),
            ("01234567890123456789012345678901", 1),
            ("76561198000000000", 2),
            ("007", 0),
            ("0aff", 3),
            ("0AFF", 3),
            ("0aFF", 0),
            ("did:key:z6Mk", 4),
            ("did:key:", 0),
            ("somebody", 0),
            ("", 0),
        ] {
            let mut w = Writer::new();
            write_compact_id(&mut w, id);
            assert_eq!(w.as_slice()[0], tag, "{id}");
            assert_eq!(read_compact_id(&mut Reader::new(w.as_slice())).unwrap(), id);
        }
    }
}
