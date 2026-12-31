//! The settings of the C# `Configuration` class that this server acts on. `default-config.xml` is
//! the file the C# server writes on its first start, so it also names every other setting.

use std::path::{Path, PathBuf};

/// How a setting is written in config.xml and in environment variables.
trait Setting: Sized {
    fn parse(text: &str) -> Option<Self>;
    fn text(&self) -> String;
}

macro_rules! plain_settings {
    ($($kind:ty),*) => {$(
        impl Setting for $kind {
            fn parse(text: &str) -> Option<Self> {
                text.parse().ok()
            }
            fn text(&self) -> String {
                self.to_string()
            }
        }
    )*};
}
plain_settings!(i32, u16, u8, f32, String);

impl Setting for bool {
    fn parse(text: &str) -> Option<Self> {
        match text.to_ascii_lowercase().as_str() {
            "true" | "1" => Some(true),
            "false" | "0" => Some(false),
            _ => None,
        }
    }
    fn text(&self) -> String {
        self.to_string()
    }
}

/// Counts and durations are `int` in C#; what is below zero works like zero there.
macro_rules! unsigned_settings {
    ($($kind:ty),*) => {$(
        impl Setting for $kind {
            fn parse(text: &str) -> Option<Self> {
                text.parse::<i32>().ok().map(|value| value.max(0) as $kind)
            }
            fn text(&self) -> String {
                self.to_string()
            }
        }
    )*};
}
unsigned_settings!(usize, u64);

/// C# `BasisUserRestrictionMode`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
#[repr(u8)]
pub enum RestrictionMode {
    #[default]
    Normal,
    BanList,
    AllowList,
    RejoinOnly,
}

impl RestrictionMode {
    pub const ALL: [Self; 4] = [
        Self::Normal,
        Self::BanList,
        Self::AllowList,
        Self::RejoinOnly,
    ];
}

impl Setting for RestrictionMode {
    fn parse(text: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|mode| mode.text() == text)
    }
    fn text(&self) -> String {
        format!("{self:?}")
    }
}

macro_rules! settings {
    ($($name:ident $field:ident: $kind:ty = $default:expr;)*) => {
        #[derive(Debug, Clone)]
        pub struct ServerConfig {
            $(pub $field: $kind,)*
            /// Everything below is given on the command line only.
            pub bind: String,
            pub control_socket: bool,
            pub log_dir: String,
            pub initial_world_url: String,
            pub initial_world_password: String,
            pub config_path: String,
        }

        impl Default for ServerConfig {
            fn default() -> Self {
                Self {
                    $($field: $default,)*
                    bind: "0.0.0.0".into(),
                    control_socket: true,
                    log_dir: "Logs".into(),
                    initial_world_url: String::new(),
                    initial_world_password: String::new(),
                    config_path: "config/config.xml".into(),
                }
            }
        }

        const SETTINGS: &[&str] = &[$(stringify!($name)),*];
        /// Where each of [`SETTINGS`] is kept.
        #[cfg(test)]
        const FIELDS: &[&str] = &[$(stringify!($field)),*];

        impl ServerConfig {
            /// Changes a setting by name. `None` if there is no such setting, `Some(false)` if
            /// `text` is not a value for it.
            pub fn set(&mut self, name: &str, text: &str) -> Option<bool> {
                match name {
                    $(stringify!($name) => {
                        let value = Setting::parse(text);
                        let valid = value.is_some();
                        if let Some(value) = value {
                            self.$field = value;
                        }
                        Some(valid)
                    })*
                    _ => None,
                }
            }

            /// Value of a setting as config.xml has it.
            pub fn text(&self, name: &str) -> Option<String> {
                match name {
                    $(stringify!($name) => Some(self.$field.text()),)*
                    _ => None,
                }
            }
        }
    };
}

settings! {
    PeerLimit peer_limit: usize = 65535;
    SetPort port: u16 = 4296;
    ServerName server_name: String = "Basis Server".into();
    ServerMotd server_motd: String = String::new();
    ServerUUID server_uuid: String = new_server_uuid();
    CompanyName company_name: String = "Basis Unity".into();
    ProductName product_name: String = "Basis Unity".into();
    EnableStatistics enable_statistics: bool = true;
    HasFileSupport has_file_support: bool = true;
    HealthCheckHost health_host: String = "localhost".into();
    HealthCheckPort health_port: u16 = 10666;
    HealthPath health_path: String = "/health".into();
    BSRSMillisecondDefaultInterval reduction_interval: i32 = 50;
    BSRBaseMultiplier reduction_base: i32 = 1;
    BSRSIncreaseRate reduction_rate: f32 = 0.005;
    BSRSlowestSendRate reduction_slowest: f32 = 2.55;
    HighQualityDistance high_quality_distance: f32 = 10.0;
    MediumQualityDistance medium_quality_distance: f32 = 20.0;
    LowQualityDistance low_quality_distance: f32 = 40.0;
    OverrideAutoDiscoveryOfIpv override_addresses: bool = false;
    IPv4Address ipv4_address: String = "0.0.0.0".into();
    IPv6Address ipv6_address: String = "::".into();
    Password password: String = "default_password".into();
    UseAuth use_auth: bool = true;
    UseAuthIdentity use_auth_identity: bool = true;
    BasisUserRestrictionMode restriction_mode: RestrictionMode = RestrictionMode::Normal;
    HowManyDuplicateAuthCanExist how_many_duplicate_auth_can_exist: usize = 2;
    AuthValidationTimeOutMiliseconds auth_validation_timeout_ms: u64 = 9000;
    MaxPendingLoginsPerAddress max_pending_logins_per_address: i32 = 32;
    MaxPendingLogins max_pending_logins: i32 = 4096;
    EnableAvatarBundleCompression bundle_compression: bool = true;
    AvatarBundleMinMessages bundle_min_messages: i32 = 2;
    AvatarBundleMinBytes bundle_min_bytes: i32 = 128;
    EnableAvatarBundleZstd bundle_zstd: bool = true;
    AvatarBundleZstdDeltaBundles bundle_zstd_deltas: bool = false;
    AvatarBundleZstdLevel bundle_zstd_level: i32 = -2;
    AvatarBundleZstdMaxShedTier bundle_zstd_max_shed: i32 = 1;
    EnableAvatarDeltaCompression delta_compression: bool = true;
    AvatarDeltaKeyframeIntervalMs delta_keyframe_interval_ms: i32 = 500;
    AvatarDeltaKeyframeMaxIntervalMs delta_keyframe_max_interval_ms: i32 = 2000;
    StripAdditionalDataAtLowQuality strip_additional_at_low_quality: bool = true;
    EnableUplinkAvatarDelta uplink_delta: bool = true;
    ImageShareEgressMegabitsPerSecond image_egress_mbps: i32 = 200;
    ScreenShareMaxKilobitsPerSecond screen_share_max_kbps: i32 = 12000;
    ScreenShareEgressMegabitsPerSecond screen_share_egress_mbps: i32 = 200;
    ScreenShareMaxConcurrent screen_share_max_concurrent: i32 = 8;
    AvatarHostMaxMegabytes avatar_host_max_megabytes: i32 = 256;
    AvatarHostCacheMegabytes avatar_host_cache_megabytes: i32 = 1024;
    ImageShareDownloadMegabitsPerSecond image_download_mbps: i32 = 200;
    ImageShareEgressEnforcementPercent image_enforcement_percent: i32 = 150;
    ImagePickupRangeMeters image_pickup_range_meters: f32 = 64.0;
    EnableBSRProfiling bsr_profiling: bool = false;
    LogConnectionHandshake log_connection_handshake: bool = false;
    VoiceFrameDurationMs voice_frame_duration_ms: i32 = 20;
    DisallowHeadless disallow_headless: bool = false;
    AvatarsLocked avatars_locked: bool = false;
    PropsLocked props_locked: bool = false;
    WorldsLocked worlds_locked: bool = true;
    ServersLocked servers_locked: bool = false;
    ThirdPersonDisabled third_person_disabled: bool = false;
    AdditionalAvatarDataLock additional_avatar_data_lock: bool = false;
    CameraMetadataDisallowMask camera_metadata_mask: u8 = 0;
    CrashReportingEnabled crash_reporting_enabled: bool = true;
    MaxMicrophoneRangeMeters max_microphone_range_meters: f32 = 25.0;
    MaxHearingRangeMeters max_hearing_range_meters: f32 = 25.0;
    MinAvatarEyeHeightMeters min_avatar_eye_height_meters: f32 = 0.1;
    MaxAvatarEyeHeightMeters max_avatar_eye_height_meters: f32 = 100.0;
    LocomotionPolicyFields locomotion_fields: u8 = 0;
    LocomotionPolicyJumpHeight locomotion_jump_height: f32 = 1.0;
    LocomotionPolicyWalkSpeed locomotion_walk_speed: f32 = 2.5;
    LocomotionPolicyRunSpeed locomotion_run_speed: f32 = 4.0;
    LocomotionPolicyGravity locomotion_gravity: f32 = -9.81;
    LocomotionPolicyMode locomotion_mode: u8 = 0;
    MaxContentSpheresPerPlayer max_spheres: i32 = 32;
    ContentSphereLeaveTimeoutSeconds sphere_leave_timeout: i32 = 60;
    ContentSphereDeletionTimerSeconds sphere_deletion_timer: i32 = 0;
    MaxNetworkIdsPerPlayer max_network_ids_per_player: i32 = 32768;
    MaxLoadedResourcesPerPlayer max_loaded_resources_per_player: i32 = 4096;
    MaxSceneRelayMegabitsPerSecondPerPlayer max_scene_relay_mbps: i32 = 64;
    MaxAvatarRelayMegabitsPerSecondPerPlayer max_avatar_relay_mbps: i32 = 64;
    MaxRelayPayloadBytes max_relay_payload_bytes: i32 = 1024 * 1024;
    AvatarChangesPerSecondPerPlayer avatar_changes_per_second: f32 = 2.0;
    AvatarChangeBurstPerPlayer avatar_change_burst: i32 = 10;
    OwnershipRequestsPerSecondPerPlayer ownership_requests_per_second: f32 = 200.0;
    OwnershipRequestBurstPerPlayer ownership_request_burst: i32 = 4096;
    MaxOwnershipEntries max_ownership_entries: i32 = 65536;
    LoadResourcesPerSecondPerPlayer load_resources_per_second: f32 = 20.0;
    LoadResourceBurstPerPlayer load_resource_burst: i32 = 200;
    MaxResourceIdLength max_resource_id_length: i32 = 256;
    MaxResourcePasswordLength max_resource_password_length: i32 = 1024;
    MaxResourceUrlLength max_resource_url_length: i32 = 4096;
    StateChangesPerSecondPerPlayer state_changes_per_second: f32 = 10.0;
    StateChangeBurstPerPlayer state_change_burst: i32 = 30;
    CameraEventsPerSecondPerPlayer camera_events_per_second: f32 = 5.0;
    CameraEventBurstPerPlayer camera_event_burst: i32 = 15;
    CrashReportsPerSecondPerPlayer crash_reports_per_second: f32 = 1.0;
    CrashReportBurstPerPlayer crash_report_burst: i32 = 20;
    MaxCrashReportKilobytesPerPlayer max_crash_report_kilobytes_per_player: i32 = 1024;
    MaxCrashReportFolderMegabytes max_crash_report_folder_megabytes: i32 = 256;
    MaxCrashReportDecompressedKilobytes max_crash_report_decompressed_kilobytes: i32 = 32;
    RepeatedLogIntervalSeconds repeated_log_interval_seconds: i32 = 5;
    PlayspaceMoverLocked playspace_mover_locked: bool = false;
    DirectConnectLocked direct_connect_locked: bool = false;
    CilboxLocked cilbox_locked: bool = false;
    ImagesLocked images_locked: bool = false;
    ImageMaxResolutionK image_max_resolution_k: i32 = 4;
    VideoClipMaxMegabytes video_clip_max_megabytes: i32 = 96;
    VideoClipMaxPerPlayer video_clip_max_per_player: i32 = 3;
    EndEffectorIKDisabled end_effector_ik_disabled: bool = false;
    TextChatLocked text_chat_locked: bool = false;
    VoiceChatLocked voice_chat_locked: bool = false;
    MediaPlayerLocked media_player_locked: bool = false;
    CameraCaptureLocked camera_capture_locked: bool = false;
    PropGrabbingLocked prop_grabbing_locked: bool = false;
    SafeDisplayNamesForced safe_display_names_forced: bool = false;
    GifsLocked gifs_locked: bool = false;
    ContentRemovalLocked content_removal_locked: bool = false;
    ExternalLinksLocked external_links_locked: bool = false;
    AvatarHostingLocked avatar_hosting_locked: bool = false;
    VideoClipsLocked video_clips_locked: bool = false;
    KeepSharedMediaOnLeave keep_shared_media_on_leave: bool = false;
    AvatarShareRequestsLocked avatar_share_requests_locked: bool = false;
    ApiEnabled api_enabled: bool = false;
    ApiHost api_host: String = "localhost".into();
    ApiPort api_port: u16 = 10667;
    ApiKey api_key: String = String::new();
    ImageCacheEnabled image_cache_enabled: bool = true;
    ImageCacheMaxMegabytes image_cache_max_megabytes: i32 = 512;
    ImageCacheMinimumPerOwnerMegabytes image_cache_min_owner_megabytes: i32 = 32;
    VideoClipCacheEnabled clip_cache_enabled: bool = true;
    VideoClipCacheMaxMegabytes clip_cache_max_megabytes: i32 = 4096;
    VideoClipCacheServeMegabytesPerSecond clip_cache_serve_megabytes: i32 = 16;
    VideoClipCacheDirectory clip_cache_directory: String = String::new();
    ScreenShareLocked screen_share_locked: bool = false;
    StorageEnabled storage_enabled: bool = true;
    StorageBackend storage_backend: String = "file".into();
    StorageMaxBytesPerPlayer storage_bytes_per_player: i32 = 16384;
    StorageMaxTotalMegabytes storage_total_megabytes: i32 = 256;
    StorageNewOwnersPerAddress storage_new_per_address: i32 = 4;
    StorageNewOwnerWindowMinutes storage_new_window_minutes: i32 = 60;
    StorageNewOwnersPerHour storage_new_per_hour: i32 = 60;
    StorageExpiryDays storage_expiry_days: i32 = 365;
    // The settings in `TRANSPORT`.
    DisconnectTimeout disconnect_timeout_ms: i32 = 30000;
    PingInterval ping_interval_ms: i32 = 1500;
    AllowPeerAddressChange allow_address_change: bool = true;
    MtuDiscovery mtu_discovery: bool = true;
    MtuOverride mtu_override: i32 = 0;
    ConnectAttemptsPerAddressPerSecond connect_attempts_per_second: f32 = 4.0;
    ConnectAttemptBurstPerAddress connect_attempt_burst: i32 = 20;
    MaxHeldFragmentMegabytesPerPeer max_held_fragment_megabytes: i32 = 32;
    MaxQueuedReliableMegabytesPerPeer max_queued_reliable_megabytes: i32 = 128;
    ShutdownLingerMs shutdown_linger_ms: i32 = 3000;
    IPv6Enabled ipv6_enabled: bool = true;
    NatPunchEnabled nat_punch_enabled: bool = true;
    NatPortPredictionRange nat_port_prediction: i32 = 32;
    ConnectCookieMode connect_cookie_mode: i32 = 1;
    ConnectCookieAutoRequestsPerSecond connect_cookie_auto_requests_per_second: i32 = 100;
    // Not a C# setting: turns the quality tiers off.
    EnableAvatarReduction avatar_reduction: bool = true;
}

const TEMPLATE: &str = include_str!("../default-config.xml");
/// C# `LNLTransportConfig`, which has its own file.
const TRANSPORT_TEMPLATE: &str = include_str!("../default-transport.xml");
const TRANSPORT: &[&str] = &[
    "DisconnectTimeout",
    "PingInterval",
    "AllowPeerAddressChange",
    "MtuDiscovery",
    "MtuOverride",
    "ConnectAttemptsPerAddressPerSecond",
    "ConnectAttemptBurstPerAddress",
    "MaxHeldFragmentMegabytesPerPeer",
    "MaxQueuedReliableMegabytesPerPeer",
    "ShutdownLingerMs",
    "IPv6Enabled",
    "NatPunchEnabled",
    "NatPortPredictionRange",
    "ConnectCookieMode",
    "ConnectCookieAutoRequestsPerSecond",
];
/// Settings of the official server without effect here, and why. A test checks that every other one
/// is read somewhere.
const NOT_USED: &[(&str, &str)] = &[
    ("ConfigVersion", "the version of the file itself"),
    (
        "PortMapping",
        "opening the port on a router (UPnP) is not implemented",
    ),
    ("NetworkStackId", "LiteNetLib is the only transport"),
    ("EnableConsole", "there is no console; use basisctl"),
    ("StorageConnectionString", "there is no database storage"),
    ("StorageSqlTable", "there is no database storage"),
    (
        "EnableBSRProfiling",
        "the figures of this process are always logged",
    ),
    ("HealthIncludeBSRProfiling", "tuning of the C# scheduler"),
    (
        "IdleMemoryReclaimEnabled",
        "tuning of the .NET garbage collector",
    ),
    (
        "IdleMemoryReclaimSettleSeconds",
        "tuning of the .NET garbage collector",
    ),
    (
        "IdleMemoryReclaimMinimumPeak",
        "tuning of the .NET garbage collector",
    ),
    ("DistanceUpdateIntervalTicks", "tuning of the C# scheduler"),
    (
        "EnableComputeOffload",
        "distances are not computed on a GPU",
    ),
    ("ComputeDevice", "distances are not computed on a GPU"),
    (
        "ComputeDistanceUpdateIntervalTicks",
        "distances are not computed on a GPU",
    ),
    ("BSRMaxDegreeOfParallelism", "tuning of the C# scheduler"),
    ("BSRSendPhaseBudgetPercent", "tuning of the C# scheduler"),
    ("BSRMaxSliceCount", "tuning of the C# scheduler"),
    // In the file of the transport.
    ("UseNativeSockets", "tuning of the .NET sockets"),
    ("MultiSocketCount", "there is one socket per address family"),
    ("MaxSendSockets", "there is one socket per address family"),
    ("PacketPoolSizePerPeer", "tuning of the .NET memory use"),
    ("PacketPoolSizeMax", "tuning of the .NET memory use"),
    ("PeerUpdateParallelism", "tuning of the C# scheduler"),
    ("PeerUpdatePeersPerWorker", "tuning of the C# scheduler"),
    ("MaxUnreliableQueuePerPeer", UNQUEUED),
    ("MaxPriorityUnreliableQueuePerPeer", UNQUEUED),
    ("MergeHoldMs", "packets are not merged before they are sent"),
    (
        "CompactMerged",
        "packets are not merged before they are sent",
    ),
    ("SimulatePacketLoss", UNSIMULATED),
    ("SimulateLatency", UNSIMULATED),
    ("SimulationPacketLossChance", UNSIMULATED),
    ("SimulationMinLatency", UNSIMULATED),
    ("SimulationMaxLatency", UNSIMULATED),
    ("ReconnectDelay", "only clients use it"),
    ("MaxConnectAttempts", "only clients use it"),
    ("ReuseAddresss", "the official server does not use it"),
    ("DontRoute", "the official server does not use it"),
    (
        "DisconnectOnUnreachable",
        "the official server does not use it",
    ),
];
const UNQUEUED: &str = "unreliable packets are sent at once, never queued";
const UNSIMULATED: &str = "a bad network is not simulated";

/// Says so if a setting without effect has been changed from what `template` has.
fn warn_if_not_used(template: &roxmltree::Document<'_>, file: &str, name: &str, text: &str) {
    let mut listed = NOT_USED.iter().skip(1);
    let Some((_, reason)) = listed.find(|(other, _)| *other == name) else {
        return;
    };
    let mut settings = template.root_element().children();
    let default = settings.find(|other| other.has_tag_name(name));
    if default.is_some_and(|default| default.text().unwrap_or("") != text) {
        println!("<{name}> in {file} has no effect: {reason}.");
    }
}

const TEMPLATE_UUID: &str = "f12d7031c1a34d129273472645ad3c55";

fn new_server_uuid() -> String {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |since| since.as_nanos() as u64);
    format!("{nanos:016x}{:016x}", std::process::id())
}

/// The explanation config.xml gives for a setting; empty if it has none.
pub fn description(name: &str) -> String {
    let template = if TRANSPORT.contains(&name) {
        TRANSPORT_TEMPLATE
    } else {
        TEMPLATE
    };
    let document = roxmltree::Document::parse(template).expect("the template is valid XML");
    document
        .root_element()
        .children()
        .find(|node| node.has_tag_name(name))
        .and_then(|node| {
            node.prev_siblings()
                .skip(1)
                .find(|before| before.is_comment() || before.is_element())
        })
        .filter(roxmltree::Node::is_comment)
        .and_then(|comment| comment.text())
        .map_or_else(String::new, |text| text.trim().to_string())
}

/// Puts `content` in the place of a file. Even if the server dies meanwhile, what is there is
/// either the former content or all of the new one.
pub fn replace_file(path: &Path, content: &str) -> std::io::Result<()> {
    let mut temporary = path.as_os_str().to_owned();
    temporary.push(".tmp");
    std::fs::write(&temporary, content)?;
    // Whom the operator has kept from reading the file must not read the new one either.
    #[cfg(unix)]
    if let Ok(former) = std::fs::metadata(path) {
        std::fs::set_permissions(&temporary, former.permissions())?;
    }
    std::fs::rename(&temporary, path)
}

/// C# first-boot behaviour: write the shipped default configuration before loading it.
/// Returns true when the file was created.
pub fn ensure_default_file(path: &Path) -> std::io::Result<bool> {
    if path.exists() {
        return Ok(false);
    }
    if let Some(parent) = path.parent() {
        if !parent.as_os_str().is_empty() {
            std::fs::create_dir_all(parent)?;
        }
    }
    replace_file(path, &TEMPLATE.replace(TEMPLATE_UUID, &new_server_uuid()))?;
    Ok(true)
}

/// Loads config.xml. Settings this server does not act on are skipped. Environment variables of
/// the same name win, as in `Configuration.ProcessEnvironmentalOverrides`.
pub fn apply_file(config: &mut ServerConfig, path: &Path) -> anyhow::Result<()> {
    if !path.exists() {
        return Ok(());
    }
    let xml = std::fs::read_to_string(path)?;
    let document = roxmltree::Document::parse(&xml)?;
    let template = roxmltree::Document::parse(TEMPLATE)?;
    for node in document
        .root_element()
        .children()
        .filter(|n| n.is_element())
    {
        let name = node.tag_name().name();
        let text = node.text().unwrap_or("").trim();
        warn_if_not_used(&template, "config.xml", name, text);
        if config.set(name, text) == Some(false) {
            anyhow::bail!("invalid <{name}> value: {text:?}");
        }
    }
    apply_env(config);
    if config.server_uuid.trim().is_empty() {
        config.server_uuid = new_server_uuid();
    }
    if !config.health_path.starts_with('/') {
        config.health_path = match config.health_path.as_str() {
            "" => "/health".to_string(),
            path => format!("/{path}"),
        };
    }
    if config.override_addresses {
        config.bind = config.ipv4_address.clone();
    }
    // C# `StartServer`: this mode only lasts as long as the players it was made for.
    if config.restriction_mode == RestrictionMode::RejoinOnly {
        config.restriction_mode = RestrictionMode::Normal;
    }
    Ok(())
}

pub fn apply_env(config: &mut ServerConfig) {
    for name in SETTINGS.iter().filter(|name| !TRANSPORT.contains(name)) {
        let Ok(value) = std::env::var(name) else {
            continue;
        };
        // C# reads no enum from the environment.
        if *name == "BasisUserRestrictionMode" {
            continue;
        }
        let secret = ["password", "apikey"].contains(&name.to_ascii_lowercase().as_str());
        let shown = if secret { "<redacted>" } else { &value };
        println!("Applying Environmental Override with Field:{name} Value:{shown}");
        if config.set(name, &value) == Some(false) {
            println!("Could not read the value for {name}. Failed Override.");
        }
    }
}

fn transport_path(config_path: &str) -> PathBuf {
    let folder = Path::new(config_path).parent().unwrap_or(Path::new(""));
    folder.join("transports").join("litenetlib.xml")
}

/// Loads the settings of the transport, from a file next to config.xml that is created first if
/// there is none. A value that cannot be read leaves the default.
pub fn load_transport(config: &mut ServerConfig) -> std::io::Result<()> {
    let path = transport_path(&config.config_path);
    if !path.exists() {
        if let Some(folder) = path.parent() {
            std::fs::create_dir_all(folder)?;
        }
        replace_file(&path, TRANSPORT_TEMPLATE)?;
    }
    let text = std::fs::read_to_string(&path)?;
    let document = roxmltree::Document::parse(&text).map_err(std::io::Error::other)?;
    let template = roxmltree::Document::parse(TRANSPORT_TEMPLATE).map_err(std::io::Error::other)?;
    let nodes = document.root_element().children();
    for node in nodes.filter(roxmltree::Node::is_element) {
        let (name, value) = (node.tag_name().name(), node.text().unwrap_or("").trim());
        warn_if_not_used(&template, "litenetlib.xml", name, value);
        if TRANSPORT.contains(&name) {
            config.set(name, value);
        }
    }
    Ok(())
}

/// The element `tag` of `text` with its value, and the comments in front of it.
fn documented_element<'a>(text: &'a str, tag: &str) -> Option<&'a str> {
    let element = extract_element(text, tag)?;
    let start = element.as_ptr() as usize - text.as_ptr() as usize;
    let mut from = start;
    while text[..from].trim_end().ends_with("-->") {
        from = text[..from].rfind("<!--")?;
    }
    Some(&text[from..start + element.len()])
}

fn extract_element<'a>(text: &'a str, tag: &str) -> Option<&'a str> {
    let start = [format!("<{tag}>"), format!("<{tag} "), format!("<{tag}/")]
        .iter()
        .filter_map(|open| text.find(open.as_str()))
        .min()?;
    let open_end = text[start..].find('>')? + start;
    if text[..open_end].ends_with('/') {
        return Some(&text[start..=open_end]);
    }
    let close = format!("</{tag}>");
    let end = text[open_end..].find(&close)? + open_end + close.len();
    Some(&text[start..end])
}

/// C# `BasisConfigXmlDocs.NeedsUpgrade`: settings a config.xml does not have yet are added with
/// their defaults and explanations. Returns true when the file was upgraded.
pub fn ensure_schema(path: &Path) -> std::io::Result<bool> {
    let Ok(text) = std::fs::read_to_string(path) else {
        return Ok(false);
    };
    let template = roxmltree::Document::parse(TEMPLATE).expect("the template is valid XML");
    let names = template
        .root_element()
        .children()
        .filter(|n| n.is_element());
    let missing: Vec<&str> = names
        .map(|node| node.tag_name().name())
        .filter(|name| extract_element(&text, name).is_none())
        .collect();
    let value = |text: &str, name: &str| {
        let element = extract_element(text, name)?;
        let start = element.find('>')? + 1;
        Some(element[start..].split('<').next()?.trim().to_string())
    };
    let current = value(TEMPLATE, "ConfigVersion").unwrap_or_default();
    let version = value(&text, "ConfigVersion").unwrap_or_default();
    if missing.is_empty() && version == current {
        return Ok(false);
    }
    let Some(close) = text.rfind("</Configuration>") else {
        return Ok(false);
    };
    let mut updated = text[..close].trim_end().to_string();
    for name in missing {
        updated.push_str("\n  ");
        updated.push_str(documented_element(TEMPLATE, name).unwrap_or_default());
    }
    updated.push('\n');
    updated.push_str(&text[close..]);
    if version.parse().unwrap_or(0) < 19 {
        // Defaults that turned out to let one player overload the server.
        for (name, old) in [
            ("MaxLoadedResourcesPerPlayer", "16384"),
            ("MaxSceneRelayMegabitsPerSecondPerPlayer", "0"),
        ] {
            if value(&updated, name).as_deref() == Some(old) {
                let new = value(TEMPLATE, name).unwrap_or_default();
                updated = set_element(&updated, name, &new);
            }
        }
    }
    updated = set_element(&updated, "ConfigVersion", &current);
    replace_file(path, &updated)?;
    Ok(true)
}

impl ServerConfig {
    /// Writes the named settings into their files, leaving everything else in them alone.
    pub fn save(&self, names: &[&str]) -> std::io::Result<()> {
        let values = names
            .iter()
            .filter_map(|name| Some((*name, self.text(name)?)));
        let (transport, own): (Vec<_>, Vec<_>) =
            values.partition(|(name, _)| TRANSPORT.contains(name));
        let own_path = PathBuf::from(&self.config_path);
        for (path, values) in [
            (own_path, own),
            (transport_path(&self.config_path), transport),
        ] {
            if !values.is_empty() {
                let values: Vec<_> = values.iter().map(|(n, v)| (*n, v.as_str())).collect();
                update_values(&path, &values)?;
            }
        }
        Ok(())
    }
}

/// Replace top-level element values in an existing config.xml, preserving
/// comments and unrelated settings. Empty string values are written self-closing.
pub fn update_values(path: &Path, values: &[(&str, &str)]) -> std::io::Result<()> {
    let mut text = std::fs::read_to_string(path)?;
    for (tag, value) in values {
        text = set_element(&text, tag, value);
    }
    replace_file(path, &text)
}

fn xml_escape(value: &str) -> String {
    value
        .replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
        .replace('\'', "&apos;")
}

fn set_element(text: &str, tag: &str, value: &str) -> String {
    let replacement = if value.is_empty() {
        format!("<{tag} />")
    } else {
        format!("<{tag}>{}</{tag}>", xml_escape(value))
    };
    if let Some(element) = extract_element(text, tag) {
        let start = element.as_ptr() as usize - text.as_ptr() as usize;
        let rest = &text[start + element.len()..];
        return format!("{}{replacement}{rest}", &text[..start]);
    }
    match text.rfind("</") {
        Some(close) => format!("{}  {replacement}\n{}", &text[..close], &text[close..]),
        None => text.to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_core_fields() {
        let dir = std::path::PathBuf::from("target")
            .join(format!("basis-rust-config-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("config.xml");
        std::fs::write(
            &path,
            r#"<?xml version="1.0"?>
            <Configuration>
              <SetPort>4400</SetPort>
              <PeerLimit>32</PeerLimit>
              <Password>secret</Password>
              <UseAuth>true</UseAuth>
              <UseAuthIdentity>false</UseAuthIdentity>
              <CompanyName>Acme</CompanyName>
              <ProductName>World</ProductName>
              <HealthCheckPort>10700</HealthCheckPort>
              <HealthPath>status</HealthPath>
              <EnableAvatarReduction>false</EnableAvatarReduction>
              <ServerMotd>hello</ServerMotd>
              <HasFileSupport>false</HasFileSupport>
              <EnableStatistics>false</EnableStatistics>
              <LogConnectionHandshake>true</LogConnectionHandshake>
              <CrashReportingEnabled>false</CrashReportingEnabled>
              <HighQualityDistance>7</HighQualityDistance>
              <MediumQualityDistance>17</MediumQualityDistance>
              <LowQualityDistance>37</LowQualityDistance>
              <AvatarHostingLocked>true</AvatarHostingLocked>
              <VideoClipsLocked>true</VideoClipsLocked>
              <ImageMaxResolutionK>8</ImageMaxResolutionK>
              <VideoClipMaxMegabytes>512</VideoClipMaxMegabytes>
              <VideoClipMaxPerPlayer>7</VideoClipMaxPerPlayer>
            </Configuration>"#,
        )
        .unwrap();

        let mut c = ServerConfig::default();
        apply_file(&mut c, &path).unwrap();
        assert_eq!(c.port, 4400);
        assert_eq!(c.peer_limit, 32);
        assert_eq!(c.password, "secret");
        assert!(c.use_auth);
        assert!(!c.use_auth_identity);
        assert_eq!(c.company_name, "Acme");
        assert_eq!(c.product_name, "World");
        assert_eq!(c.health_port, 10700);
        assert_eq!(c.health_path, "/status");
        assert!(!c.avatar_reduction);
        assert_eq!(c.server_motd, "hello");
        assert!(!c.has_file_support);
        assert!(!c.enable_statistics);
        assert!(c.log_connection_handshake);
        assert!(!c.crash_reporting_enabled);
        assert_eq!(c.high_quality_distance, 7.0);
        assert_eq!(c.medium_quality_distance, 17.0);
        assert_eq!(c.low_quality_distance, 37.0);
        assert!(c.avatar_hosting_locked);
        assert!(c.video_clips_locked);
        assert_eq!(c.image_max_resolution_k, 8);
        assert_eq!(c.video_clip_max_megabytes, 512);
        assert_eq!(c.video_clip_max_per_player, 7);
    }

    #[test]
    fn ensure_default_file_writes_the_csharp_default_schema_once() {
        let path = std::env::current_dir()
            .unwrap()
            .join(format!("basis-config-test-{}.xml", std::process::id()));
        let _ = std::fs::remove_file(&path);
        assert!(ensure_default_file(&path).unwrap());
        let text = std::fs::read_to_string(&path).unwrap();
        assert!(text.contains("<ServerName>Basis Server</ServerName>"));
        assert!(text.contains("<SetPort>4296</SetPort>"));
        assert!(!text.contains("f12d7031c1a34d129273472645ad3c55"));
        assert!(!ensure_default_file(&path).unwrap());
        let _ = std::fs::remove_file(path);
    }

    #[test]
    fn ensure_schema_adds_missing_settings_and_bumps_version() {
        let path = std::env::current_dir()
            .unwrap()
            .join(format!("basis-schema-test-{}.xml", std::process::id()));
        let template = include_str!("../default-config.xml");
        let broken = template
            .replace(
                "<ConfigVersion>20</ConfigVersion>",
                "<ConfigVersion>14</ConfigVersion>",
            )
            .replace("<ServerName>Basis Server</ServerName>\n", "");
        std::fs::write(&path, broken).unwrap();
        assert!(ensure_schema(&path).unwrap());
        let text = std::fs::read_to_string(&path).unwrap();
        assert!(text.contains("<ConfigVersion>20</ConfigVersion>"));
        assert!(text.contains("<ServerName>Basis Server</ServerName>"));
        assert!(!ensure_schema(&path).unwrap());
        let _ = std::fs::remove_file(path);
    }

    #[test]
    fn a_changed_file_takes_the_place_of_the_former() {
        let folder = std::env::temp_dir().join(format!("basis-replace-{}", std::process::id()));
        std::fs::create_dir_all(&folder).unwrap();
        let path = folder.join("config.xml");
        replace_file(&path, "former").unwrap();
        let mut open = std::fs::File::open(&path).unwrap();
        replace_file(&path, "new").unwrap();
        let mut seen = String::new();
        std::io::Read::read_to_string(&mut open, &mut seen).unwrap();
        drop(open);
        assert_eq!(seen, "former", "overwritten while somebody reads it");
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "new");
        assert_eq!(std::fs::read_dir(&folder).unwrap().count(), 1);
        std::fs::remove_dir_all(folder).unwrap();
    }

    #[test]
    fn update_values_preserves_comments_and_updates_self_closing() {
        let path = std::env::current_dir()
            .unwrap()
            .join(format!("basis-update-test-{}.xml", std::process::id()));
        std::fs::write(
            &path,
            "<Configuration>\n  <!-- keep -->\n  <ServerName>Old</ServerName>\n  <ServerMotd />\n</Configuration>\n",
        )
        .unwrap();
        update_values(
            &path,
            &[("ServerName", "New & Name"), ("ServerMotd", "hello")],
        )
        .unwrap();
        let text = std::fs::read_to_string(&path).unwrap();
        assert!(text.contains("keep"));
        assert!(text.contains("<ServerName>New &amp; Name</ServerName>"));
        assert!(text.contains("<ServerMotd>hello</ServerMotd>"));
        let _ = std::fs::remove_file(path);
    }

    #[test]
    fn defaults_match_the_csharp_server() {
        let c = ServerConfig::default();
        assert_eq!(c.peer_limit, 65535);
        assert_eq!(c.port, 4296);
        assert!(c.use_auth);
        assert!(c.use_auth_identity);
        assert!(c.has_file_support);
        assert!(c.enable_statistics);
        assert_eq!(c.health_host, "localhost");
        assert_eq!(c.health_port, 10666);
        assert_eq!(c.high_quality_distance, 10.0);
        assert_eq!(c.medium_quality_distance, 20.0);
        assert_eq!(c.low_quality_distance, 40.0);
        assert_eq!(c.image_max_resolution_k, 4);
        assert_eq!(c.video_clip_max_megabytes, 96);
        assert_eq!(c.video_clip_max_per_player, 3);
        assert!(c.worlds_locked);
    }

    /// Values the server starts with must be the ones the C# server writes into its config.xml.
    #[test]
    fn every_default_equals_the_csharp_file() {
        let defaults = ServerConfig::default();
        let own = roxmltree::Document::parse(TEMPLATE).unwrap();
        let transport = roxmltree::Document::parse(TRANSPORT_TEMPLATE).unwrap();
        for name in SETTINGS {
            if ["ServerUUID", "EnableAvatarReduction"].contains(name) {
                continue;
            }
            let template = if TRANSPORT.contains(name) {
                &transport
            } else {
                &own
            };
            let node = template
                .root_element()
                .children()
                .find(|node| node.has_tag_name(*name))
                .unwrap_or_else(|| panic!("{name} is not a C# setting"));
            let written = node.text().unwrap_or("");
            assert_eq!(defaults.text(name).as_deref(), Some(written), "{name}");
        }
    }

    /// Settings only clients act on. All the server does is to tell them.
    const FOR_CLIENTS: &[&str] = &[
        "VoiceFrameDurationMs",
        "ThirdPersonDisabled",
        "CameraMetadataDisallowMask",
        "MaxMicrophoneRangeMeters",
        "MaxHearingRangeMeters",
        "MinAvatarEyeHeightMeters",
        "MaxAvatarEyeHeightMeters",
        "LocomotionPolicyFields",
        "LocomotionPolicyJumpHeight",
        "LocomotionPolicyWalkSpeed",
        "LocomotionPolicyRunSpeed",
        "LocomotionPolicyGravity",
        "LocomotionPolicyMode",
        "PlayspaceMoverLocked",
        "CilboxLocked",
        "ImagesLocked",
        "EndEffectorIKDisabled",
        "MediaPlayerLocked",
        "CameraCaptureLocked",
        "PropGrabbingLocked",
        "SafeDisplayNamesForced",
        "ExternalLinksLocked",
    ];

    /// The code of all crates without tests, and that of `admin.rs`, which only stores and passes on.
    fn sources() -> (String, String) {
        let (mut code, mut admin) = (String::new(), String::new());
        let crates = Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap();
        let mut folders = vec![crates.to_path_buf()];
        while let Some(folder) = folders.pop() {
            for entry in std::fs::read_dir(folder).unwrap() {
                let path = entry.unwrap().path();
                if path.is_dir() {
                    folders.push(path);
                } else if path.extension().is_some_and(|kind| kind == "rs") {
                    let text = std::fs::read_to_string(&path).unwrap().replace('\r', "");
                    let text = text.split("#[cfg(test)]\nmod tests").next().unwrap();
                    let is_admin = path.ends_with("transport/admin.rs");
                    if is_admin { &mut admin } else { &mut code }.push_str(text);
                }
            }
        }
        (code, admin)
    }

    /// Whether `.field` occurs other than to be assigned to.
    fn is_read(code: &str, field: &str) -> bool {
        code.split(&format!(".{field}")).skip(1).any(|after| {
            let whole = !after.starts_with(|c: char| c.is_alphanumeric() || c == '_');
            whole && (!after.starts_with(" = ") || after.starts_with(" == "))
        })
    }

    #[test]
    fn every_setting_has_an_effect_or_is_listed_as_without() {
        let (code, admin) = sources();
        for (name, field) in SETTINGS.iter().zip(FIELDS) {
            let effect = is_read(&code, field);
            let told = FOR_CLIENTS.contains(name);
            let listed = NOT_USED.iter().any(|(other, _)| other == name);
            assert_eq!(
                [effect, told, listed].iter().filter(|is| **is).count(),
                1,
                "{name}: read by the server {effect}, for clients {told}, without effect {listed}"
            );
            assert!(!told || is_read(&admin, field), "no client is told {name}");
        }
    }

    #[test]
    fn every_csharp_setting_is_used_or_listed_with_a_reason() {
        let own = roxmltree::Document::parse(TEMPLATE).unwrap();
        let transport = roxmltree::Document::parse(TRANSPORT_TEMPLATE).unwrap();
        let names = |document: &roxmltree::Document<'_>| -> Vec<String> {
            let nodes = document.root_element().children();
            let elements = nodes.filter(roxmltree::Node::is_element);
            elements.map(|node| node.tag_name().name().into()).collect()
        };
        let all = [names(&own), names(&transport)].concat();
        for name in &all {
            let used = SETTINGS.contains(&name.as_str());
            let listed = NOT_USED.iter().any(|(other, _)| other == name);
            assert!(used || listed, "{name} is not known");
        }
        for (name, _) in NOT_USED {
            assert!(all.iter().any(|other| other == name), "{name} is gone");
        }
    }

    #[test]
    fn transport_settings_have_their_own_file() {
        let folder = std::env::temp_dir().join(format!("basis-transport-{}", std::process::id()));
        let mut c = ServerConfig {
            config_path: folder.join("config.xml").display().to_string(),
            ..Default::default()
        };
        assert!(ensure_default_file(Path::new(&c.config_path)).unwrap());
        load_transport(&mut c).unwrap();
        assert_eq!(c.connect_cookie_mode, 1);
        c.connect_cookie_mode = 2;
        c.max_spheres = 7;
        c.save(&["ConnectCookieMode", "MaxContentSpheresPerPlayer"])
            .unwrap();
        let mut read = ServerConfig {
            config_path: c.config_path.clone(),
            ..Default::default()
        };
        apply_file(&mut read, Path::new(&c.config_path)).unwrap();
        assert_eq!((read.max_spheres, read.connect_cookie_mode), (7, 1));
        load_transport(&mut read).unwrap();
        assert_eq!(read.connect_cookie_mode, 2);
        assert!(!description("ConnectCookieMode").is_empty());
        std::fs::remove_dir_all(folder).unwrap();
    }

    #[test]
    fn upgrades_replace_unsafe_defaults_and_keep_the_rest() {
        let path = std::env::current_dir()
            .unwrap()
            .join(format!("basis-upgrade-test-{}.xml", std::process::id()));
        std::fs::write(
            &path,
            "<Configuration>\n  <ConfigVersion>18</ConfigVersion>\n  <PeerLimit>7</PeerLimit>\n  \
             <MaxLoadedResourcesPerPlayer>16384</MaxLoadedResourcesPerPlayer>\n</Configuration>\n",
        )
        .unwrap();
        assert!(ensure_schema(&path).unwrap());
        let mut c = ServerConfig::default();
        apply_file(&mut c, &path).unwrap();
        assert_eq!(c.peer_limit, 7);
        assert_eq!(c.max_loaded_resources_per_player, 4096);
        let text = std::fs::read_to_string(&path).unwrap();
        assert!(text.contains("Display name shown as the row title"));
        assert!(!ensure_schema(&path).unwrap());
        let _ = std::fs::remove_file(path);
    }

    #[test]
    fn descriptions_come_from_the_file() {
        assert!(description("MaxPendingLogins").starts_with("Logins the whole server"));
        assert!(description("ImageCacheEnabled").is_empty());
    }
}
