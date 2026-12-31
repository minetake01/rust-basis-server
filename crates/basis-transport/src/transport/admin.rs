//! Requests on the admin channel and the server-wide state they change: a port of C#
//! `BasisPlayerModeration` and of the `Security/*Manager` classes it uses.

use super::*;
use basis_config::RestrictionMode;
use basis_protocol::dotnet::{boolean, float, sanitize_display_name, truncate};

macro_rules! modes {
    ($($name:ident)*) => {
        /// C# `AdminRequestMode`, in wire order.
        #[allow(dead_code, clippy::enum_variant_names)]
        #[derive(Debug, Clone, Copy, PartialEq, Eq)]
        #[repr(u8)]
        pub(super) enum Mode {
            $($name,)*
        }

        const MODES: &[Mode] = &[$(Mode::$name),*];
    };
}

modes! {
    Ban Kick IpAndBan Message MessageAll UnBanIP UnBan TeleportAll TeleportPlayer GetPermissions
    SetUserGroup SetUserNode SetGroupNode CreateGroup DeleteGroup SetGroupParent
    EnableAnnounceMode DisableAnnounceMode GlobalToggleAvatars GlobalToggleProps
    GlobalToggleWorlds GlobalGetLockState GlobalGetHeadlessAudioState SetGlobalHeadlessAudio
    GlobalGetHeadlessDisallowState SetGlobalHeadlessDisallow SetGlobalOpusPacketLoss
    GlobalGetOpusPacketLossState SetUserOpusBitrate UserOpusBitrateOverride
    SetGlobalOpusFrameDuration GlobalGetOpusFrameDurationState SetServerName SetServerMotd
    SetAllowlistMode AddAllowlist RemoveAllowlist GlobalToggleServers GlobalToggleThirdPerson
    AddDefaultLibraryItem RemoveDefaultLibraryItem GlobalToggleAdditionalAvatarDataLock
    SetGlobalCameraPolicy GlobalGetCrashReportState SetGlobalCrashReporting
    GlobalGetAudioRangeLimits SetGlobalAudioRangeLimits RequestAllLogs LogBundleBegin
    LogBundleChunk LogBundleEnd ClearAllScenes DeleteAllLogs GlobalTogglePlayspaceMover
    GlobalToggleDirectConnect GlobalGetAvatarScaleLimits SetGlobalAvatarScaleLimits
    GlobalGetResourceLimits SetGlobalResourceLimits GlobalToggleCilbox GlobalToggleImages
    SetFullQualityBroadcast SetGlobalReductionSettings GlobalGetReductionSettings
    SetGlobalOpusBitrate GlobalGetOpusBitrateState GlobalToggleEndEffectorIK
    GlobalToggleTextChat GlobalToggleVoiceChat GlobalToggleMediaPlayer GlobalToggleCameraCapture
    GlobalTogglePropGrabbing GlobalToggleSafeDisplayNames ForceAvatar ForceAvatarApply
    ForceAvatarAll SetLocomotionOverride LocomotionOverrideApply SetLocomotionOverrideAll
    SetGlobalImageBandwidth GlobalGetImageBandwidth SetGlobalPeerLimit GlobalGetPeerLimit
    SetVoiceMute SetTextMute MuteStateApply QueryPermission QueryPermissionResult
    EnableShoutMode DisableShoutMode SetGlobalLocomotionPolicy GlobalGetLocomotionPolicy
    GlobalToggleGifs RenamePlayer GetMuteState MuteStateResult GlobalToggleContentRemoval
    GlobalToggleExternalLinks GetProtectionSettings GlobalGetProtectionSettings
    SetProtectionSettings GlobalToggleAvatarHosting GlobalToggleVideoClips
    SetGlobalImageMaxResolution SetGlobalVideoClipMaxSize SetGlobalVideoClipMaxPerPlayer
    GetAllowlist AllowlistResult AddAllowlistEveryone GlobalToggleKeepSharedMediaOnLeave
    GlobalToggleAvatarShareRequests
}

pub(super) const PROTECTION: &str = "basis.protection";
pub(super) const GLOBAL_LOCK: &str = "basis.moderation.globallock";
const CONFIGURATION: &str = "basis.configuration";
const ALLOWLIST: &str = "basis.moderation.whitelist";
const ANNOUNCE: &str = "basis.moderation.announce";

/// `None` for what only the server sends.
fn required_permission(mode: Mode) -> Option<&'static str> {
    use Mode::*;
    Some(match mode {
        Ban => "basis.moderation.ban",
        Kick => "basis.moderation.kick",
        IpAndBan => "basis.moderation.ipban",
        UnBan => "basis.moderation.unban",
        UnBanIP => "basis.moderation.unbanip",
        Message => "basis.moderation.message",
        MessageAll => "basis.moderation.messageall",
        TeleportAll | TeleportPlayer => "basis.moderation.teleport",
        EnableAnnounceMode | DisableAnnounceMode | EnableShoutMode | DisableShoutMode => ANNOUNCE,
        SetFullQualityBroadcast => "basis.moderation.fullqualitybroadcast",
        SetVoiceMute | SetTextMute | GetMuteState => "basis.moderation.mute",
        RenamePlayer => "basis.moderation.rename",
        ForceAvatar | ForceAvatarAll => "basis.moderation.forceavatar",
        SetLocomotionOverride | SetLocomotionOverrideAll => "basis.moderation.locomotion",
        SetGlobalHeadlessAudio => "basis.moderation.headlessaudio",
        SetUserOpusBitrate | SetGlobalOpusFrameDuration | SetGlobalOpusBitrate => {
            "basis.moderation.opusbitrate"
        }
        GetPermissions => "basis.permissions.view",
        SetUserGroup | SetUserNode | SetGroupNode | CreateGroup | DeleteGroup | SetGroupParent => {
            "basis.permissions.edit"
        }
        SetServerName
        | SetServerMotd
        | SetAllowlistMode
        | SetGlobalPeerLimit
        | AddDefaultLibraryItem
        | RemoveDefaultLibraryItem
        | GetProtectionSettings
        | SetProtectionSettings => CONFIGURATION,
        AddAllowlist | RemoveAllowlist | GetAllowlist | AddAllowlistEveryone => ALLOWLIST,
        RequestAllLogs | DeleteAllLogs => "basis.admin.logs",
        SetGlobalCameraPolicy
        | SetGlobalCrashReporting
        | SetGlobalAudioRangeLimits
        | SetGlobalImageMaxResolution
        | SetGlobalVideoClipMaxSize
        | SetGlobalVideoClipMaxPerPlayer
        | SetGlobalAvatarScaleLimits
        | SetGlobalLocomotionPolicy
        | SetGlobalResourceLimits
        | SetGlobalReductionSettings
        | SetGlobalImageBandwidth
        | SetGlobalHeadlessDisallow
        | SetGlobalOpusPacketLoss => GLOBAL_LOCK,
        toggle if lock_of(toggle).is_some() => GLOBAL_LOCK,
        _ => return None,
    })
}

/// How a toggle is announced.
enum Notice {
    /// "{} loading has been globally ..."
    Loading(&'static str),
    /// "{} has been globally ..."
    Feature(&'static str),
    /// Like `Feature`, but on means enabled.
    Protection(&'static str),
    /// The admin and the others are told differently.
    Movement(&'static str, &'static str),
    Stripping,
}

struct Lock {
    setting: &'static str,
    value: fn(&mut ServerConfig) -> &mut bool,
    notice: Notice,
}

fn lock_of(mode: Mode) -> Option<Lock> {
    use Notice::*;
    macro_rules! lock {
        ($setting:literal, $field:ident, $notice:expr) => {
            Lock {
                setting: $setting,
                value: |config| &mut config.$field,
                notice: $notice,
            }
        };
    }
    Some(match mode {
        Mode::GlobalToggleAvatars => lock!("AvatarsLocked", avatars_locked, Loading("Avatar")),
        Mode::GlobalToggleProps => lock!("PropsLocked", props_locked, Loading("Prop")),
        Mode::GlobalToggleWorlds => lock!("WorldsLocked", worlds_locked, Loading("World")),
        Mode::GlobalToggleServers => {
            lock!("ServersLocked", servers_locked, Loading("Server share"))
        }
        Mode::GlobalToggleImages => lock!("ImagesLocked", images_locked, Loading("Shared image")),
        Mode::GlobalToggleThirdPerson => lock!(
            "ThirdPersonDisabled",
            third_person_disabled,
            Feature("The third-person camera")
        ),
        Mode::GlobalToggleAdditionalAvatarDataLock => lock!(
            "AdditionalAvatarDataLock",
            additional_avatar_data_lock,
            Stripping
        ),
        Mode::GlobalTogglePlayspaceMover => lock!(
            "PlayspaceMoverLocked",
            playspace_mover_locked,
            Movement("Playspace mover is", "The playspace mover has")
        ),
        Mode::GlobalToggleDirectConnect => lock!(
            "DirectConnectLocked",
            direct_connect_locked,
            Movement(
                "Direct connections are",
                "Direct (peer-to-peer) connections have"
            )
        ),
        Mode::GlobalToggleCilbox => {
            lock!("CilboxLocked", cilbox_locked, Feature("Avatar Cilbox code"))
        }
        Mode::GlobalToggleEndEffectorIK => lock!(
            "EndEffectorIKDisabled",
            end_effector_ik_disabled,
            Feature("Remote end-effector IK")
        ),
        Mode::GlobalToggleTextChat => {
            lock!("TextChatLocked", text_chat_locked, Feature("Text chat"))
        }
        Mode::GlobalToggleVoiceChat => {
            lock!("VoiceChatLocked", voice_chat_locked, Feature("Voice chat"))
        }
        Mode::GlobalToggleMediaPlayer => lock!(
            "MediaPlayerLocked",
            media_player_locked,
            Feature("Media players")
        ),
        Mode::GlobalToggleCameraCapture => lock!(
            "CameraCaptureLocked",
            camera_capture_locked,
            Feature("Camera capture")
        ),
        Mode::GlobalTogglePropGrabbing => lock!(
            "PropGrabbingLocked",
            prop_grabbing_locked,
            Feature("Prop grabbing")
        ),
        Mode::GlobalToggleSafeDisplayNames => lock!(
            "SafeDisplayNamesForced",
            safe_display_names_forced,
            Protection("Safe display names")
        ),
        Mode::GlobalToggleGifs => lock!("GifsLocked", gifs_locked, Feature("GIF animation")),
        Mode::GlobalToggleContentRemoval => lock!(
            "ContentRemovalLocked",
            content_removal_locked,
            Feature("Removing other players' content")
        ),
        Mode::GlobalToggleExternalLinks => lock!(
            "ExternalLinksLocked",
            external_links_locked,
            Feature("Opening web pages from worlds and props")
        ),
        Mode::GlobalToggleAvatarHosting => lock!(
            "AvatarHostingLocked",
            avatar_hosting_locked,
            Feature("Sharing local avatars through the server")
        ),
        Mode::GlobalToggleVideoClips => lock!(
            "VideoClipsLocked",
            video_clips_locked,
            Feature("Sharing video clips")
        ),
        Mode::GlobalToggleAvatarShareRequests => lock!(
            "AvatarShareRequestsLocked",
            avatar_share_requests_locked,
            Feature("Asking others to share their avatar")
        ),
        Mode::GlobalToggleKeepSharedMediaOnLeave => lock!(
            "KeepSharedMediaOnLeave",
            keep_shared_media_on_leave,
            Protection("Keeping shared images and clips after their sharer leaves")
        ),
        _ => return None,
    })
}

/// C# `BasisServerProtectionSettings`: setting, group, least and greatest value, whole numbers.
type Protection = (&'static str, &'static str, f64, f64, bool);
const PROTECTION_SETTINGS: &[Protection] = &[
    (
        "ConnectAttemptsPerAddressPerSecond",
        "LiteNetLib",
        0.0,
        1e4,
        false,
    ),
    (
        "ConnectAttemptBurstPerAddress",
        "LiteNetLib",
        1.0,
        1e5,
        true,
    ),
    ("ConnectCookieMode", "LiteNetLib", 0.0, 2.0, true),
    (
        "ConnectCookieAutoRequestsPerSecond",
        "LiteNetLib",
        0.0,
        1e6,
        true,
    ),
    (
        "MaxHeldFragmentMegabytesPerPeer",
        "LiteNetLib",
        0.0,
        2047.0,
        true,
    ),
    (
        "MaxQueuedReliableMegabytesPerPeer",
        "LiteNetLib",
        0.0,
        1_048_576.0,
        true,
    ),
    ("ShutdownLingerMs", "LiteNetLib", 0.0, 6e5, true),
    ("MaxPendingLoginsPerAddress", "Logins", 0.0, 4096.0, true),
    ("MaxPendingLogins", "Logins", 0.0, 65535.0, true),
    (
        "MaxSceneRelayMegabitsPerSecondPerPlayer",
        "Relays",
        0.0,
        1e5,
        true,
    ),
    (
        "MaxAvatarRelayMegabitsPerSecondPerPlayer",
        "Relays",
        0.0,
        1e5,
        true,
    ),
    ("MaxRelayPayloadBytes", "Relays", 0.0, 67_108_864.0, true),
    (
        "AvatarChangesPerSecondPerPlayer",
        "Rate limits",
        0.0,
        1e3,
        false,
    ),
    ("AvatarChangeBurstPerPlayer", "Rate limits", 0.0, 1e5, true),
    (
        "OwnershipRequestsPerSecondPerPlayer",
        "Rate limits",
        0.0,
        1e5,
        false,
    ),
    (
        "OwnershipRequestBurstPerPlayer",
        "Rate limits",
        0.0,
        1e6,
        true,
    ),
    (
        "LoadResourcesPerSecondPerPlayer",
        "Rate limits",
        0.0,
        1e4,
        false,
    ),
    ("LoadResourceBurstPerPlayer", "Rate limits", 0.0, 1e6, true),
    (
        "StateChangesPerSecondPerPlayer",
        "Rate limits",
        0.0,
        1e3,
        false,
    ),
    ("StateChangeBurstPerPlayer", "Rate limits", 0.0, 1e5, true),
    (
        "CameraEventsPerSecondPerPlayer",
        "Rate limits",
        0.0,
        1e3,
        false,
    ),
    ("CameraEventBurstPerPlayer", "Rate limits", 0.0, 1e5, true),
    ("MaxOwnershipEntries", "Per-player caps", 0.0, 1e6, true),
    (
        "MaxLoadedResourcesPerPlayer",
        "Per-player caps",
        1.0,
        1e6,
        true,
    ),
    (
        "MaxNetworkIdsPerPlayer",
        "Per-player caps",
        1.0,
        65536.0,
        true,
    ),
    ("MaxResourceIdLength", "Per-player caps", 0.0, 65535.0, true),
    (
        "MaxResourcePasswordLength",
        "Per-player caps",
        0.0,
        65535.0,
        true,
    ),
    (
        "MaxResourceUrlLength",
        "Per-player caps",
        0.0,
        65535.0,
        true,
    ),
    (
        "CrashReportsPerSecondPerPlayer",
        "Error reports",
        0.0,
        1e3,
        false,
    ),
    ("CrashReportBurstPerPlayer", "Error reports", 0.0, 1e5, true),
    (
        "MaxCrashReportKilobytesPerPlayer",
        "Error reports",
        1.0,
        1_048_576.0,
        true,
    ),
    (
        "MaxCrashReportFolderMegabytes",
        "Error reports",
        1.0,
        1_048_576.0,
        true,
    ),
    (
        "MaxCrashReportDecompressedKilobytes",
        "Error reports",
        1.0,
        1024.0,
        true,
    ),
    ("RepeatedLogIntervalSeconds", "Logging", 0.0, 3600.0, true),
    (
        "ScreenShareMaxKilobitsPerSecond",
        "Screen share",
        500.0,
        1e5,
        true,
    ),
    (
        "ScreenShareEgressMegabitsPerSecond",
        "Screen share",
        0.0,
        1e5,
        true,
    ),
    (
        "ScreenShareMaxConcurrent",
        "Screen share",
        0.0,
        1024.0,
        true,
    ),
    (
        "AvatarHostMaxMegabytes",
        "Local avatar sharing",
        0.0,
        4096.0,
        true,
    ),
    (
        "AvatarHostCacheMegabytes",
        "Local avatar sharing",
        0.0,
        65536.0,
        true,
    ),
];

const CAPABILITY_PROTECTION_SETTINGS: u8 = 2;

/// C# `BasisProtectionSettings.Humanize`: "MaxPendingLogins" becomes "Max Pending Logins".
fn humanize(name: &str) -> String {
    let chars: Vec<char> = name.chars().collect();
    let mut out = String::new();
    for (index, c) in chars.iter().enumerate() {
        let after_upper = index > 0 && chars[index - 1].is_uppercase();
        let before_lower = chars.get(index + 1).is_some_and(|next| next.is_lowercase());
        if index > 0 && c.is_uppercase() && (!after_upper || before_lower) {
            out.push(' ');
        }
        out.push(*c);
    }
    out
}

/// Brings settings into the range C# allows, as its managers do at startup and on every change.
pub(super) fn sanitize(c: &mut ServerConfig) {
    let or = |value: f32, bad: bool, fallback: f32| if bad { fallback } else { value };
    for meters in [
        &mut c.max_microphone_range_meters,
        &mut c.max_hearing_range_meters,
    ] {
        *meters = or(*meters, *meters <= 0.0, 25.0);
    }
    let (low, high) = (
        c.min_avatar_eye_height_meters,
        c.max_avatar_eye_height_meters,
    );
    let low = or(low, !low.is_finite() || low <= 0.0, 0.1).max(0.01);
    let high = or(high, !high.is_finite() || high <= 0.0, 100.0).min(1000.0);
    c.min_avatar_eye_height_meters = low;
    c.max_avatar_eye_height_meters = high.max(low);

    c.locomotion_fields &= 31;
    for (value, fallback) in [
        (&mut c.locomotion_jump_height, 1.0),
        (&mut c.locomotion_walk_speed, 2.5),
        (&mut c.locomotion_run_speed, 4.0),
    ] {
        *value = or(*value, !value.is_finite(), fallback).clamp(0.0, 1000.0);
    }
    let gravity = c.locomotion_gravity;
    c.locomotion_gravity = or(gravity, !gravity.is_finite(), -9.81).clamp(-1000.0, 0.0);
    if c.locomotion_mode > 2 {
        c.locomotion_mode = 0;
    }

    if c.max_spheres < 1 {
        c.max_spheres = 32;
    }
    c.max_spheres = c.max_spheres.min(4096);
    c.sphere_leave_timeout = c.sphere_leave_timeout.clamp(0, 86400);
    c.sphere_deletion_timer = c.sphere_deletion_timer.clamp(0, 86400);
    c.image_max_resolution_k = c.image_max_resolution_k.clamp(1, 16);
    c.video_clip_max_megabytes = c.video_clip_max_megabytes.clamp(16, 1024);
    c.video_clip_max_per_player = c.video_clip_max_per_player.clamp(1, 16);
}

fn frame_duration(milliseconds: i32) -> u8 {
    if milliseconds == 40 {
        40
    } else {
        20
    }
}

/// The range of the Opus encoder; zero means "not set".
fn bitrate(bps: i32) -> i32 {
    if bps <= 0 {
        0
    } else {
        bps.clamp(6_000, 510_000)
    }
}

fn message(mode: Mode) -> Writer {
    let mut w = Writer::new();
    w.put_u8(mode as u8);
    w
}

fn text(mode: Mode, text: &str) -> Vec<u8> {
    let mut w = message(mode);
    w.put_string(text);
    w.into_vec()
}

/// The movement values of a request, relayed unread, and their first byte: the fields they set.
fn movement(r: &mut Reader<'_>) -> Result<(u8, Vec<u8>), String> {
    let values = r.get_bytes(18)?;
    Ok((values[0], values.to_vec()))
}

const PEER_LIMIT_MAX: i32 = u16::MAX as i32;

impl Server {
    /// Messages a player gets on arrival, in the order C# sends them.
    pub(super) fn send_admin_state(&mut self, to: SocketAddr) {
        use Mode::*;
        let Some(peer) = self.peers.get(&to) else {
            return;
        };
        let (id, did) = (peer.id, peer.did.clone());
        let mut messages: Vec<Vec<u8>> = [
            GlobalGetLockState,
            GlobalGetHeadlessAudioState,
            GlobalGetHeadlessDisallowState,
            GlobalGetOpusPacketLossState,
            GlobalGetOpusFrameDurationState,
        ]
        .map(|mode| self.state(mode))
        .into();
        messages.push(self.bitrate_override(id));
        messages.extend(
            [
                GlobalGetOpusBitrateState,
                GlobalGetCrashReportState,
                GlobalGetAudioRangeLimits,
                GlobalGetAvatarScaleLimits,
                GlobalGetLocomotionPolicy,
                GlobalGetResourceLimits,
                GlobalGetReductionSettings,
                GlobalGetImageBandwidth,
                GlobalGetPeerLimit,
            ]
            .map(|mode| self.state(mode)),
        );
        if self.is_protection_editor(to) {
            messages.push(self.state(GlobalGetProtectionSettings));
        }
        if self.is_verified(to) && self.mutes.state(&did) != (false, false) {
            messages.push(self.mute_state(&did));
        }
        for (mode, players) in [
            (EnableAnnounceMode, &self.announce_mode),
            (EnableShoutMode, &self.shout_mode),
        ] {
            for player in players {
                let mut w = message(mode);
                w.put_u16(*player);
                w.put_u16(*player);
                messages.push(w.into_vec());
            }
        }
        for message in messages {
            self.send_reliable(to, ADMIN_CHANNEL, &message);
        }
    }

    /// The message that tells clients one of the `GlobalGet...` states.
    fn state(&self, mode: Mode) -> Vec<u8> {
        let c = &self.config;
        let mut w = message(mode);
        match mode {
            Mode::GlobalGetLockState => {
                for locked in [
                    c.avatars_locked,
                    c.props_locked,
                    c.worlds_locked,
                    c.servers_locked,
                    c.third_person_disabled,
                    c.additional_avatar_data_lock,
                ] {
                    w.put_bool(locked);
                }
                w.put_u8(c.camera_metadata_mask);
                w.put_u8(c.restriction_mode as u8);
                for locked in [
                    c.playspace_mover_locked,
                    c.direct_connect_locked,
                    c.cilbox_locked,
                    c.images_locked,
                    c.end_effector_ik_disabled,
                    c.text_chat_locked,
                    c.voice_chat_locked,
                    c.media_player_locked,
                    c.camera_capture_locked,
                    c.prop_grabbing_locked,
                    c.safe_display_names_forced,
                    c.gifs_locked,
                    c.content_removal_locked,
                    c.external_links_locked,
                    c.avatar_hosting_locked,
                    c.video_clips_locked,
                ] {
                    w.put_bool(locked);
                }
                w.put_u8(c.image_max_resolution_k as u8);
                w.put_u16(c.video_clip_max_megabytes as u16);
                w.put_u8(c.video_clip_max_per_player as u8);
                w.put_bool(c.keep_shared_media_on_leave);
                w.put_bool(c.avatar_share_requests_locked);
            }
            Mode::GlobalGetHeadlessAudioState => w.put_bool(self.headless_audio_off),
            Mode::GlobalGetHeadlessDisallowState => w.put_bool(c.disallow_headless),
            Mode::GlobalGetOpusPacketLossState => w.put_u8(self.opus_packet_loss),
            Mode::GlobalGetOpusFrameDurationState => w.put_u8(self.opus_frame_duration),
            Mode::GlobalGetOpusBitrateState => w.put_i32(self.opus_global_bitrate),
            Mode::GlobalGetCrashReportState => w.put_bool(c.crash_reporting_enabled),
            Mode::GlobalGetAudioRangeLimits => {
                w.put_f32(c.max_microphone_range_meters);
                w.put_f32(c.max_hearing_range_meters);
            }
            Mode::GlobalGetAvatarScaleLimits => {
                w.put_f32(c.min_avatar_eye_height_meters);
                w.put_f32(c.max_avatar_eye_height_meters);
            }
            Mode::GlobalGetLocomotionPolicy => {
                w.put_u8(c.locomotion_fields);
                w.put_f32(c.locomotion_jump_height);
                w.put_f32(c.locomotion_walk_speed);
                w.put_f32(c.locomotion_run_speed);
                w.put_f32(c.locomotion_gravity);
                w.put_u8(c.locomotion_mode);
            }
            Mode::GlobalGetResourceLimits => {
                w.put_i32(c.max_spheres);
                w.put_i32(c.sphere_leave_timeout);
                w.put_i32(c.sphere_deletion_timer);
            }
            Mode::GlobalGetReductionSettings => {
                w.put_i32(c.reduction_interval);
                w.put_i32(c.reduction_base);
                w.put_f32(c.reduction_rate);
                w.put_f32(c.reduction_slowest);
                w.put_f32(c.high_quality_distance);
                w.put_f32(c.medium_quality_distance);
                w.put_f32(c.low_quality_distance);
                w.put_bool(c.bundle_compression);
                w.put_i32(c.bundle_min_messages);
                w.put_i32(c.bundle_min_bytes);
                w.put_bool(c.bsr_profiling);
                w.put_bool(c.bundle_zstd);
                w.put_bool(c.bundle_zstd_deltas);
                w.put_i32(c.bundle_zstd_level);
                w.put_i32(c.bundle_zstd_max_shed);
            }
            Mode::GlobalGetImageBandwidth => {
                w.put_i32(c.image_egress_mbps);
                w.put_i32(c.image_download_mbps);
                w.put_i32(c.image_enforcement_percent);
            }
            Mode::GlobalGetPeerLimit => w.put_i32(c.peer_limit as i32),
            Mode::GlobalGetProtectionSettings => {
                w.put_u16(PROTECTION_SETTINGS.len() as u16);
                for &(name, group, low, high, whole) in PROTECTION_SETTINGS {
                    w.put_string(name);
                    w.put_string(group);
                    w.put_string(&humanize(name));
                    w.put_string(&basis_config::description(name));
                    w.put_bool(whole);
                    w.put_f64(low);
                    w.put_f64(high);
                    let value: f32 = c.text(name).and_then(|v| v.parse().ok()).unwrap_or(0.0);
                    w.put_f64(f64::from(value));
                }
            }
            other => unreachable!("{other:?} is not a state"),
        }
        w.into_vec()
    }

    fn broadcast_state(&mut self, mode: Mode) {
        let state = self.state(mode);
        self.broadcast_reliable_all(ADMIN_CHANNEL, &state);
    }

    fn bitrate_override(&self, player: u16) -> Vec<u8> {
        let own = self.opus_user_bitrates.get(&player).copied();
        let mut w = message(Mode::UserOpusBitrateOverride);
        w.put_i32(own.unwrap_or(self.opus_global_bitrate));
        w.into_vec()
    }

    fn mute_state(&self, uuid: &str) -> Vec<u8> {
        let (voice, chat) = self.mutes.state(uuid);
        let mut w = message(Mode::MuteStateApply);
        w.put_bool(voice);
        w.put_bool(chat);
        w.into_vec()
    }

    fn is_protection_editor(&self, addr: SocketAddr) -> bool {
        let capable = |peer: &Peer| peer.capabilities & CAPABILITY_PROTECTION_SETTINGS != 0;
        self.peers.get(&addr).is_some_and(capable) && self.may(addr, CONFIGURATION)
    }

    /// C# `BasisRejoinLockManager.IsStaff`: these players get in however the server is locked.
    pub(super) fn is_staff(&self, uuid: &str) -> bool {
        let rights = self.permissions.effective(uuid);
        rights.has(CONFIGURATION) || rights.has(ALLOWLIST)
    }

    fn is_protected(&self, uuid: &str) -> bool {
        self.permissions.effective(uuid).has(PROTECTION)
    }

    /// Tells one player something; C# `SendBackMessage`.
    pub(super) fn send_back(&mut self, to: SocketAddr, words: &str) {
        if !words.is_empty() {
            self.send_reliable(to, ADMIN_CHANNEL, &text(Mode::Message, words));
        }
    }

    /// To be called whenever a setting has changed.
    pub(super) fn save_settings(&self, names: &[&str]) {
        let limit = self.config.peer_limit;
        self.shown_peer_limit.store(limit, Ordering::Relaxed);
        if let Ok(mut name) = self.shown_name.lock() {
            name.clone_from(&self.config.server_name);
        }
        if let Err(e) = self.config.save(names) {
            error!("Failed to persist server configuration: {e}");
        }
    }

    pub(super) fn handle_admin_request(
        &mut self,
        from: SocketAddr,
        payload: &[u8],
    ) -> Result<(), String> {
        let mut r = Reader::new(payload);
        if !self.is_verified(from) {
            self.send_back(from, "UUID not found");
            return Ok(());
        }
        let me = self.peers[&from].id;
        // C# reads an empty request as the first mode.
        let Some(&mode) = MODES.get(usize::from(r.get_u8().unwrap_or(0))) else {
            return Ok(());
        };
        if mode == Mode::QueryPermission {
            return self.query_permission(from, &mut r);
        }
        let Some(node) = required_permission(mode) else {
            return Ok(());
        };
        // Everybody may leave their own announce or shout mode.
        let release = matches!(mode, Mode::DisableAnnounceMode | Mode::DisableShoutMode);
        let own_mode = release && r.clone().get_u16()? == me;
        if !own_mode && !self.may(from, node) {
            let node = if mode == Mode::GetPermissions {
                "view"
            } else {
                node
            };
            self.send_back(from, &format!("No permission: {node}"));
            return Ok(());
        }
        if let Some(lock) = lock_of(mode) {
            self.toggle_lock(from, &lock);
            return Ok(());
        }
        let reply = match mode {
            Mode::Ban | Mode::Kick | Mode::IpAndBan => {
                let (uuid, reason) = (r.get_string()?, r.get_string()?);
                self.expel(mode, &uuid, &reason)
            }
            Mode::UnBan | Mode::UnBanIP => {
                let who = r.get_string()?;
                let lifted = if mode == Mode::UnBan {
                    self.bans.unban(&who)
                } else {
                    self.bans.unban_ip(&who)
                };
                if lifted {
                    self.save_bans();
                }
                if lifted { "Unbanned" } else { "Failed" }.to_string()
            }
            Mode::Message => {
                if let Some(target) = self.player(r.get_u16()?) {
                    self.send_back(target, &r.get_string()?);
                }
                return Ok(());
            }
            Mode::MessageAll => {
                let notice = text(mode, &r.get_string()?);
                self.broadcast_except(from, ADMIN_CHANNEL, &notice);
                return Ok(());
            }
            Mode::TeleportAll => {
                let mut w = message(mode);
                w.put_u16(r.get_u16()?);
                self.broadcast_except(from, ADMIN_CHANNEL, w.as_slice());
                return Ok(());
            }
            Mode::TeleportPlayer => {
                if let Some(target) = self.player(r.get_u16()?) {
                    let mut w = message(mode);
                    w.put_u16(me);
                    self.send_reliable(target, ADMIN_CHANNEL, w.as_slice());
                }
                return Ok(());
            }
            Mode::EnableAnnounceMode
            | Mode::DisableAnnounceMode
            | Mode::EnableShoutMode
            | Mode::DisableShoutMode => {
                let target = r.get_u16()?;
                let players = match mode {
                    Mode::EnableAnnounceMode | Mode::DisableAnnounceMode => &mut self.announce_mode,
                    _ => &mut self.shout_mode,
                };
                if release {
                    players.remove(&target);
                } else {
                    players.insert(target);
                }
                let mut w = message(mode);
                w.put_u16(target);
                w.put_u16(me);
                self.broadcast_reliable_all(ADMIN_CHANNEL, w.as_slice());
                return Ok(());
            }
            Mode::SetFullQualityBroadcast => {
                let (target, enable) = (r.get_u16()?, r.get_bool()?);
                if enable {
                    self.full_quality.insert(target);
                } else {
                    self.full_quality.remove(&target);
                }
                let state = if enable { "ENABLED" } else { "DISABLED" };
                format!("Full-quality broadcast {state} for player {target}.")
            }
            Mode::SetVoiceMute | Mode::SetTextMute => {
                let (uuid, muted) = (r.get_string()?, r.get_bool()?);
                let reply = self.mute(&uuid, mode == Mode::SetVoiceMute, muted);
                self.send_back(from, &reply);
                self.report_mutes(from, &uuid);
                return Ok(());
            }
            Mode::GetMuteState => {
                let uuid = r.get_string()?;
                self.report_mutes(from, &uuid);
                return Ok(());
            }
            Mode::RenamePlayer => {
                let (target, name) = (r.get_u16()?, r.get_string()?);
                self.rename(from, target, &name)
            }
            Mode::ForceAvatar | Mode::ForceAvatarAll => {
                let target = match mode {
                    Mode::ForceAvatar => Some(r.get_u16()?),
                    _ => None,
                };
                let (url, password) = (r.get_string()?, r.get_string()?);
                let source = r.get_u8()?;
                let mut w = message(Mode::ForceAvatarApply);
                w.put_u16(me);
                w.put_string(&url);
                w.put_string(&password);
                w.put_u8(source);
                if url.is_empty() {
                    "Avatar url invalid".to_string()
                } else if let Some(target) = target {
                    // C# makes no exception for one's own protection here.
                    match self.apply_to(from, target, false, w.as_slice()) {
                        Err(refusal) => refusal,
                        Ok(()) => format!("Avatar forced on player {target}."),
                    }
                } else {
                    let count = self.apply_to_others(from, w.as_slice());
                    format!("Avatar forced on {count}")
                }
            }
            Mode::SetLocomotionOverride | Mode::SetLocomotionOverrideAll => {
                let target = match mode {
                    Mode::SetLocomotionOverride => Some(r.get_u16()?),
                    _ => None,
                };
                let (fields, values) = movement(&mut r)?;
                let mut w = message(Mode::LocomotionOverrideApply);
                w.put_u16(me);
                w.put_bytes(&values);
                let clear = fields == 0;
                if let Some(target) = target {
                    let verb = if clear { "cleared on" } else { "applied to" };
                    match self.apply_to(from, target, true, w.as_slice()) {
                        Err(refusal) => refusal,
                        Ok(()) => format!("Locomotion override {verb} player {target}."),
                    }
                } else {
                    let verb = if clear { "cleared on" } else { "applied to" };
                    let count = self.apply_to_others(from, w.as_slice());
                    format!("Locomotion override {verb} {count}")
                }
            }
            Mode::GetPermissions => {
                let snapshot = self.permission_snapshot();
                self.send_reliable(from, ADMIN_CHANNEL, &snapshot);
                return Ok(());
            }
            Mode::SetUserGroup
            | Mode::SetUserNode
            | Mode::SetGroupNode
            | Mode::CreateGroup
            | Mode::DeleteGroup
            | Mode::SetGroupParent => self.edit_permissions(mode, &mut r)?,
            Mode::RequestAllLogs => {
                self.send_logs(from);
                return Ok(());
            }
            Mode::DeleteAllLogs => self.delete_logs(),
            Mode::AddAllowlist
            | Mode::RemoveAllowlist
            | Mode::AddAllowlistEveryone
            | Mode::GetAllowlist => {
                let reply = match mode {
                    Mode::AddAllowlist => self.allow(&r.get_string()?),
                    Mode::RemoveAllowlist => self.disallow(&r.get_string()?),
                    Mode::AddAllowlistEveryone => self.allow_everyone(),
                    _ => String::new(),
                };
                self.send_back(from, &reply);
                self.send_allowlist(from);
                return Ok(());
            }
            Mode::AddDefaultLibraryItem => {
                let mode = r.get_u8()?;
                let (url, password) = (r.get_string()?, r.get_string()?);
                self.add_library_item(mode, &url, password)
            }
            Mode::RemoveDefaultLibraryItem => {
                let url = r.get_string()?;
                self.remove_library_item(&url)
            }
            Mode::GetProtectionSettings => {
                let settings = self.state(Mode::GlobalGetProtectionSettings);
                self.send_reliable(from, ADMIN_CHANNEL, &settings);
                return Ok(());
            }
            _ => return self.change_setting(from, mode, &mut r),
        };
        self.send_back(from, &reply);
        Ok(())
    }

    fn toggle_lock(&mut self, from: SocketAddr, lock: &Lock) {
        let value = (lock.value)(&mut self.config);
        *value = !*value;
        let on = *value;
        let state = |enabled: bool| if enabled { "ENABLED" } else { "DISABLED" };
        let globally =
            |what: &str, enabled| format!("{what} been globally {} by an admin.", state(enabled));
        let (reply, notice) = match lock.notice {
            Notice::Loading(what) => (None, globally(&format!("{what} loading has"), !on)),
            Notice::Feature(what) => (None, globally(&format!("{what} has"), !on)),
            Notice::Protection(what) => (None, globally(&format!("{what} has"), on)),
            Notice::Movement(told, all) => (
                Some(format!("{told} now {}.", state(!on))),
                format!(
                    "{all} been globally {} for non-admins by an admin.",
                    state(!on)
                ),
            ),
            Notice::Stripping => {
                let what = "Additional avatar data (face tracking, avatar behaviour params)";
                let now = if on {
                    "is now STRIPPED for everyone"
                } else {
                    "now flows normally"
                };
                (None, format!("{what} {now}."))
            }
        };
        self.apply_hosting_limits();
        self.resume_animations();
        info!("{notice}");
        self.send_back(from, reply.as_deref().unwrap_or(&notice));
        self.broadcast_reliable_all(ADMIN_CHANNEL, &text(Mode::MessageAll, &notice));
        self.save_settings(&[lock.setting]);
        self.broadcast_state(Mode::GlobalGetLockState);
    }

    /// Requests that set server-wide values.
    fn change_setting(
        &mut self,
        from: SocketAddr,
        mode: Mode,
        r: &mut Reader<'_>,
    ) -> Result<(), String> {
        let missing = |what: &str| format!("Failed to set {what}: missing ");
        // What is broadcast after or before the admin gets the reply.
        let reply_first = |server: &mut Self, reply: String, state: Mode| {
            info!("{reply}");
            server.send_back(from, &reply);
            server.broadcast_state(state);
        };
        let state_first = |server: &mut Self, settings: &[&str], state: Mode, reply: String| {
            server.save_settings(settings);
            server.broadcast_state(state);
            server.send_back(from, &reply);
        };
        let now = |changed: bool| if changed { "is now" } else { "was already" };
        match mode {
            Mode::SetGlobalHeadlessAudio => {
                let Ok(off) = r.get_bool() else {
                    let what = missing("headless audio clip playback");
                    self.send_back(from, &(what + "state value."));
                    return Ok(());
                };
                let changed = std::mem::replace(&mut self.headless_audio_off, off) != off;
                let state = if off { "OFF" } else { "ON" };
                let reply = format!("Headless audio clip playback {} {state}.", now(changed));
                reply_first(self, reply, Mode::GlobalGetHeadlessAudioState);
            }
            Mode::SetGlobalHeadlessDisallow => {
                let Ok(disallow) = r.get_bool() else {
                    let what = missing("headless connection policy");
                    self.send_back(from, &(what + "state value."));
                    return Ok(());
                };
                let before = std::mem::replace(&mut self.config.disallow_headless, disallow);
                let were = if before == disallow {
                    "were already"
                } else {
                    "are now"
                };
                let state = if disallow { "DISALLOWED" } else { "ALLOWED" };
                self.send_back(from, &format!("Headless clients {were} {state}."));
                if disallow {
                    for (_, addr) in self.players() {
                        if self.peers[&addr].metadata.is_headless() {
                            self.disconnect_peer(addr, HEADLESS_DISALLOWED);
                        }
                    }
                }
                self.save_settings(&["DisallowHeadless"]);
                self.broadcast_state(Mode::GlobalGetHeadlessDisallowState);
            }
            Mode::SetGlobalOpusPacketLoss => {
                let Ok(percent) = r.get_u8() else {
                    let what = missing("Opus packet loss");
                    self.send_back(from, &(what + "value byte."));
                    return Ok(());
                };
                let percent = percent.min(100);
                let changed = std::mem::replace(&mut self.opus_packet_loss, percent) != percent;
                let reply = format!("Opus FEC packet-loss % {} {percent}.", now(changed));
                reply_first(self, reply, Mode::GlobalGetOpusPacketLossState);
            }
            Mode::SetGlobalOpusFrameDuration => {
                let refusal = match r.get_u8() {
                    Err(_) => missing("Opus frame duration") + "value byte.",
                    Ok(ms @ (20 | 40)) => {
                        let changed = std::mem::replace(&mut self.opus_frame_duration, ms) != ms;
                        let reply = format!("Opus frame duration {} {ms} ms.", now(changed));
                        reply_first(self, reply, Mode::GlobalGetOpusFrameDurationState);
                        return Ok(());
                    }
                    Ok(ms) => format!(
                        "Failed to set Opus frame duration: only 20 or 40 ms are accepted (got {ms})."
                    ),
                };
                self.send_back(from, &refusal);
            }
            Mode::SetGlobalOpusBitrate => {
                let Ok(requested) = r.get_i32() else {
                    let what = missing("global Opus bitrate");
                    self.send_back(from, &(what + "payload."));
                    return Ok(());
                };
                let bps = bitrate(requested);
                self.opus_global_bitrate = bps;
                self.send_back(from, &if bps == 0 {
                    "Cleared the global Opus bitrate; clients use their default (or their per-user override).".to_string()
                } else {
                    format!("Global Opus bitrate is now {bps} bps (per-user overrides still win).")
                });
                for (id, addr) in self.players() {
                    let effective = self.bitrate_override(id);
                    self.send_reliable(addr, ADMIN_CHANNEL, &effective);
                }
                self.broadcast_state(Mode::GlobalGetOpusBitrateState);
            }
            Mode::SetUserOpusBitrate => {
                let (Ok(target), Ok(requested)) = (r.get_u16(), r.get_i32()) else {
                    let what = missing("user Opus bitrate");
                    self.send_back(from, &(what + "payload."));
                    return Ok(());
                };
                let bps = bitrate(requested);
                let reply = if bps == 0 {
                    self.opus_user_bitrates.remove(&target);
                    format!("Cleared Opus bitrate override for player {target}.")
                } else {
                    self.opus_user_bitrates.insert(target, bps);
                    format!("Opus bitrate override for player {target} is now {bps} bps.")
                };
                if let Some(addr) = self.player(target) {
                    let effective = self.bitrate_override(target);
                    self.send_reliable(addr, ADMIN_CHANNEL, &effective);
                }
                self.send_back(from, &reply);
            }
            Mode::SetGlobalCameraPolicy
            | Mode::SetGlobalImageMaxResolution
            | Mode::SetGlobalVideoClipMaxSize
            | Mode::SetGlobalVideoClipMaxPerPlayer => {
                let (setting, reply) = self.change_media_limit(mode, r);
                self.send_back(from, &reply);
                if let Some(setting) = setting {
                    self.save_settings(&[setting]);
                    self.broadcast_state(Mode::GlobalGetLockState);
                }
            }
            Mode::SetGlobalCrashReporting => {
                let enabled = r.get_bool()?;
                self.config.crash_reporting_enabled = enabled;
                let state = if enabled { "ENABLED" } else { "DISABLED" };
                state_first(
                    self,
                    &["CrashReportingEnabled"],
                    Mode::GlobalGetCrashReportState,
                    format!("Crash reporting {state}."),
                );
            }
            Mode::SetGlobalAudioRangeLimits => {
                let (microphone, hearing) = (r.get_f32()?, r.get_f32()?);
                self.config.max_microphone_range_meters = microphone;
                self.config.max_hearing_range_meters = hearing;
                sanitize(&mut self.config);
                let reply = format!(
                    "Audio range limits set: microphone {} m, hearing {} m.",
                    float(self.config.max_microphone_range_meters),
                    float(self.config.max_hearing_range_meters)
                );
                let settings = ["MaxMicrophoneRangeMeters", "MaxHearingRangeMeters"];
                state_first(self, &settings, Mode::GlobalGetAudioRangeLimits, reply);
            }
            Mode::SetGlobalAvatarScaleLimits => {
                let (low, high) = (r.get_f32()?, r.get_f32()?);
                self.config.min_avatar_eye_height_meters = low;
                self.config.max_avatar_eye_height_meters = high;
                sanitize(&mut self.config);
                let reply = format!(
                    "Avatar scale limits set: {} m .. {} m.",
                    float(self.config.min_avatar_eye_height_meters),
                    float(self.config.max_avatar_eye_height_meters)
                );
                let settings = ["MinAvatarEyeHeightMeters", "MaxAvatarEyeHeightMeters"];
                state_first(self, &settings, Mode::GlobalGetAvatarScaleLimits, reply);
            }
            Mode::SetGlobalLocomotionPolicy => {
                let mut r = Reader::new(r.get_bytes(18)?);
                let c = &mut self.config;
                c.locomotion_fields = r.get_u8()?;
                c.locomotion_jump_height = r.get_f32()?;
                c.locomotion_walk_speed = r.get_f32()?;
                c.locomotion_run_speed = r.get_f32()?;
                c.locomotion_gravity = r.get_f32()?;
                c.locomotion_mode = r.get_u8()?;
                sanitize(c);
                let reply = match c.locomotion_fields {
                    0 => "Locomotion policy cleared; players keep their own movement values.".to_string(),
                    fields => format!("Locomotion policy set for the instance (fields {fields}); it applies to everyone here and to every player who joins."),
                };
                let settings = [
                    "LocomotionPolicyFields",
                    "LocomotionPolicyJumpHeight",
                    "LocomotionPolicyWalkSpeed",
                    "LocomotionPolicyRunSpeed",
                    "LocomotionPolicyGravity",
                    "LocomotionPolicyMode",
                ];
                state_first(self, &settings, Mode::GlobalGetLocomotionPolicy, reply);
            }
            Mode::SetGlobalResourceLimits => {
                let c = &mut self.config;
                c.max_spheres = r.get_i32()?;
                // Older clients only send the first value.
                if let (8.., Ok(leave), Ok(deletion)) = (r.remaining(), r.get_i32(), r.get_i32()) {
                    c.sphere_leave_timeout = leave;
                    c.sphere_deletion_timer = deletion;
                }
                sanitize(c);
                let deletion = match c.sphere_deletion_timer {
                    0 => "off".to_string(),
                    seconds => format!("{seconds}s"),
                };
                let reply = format!("Resource limits set: spheres/player {}, orbs stay {}s after their sharer leaves, deletion timer {deletion}.", c.max_spheres, c.sphere_leave_timeout);
                let settings = [
                    "MaxContentSpheresPerPlayer",
                    "ContentSphereLeaveTimeoutSeconds",
                    "ContentSphereDeletionTimerSeconds",
                ];
                state_first(self, &settings, Mode::GlobalGetResourceLimits, reply);
            }
            Mode::SetGlobalReductionSettings => {
                let mut r = Reader::new(r.get_bytes(48)?);
                let c = &mut self.config;
                c.reduction_interval = r.get_i32()?.max(1);
                c.reduction_base = r.get_i32()?.max(1);
                c.reduction_rate = r.get_f32()?.max(0.0);
                c.reduction_slowest = r.get_f32()?.max(0.0);
                c.high_quality_distance = r.get_f32()?.clamp(0.0, 1000.0);
                c.medium_quality_distance = r.get_f32()?.clamp(0.0, 1000.0);
                c.low_quality_distance = r.get_f32()?.clamp(0.0, 1000.0);
                c.bundle_compression = r.get_bool()?;
                c.bundle_min_messages = r.get_i32()?.max(1);
                c.bundle_min_bytes = r.get_i32()?.max(0);
                c.bsr_profiling = r.get_bool()?;
                c.bundle_zstd = r.get_bool()?;
                c.bundle_zstd_deltas = r.get_bool()?;
                // The range the Zstd library accepts.
                c.bundle_zstd_level = r.get_i32()?.clamp(-131_072, 22);
                c.bundle_zstd_max_shed = r.get_i32()?;
                let reply = format!(
                    "Reduction settings set: interval {}ms, base x{}, rate {}, slowest {}, distances {}/{}/{}m, bundle {} (min {}msg/{}B), profiling {}. SlowestSendRate applies to new joins only.",
                    c.reduction_interval,
                    c.reduction_base,
                    float(c.reduction_rate),
                    float(c.reduction_slowest),
                    float(c.high_quality_distance),
                    float(c.medium_quality_distance),
                    float(c.low_quality_distance),
                    boolean(c.bundle_compression),
                    c.bundle_min_messages,
                    c.bundle_min_bytes,
                    boolean(c.bsr_profiling),
                );
                self.reset_frame_duration();
                let settings = [
                    "BSRSMillisecondDefaultInterval",
                    "BSRBaseMultiplier",
                    "BSRSIncreaseRate",
                    "BSRSlowestSendRate",
                    "HighQualityDistance",
                    "MediumQualityDistance",
                    "LowQualityDistance",
                    "EnableAvatarBundleCompression",
                    "AvatarBundleMinMessages",
                    "AvatarBundleMinBytes",
                    "EnableBSRProfiling",
                    "EnableAvatarBundleZstd",
                    "AvatarBundleZstdDeltaBundles",
                    "AvatarBundleZstdLevel",
                    "AvatarBundleZstdMaxShedTier",
                ];
                state_first(self, &settings, Mode::GlobalGetReductionSettings, reply);
            }
            Mode::SetGlobalImageBandwidth => {
                let mut r = Reader::new(r.get_bytes(12)?);
                let c = &mut self.config;
                c.image_egress_mbps = r.get_i32()?.max(0);
                c.image_download_mbps = r.get_i32()?.max(0);
                c.image_enforcement_percent = r.get_i32()?.clamp(100, 1000);
                let reply = format!("Image bandwidth set: upload {} Mb/s per sharer (enforced at {}%), download {} Mb/s per joining player. Upload applies live as a limit; the advertised figure reaches existing players on their next join or permission refresh.", c.image_egress_mbps, c.image_enforcement_percent, c.image_download_mbps);
                let settings = [
                    "ImageShareEgressMegabitsPerSecond",
                    "ImageShareDownloadMegabitsPerSecond",
                    "ImageShareEgressEnforcementPercent",
                ];
                state_first(self, &settings, Mode::GlobalGetImageBandwidth, reply);
            }
            Mode::SetGlobalPeerLimit => {
                let limit = r.get_i32()?.clamp(1, PEER_LIMIT_MAX);
                self.config.peer_limit = limit as usize;
                let reply = format!("Max players set to {limit}. Applies from the next join; nobody connected now is disconnected.");
                state_first(self, &["PeerLimit"], Mode::GlobalGetPeerLimit, reply);
            }
            Mode::SetServerName => {
                let name = truncate(&r.get_string()?, SERVER_INFO_NAME_MAX);
                self.config.server_name = name.clone();
                self.save_settings(&["ServerName"]);
                self.send_back(from, &format!("Server name set to '{name}'."));
            }
            Mode::SetServerMotd => {
                self.config.server_motd = truncate(&r.get_string()?, SERVER_INFO_MOTD_MAX);
                self.save_settings(&["ServerMotd"]);
                self.send_back(from, "Server MOTD updated.");
            }
            Mode::SetAllowlistMode => {
                let reply = self.restrict(r.get_u8()?);
                self.send_back(from, &reply);
            }
            Mode::SetProtectionSettings => {
                let reply = self.change_protection(r);
                self.send_back(from, &reply);
            }
            other => debug!("{other:?} from {from} has no handler"),
        }
        Ok(())
    }

    /// The setting that changed, if any, and the reply.
    fn change_media_limit(
        &mut self,
        mode: Mode,
        r: &mut Reader<'_>,
    ) -> (Option<&'static str>, String) {
        let c = &mut self.config;
        match (mode, r.get_u8()) {
            (Mode::SetGlobalCameraPolicy, Ok(mask)) => {
                c.camera_metadata_mask = mask;
                let reply = format!("Camera metadata policy updated (mask {mask}).");
                (Some("CameraMetadataDisallowMask"), reply)
            }
            (Mode::SetGlobalCameraPolicy, Err(_)) => (
                None,
                "Failed to set camera metadata policy: missing mask byte.".to_string(),
            ),
            (Mode::SetGlobalImageMaxResolution, Ok(k)) => {
                let k = i32::from(k).clamp(1, 16);
                c.image_max_resolution_k = k;
                let side = k * 1024;
                let reply = format!("Shared images are now limited to {k}K ({side}x{side}).");
                (Some("ImageMaxResolutionK"), reply)
            }
            (Mode::SetGlobalImageMaxResolution, Err(_)) => (
                None,
                "Failed to set image resolution limit: missing value byte.".to_string(),
            ),
            (Mode::SetGlobalVideoClipMaxSize, low) => {
                let (Ok(low), Ok(high)) = (low, r.get_u8()) else {
                    let reply = "Failed to set clip size limit: missing value.";
                    return (None, reply.to_string());
                };
                let megabytes = i32::from(u16::from_le_bytes([low, high])).clamp(16, 1024);
                c.video_clip_max_megabytes = megabytes;
                let reply =
                    format!("Shared video and audio clips are now limited to {megabytes} MB.");
                (Some("VideoClipMaxMegabytes"), reply)
            }
            (_, Ok(count)) => {
                let count = i32::from(count).clamp(1, 16);
                c.video_clip_max_per_player = count;
                let reply = format!(
                    "Each player can now share up to {count} video or audio clips at once."
                );
                (Some("VideoClipMaxPerPlayer"), reply)
            }
            (_, Err(_)) => (
                None,
                "Failed to set clips per player: missing value byte.".to_string(),
            ),
        }
    }

    /// C# `InitializePulseSettings` puts the configured frame duration back.
    fn reset_frame_duration(&mut self) {
        let configured = frame_duration(self.config.voice_frame_duration_ms);
        if self.opus_frame_duration != configured {
            self.opus_frame_duration = configured;
            self.broadcast_state(Mode::GlobalGetOpusFrameDurationState);
        }
    }

    pub(super) fn initial_frame_duration(config: &ServerConfig) -> u8 {
        frame_duration(config.voice_frame_duration_ms)
    }

    fn change_protection(&mut self, r: &mut Reader<'_>) -> String {
        let read = |r: &mut Reader<'_>| -> Result<Vec<(String, f64)>, String> {
            let count = r.get_u16()?;
            if count > 256 {
                return Err("too many".into());
            }
            (0..count)
                .map(|_| Ok((r.get_string()?, r.get_f64()?)))
                .collect()
        };
        let changes = read(r).unwrap_or_else(|_| vec![("x".repeat(513), 0.0)]);
        if changes
            .iter()
            .any(|(name, _)| name.encode_utf16().count() > 512)
        {
            return "Protection settings were not changed: the request was malformed.".into();
        }
        let (mut applied, mut unknown) = (Vec::new(), Vec::new());
        for (name, value) in changes {
            let known = PROTECTION_SETTINGS.iter().find(|known| known.0 == name);
            match known {
                Some(&(name, _, low, high, whole)) if value.is_finite() => {
                    let value = value.clamp(low, high);
                    let value = if whole {
                        value.round_ties_even().to_string()
                    } else {
                        (value as f32).to_string()
                    };
                    self.config.set(name, &value);
                    applied.push(name);
                }
                _ => unknown.push(name),
            }
        }
        if !applied.is_empty() {
            self.save_settings(&applied);
            limit_repeated_lines(&self.config);
            self.apply_transport_limits();
            self.apply_hosting_limits();
            self.reset_frame_duration();
            for state in [
                Mode::GlobalGetHeadlessDisallowState,
                Mode::GlobalGetLockState,
                Mode::GlobalGetCrashReportState,
                Mode::GlobalGetAudioRangeLimits,
                Mode::GlobalGetAvatarScaleLimits,
                Mode::GlobalGetLocomotionPolicy,
                Mode::GlobalGetResourceLimits,
            ] {
                self.broadcast_state(state);
            }
        }
        let settings = self.state(Mode::GlobalGetProtectionSettings);
        for (_, addr) in self.players() {
            if self.is_protection_editor(addr) {
                self.send_reliable(addr, ADMIN_CHANNEL, &settings);
            }
        }
        let count = applied.len();
        if unknown.is_empty() {
            return format!("Protection settings saved ({count} changed).");
        }
        let unknown = unknown.join(", ");
        format!("Protection settings saved ({count} changed); not recognised: {unknown}.")
    }

    // ---- players

    fn expel(&mut self, mode: Mode, uuid: &str, reason: &str) -> String {
        if uuid.is_empty() {
            return "UUID invalid".into();
        }
        if reason.is_empty() {
            return "Reason invalid".into();
        }
        let Some((_, addr)) = self.session_of(uuid) else {
            return "Player not found".into();
        };
        if self.is_protected(uuid) {
            return "Target is protected".into();
        }
        let ip = addr.ip().to_canonical();
        let peer = &self.peers[&addr];
        let (number, time) = (peer.connection_num, peer.connect_time);
        self.send_disconnect_payload(addr, number, time, reason.as_bytes());
        if let Some(peer) = self.peers.get_mut(&addr) {
            peer.expelled = true;
        }
        self.remove_peer(addr);
        let with_ip = mode == Mode::IpAndBan;
        if mode != Mode::Kick {
            self.bans.ban(uuid, reason, with_ip.then_some(ip));
            self.save_bans();
        }
        match mode {
            Mode::Kick => format!("Player {uuid} kicked."),
            Mode::Ban => format!("Player {uuid} banned."),
            _ => format!("Player {uuid} and IP {ip} banned."),
        }
    }

    fn save_bans(&self) {
        if self.config.has_file_support {
            self.bans
                .save(&data_file(&self.config, "banned_players.xml"));
        }
    }

    fn mute(&mut self, uuid: &str, voice: bool, muted: bool) -> String {
        if uuid.trim().is_empty() {
            return "UUID invalid".into();
        }
        if self.is_protected(uuid) {
            return "Target is protected".into();
        }
        self.mutes.apply(uuid, voice, muted);
        if self.config.has_file_support {
            self.mutes
                .save(&data_file(&self.config, "muted_players.xml"));
        }
        let session = self.session_of(uuid);
        if let Some((_, addr)) = session {
            let state = self.mute_state(uuid);
            self.send_reliable(addr, ADMIN_CHANNEL, &state);
        }
        let kind = if voice { "Voice" } else { "Text chat" };
        let verb = if muted { "muted" } else { "unmuted" };
        let offline = match session {
            Some(_) => "",
            None => " (offline; applies when they rejoin)",
        };
        format!("{kind} {verb} for {uuid}{offline}.")
    }

    fn report_mutes(&mut self, to: SocketAddr, uuid: &str) {
        if uuid.trim().is_empty() {
            return;
        }
        let (voice, chat) = self.mutes.state(uuid);
        let mut w = message(Mode::MuteStateResult);
        w.put_string(uuid);
        w.put_bool(voice);
        w.put_bool(chat);
        self.send_reliable(to, ADMIN_CHANNEL, w.as_slice());
    }

    fn rename(&mut self, from: SocketAddr, target: u16, name: &str) -> String {
        let name = sanitize_display_name(name);
        if name.is_empty() {
            return "Name invalid".into();
        }
        let Some(addr) = self.player(target) else {
            return "Player not found".into();
        };
        if addr != from && self.is_protected(&self.peers[&addr].did) {
            return "Target is protected".into();
        }
        if let Some(peer) = self.peers.get_mut(&addr) {
            peer.metadata.display_name = name.clone();
        }
        if let Ok(mut players) = self.health_players.lock() {
            for player in players.iter_mut().filter(|player| player.net_id == target) {
                player.display_name = name.clone();
            }
        }
        if let Ok(mut players) = self.control_players.lock() {
            for player in players.iter_mut().filter(|player| player.id == target) {
                player.display_name = name.clone();
            }
        }
        let mut w = message(Mode::RenamePlayer);
        w.put_u16(target);
        w.put_string(&name);
        w.put_u16(self.peers[&from].id);
        self.broadcast_reliable_all(ADMIN_CHANNEL, w.as_slice());
        format!("Player {target} renamed to '{name}'.")
    }

    /// Sends `order` to a player who is not protected.
    fn apply_to(
        &mut self,
        from: SocketAddr,
        target: u16,
        own_allowed: bool,
        order: &[u8],
    ) -> Result<(), String> {
        let addr = self.player(target).ok_or("Player not found")?;
        let own = own_allowed && addr == from;
        if !own && self.is_protected(&self.peers[&addr].did) {
            return Err("Target is protected".into());
        }
        self.send_reliable(addr, ADMIN_CHANNEL, order);
        Ok(())
    }

    /// Sends `order` to everyone else who is not protected and says how many that were.
    fn apply_to_others(&mut self, from: SocketAddr, order: &[u8]) -> String {
        let (mut sent, mut skipped) = (0, 0);
        for (_, addr) in self.players() {
            if addr == from {
                continue;
            }
            if self.is_protected(&self.peers[&addr].did) {
                skipped += 1;
            } else {
                self.send_reliable(addr, ADMIN_CHANNEL, order);
                sent += 1;
            }
        }
        match skipped {
            0 => format!("{sent} player(s)."),
            _ => format!("{sent} player(s); {skipped} protected player(s) skipped."),
        }
    }

    // ---- permissions

    /// Anybody may ask one yes/no question about a player who is here.
    fn query_permission(&mut self, from: SocketAddr, r: &mut Reader<'_>) -> Result<(), String> {
        const BY_GROUP: u8 = 1;
        let (target, kind, value) = (r.get_u16()?, r.get_u8()?, r.get_string()?);
        if !self.allowed(from, Limit::PermissionQuery) {
            return Ok(());
        }
        let valid = !value.trim().is_empty() && value.encode_utf16().count() <= 128;
        let value = if valid { value } else { String::new() };
        let player = self
            .player(target)
            .filter(|addr| valid && self.is_verified(*addr));
        let held = player.is_some_and(|addr| {
            let uuid = &self.peers[&addr].did;
            match kind {
                BY_GROUP => self.permissions.is_in_group(uuid, &value),
                _ => self.permissions.effective(uuid).has(&value),
            }
        });
        let mut w = message(Mode::QueryPermissionResult);
        w.put_u16(target);
        w.put_u8(kind);
        w.put_string(&value);
        w.put_bool(held);
        w.put_bool(player.is_some());
        self.send_reliable(from, ADMIN_CHANNEL, w.as_slice());
        Ok(())
    }

    fn permission_snapshot(&self) -> Vec<u8> {
        let put_all = |w: &mut Writer, names: &basis_permissions::Names| {
            w.put_i32(names.len() as i32);
            for name in names.iter() {
                w.put_string(name);
            }
        };
        let mut w = message(Mode::GetPermissions);
        w.put_i32(self.permissions.groups().count() as i32);
        for group in self.permissions.groups() {
            w.put_string(&group.name);
            put_all(&mut w, &group.nodes);
            put_all(&mut w, &group.parents);
        }
        w.put_i32(self.permissions.users().count() as i32);
        for user in self.permissions.users() {
            w.put_string(&user.uuid);
            put_all(&mut w, &user.groups);
            put_all(&mut w, &user.nodes);
        }
        w.into_vec()
    }

    fn edit_permissions(&mut self, mode: Mode, r: &mut Reader<'_>) -> Result<String, String> {
        let store = &mut self.permissions;
        let first = r.get_string()?;
        let mut second =
            || -> Result<(String, bool), String> { Ok((r.get_string()?, r.get_bool()?)) };
        let verbs = |add| {
            if add {
                ("Added", "to")
            } else {
                ("Removed", "from")
            }
        };
        // `None` also when only a group nobody is in yet was created.
        let mut changed_user = None;
        let (changed, reply) = match mode {
            Mode::SetUserGroup => {
                let (group, add) = second()?;
                let (verb, to) = verbs(add);
                changed_user = Some(first.clone());
                (
                    store.set_user_group(&first, &group, add),
                    format!("{verb} {first} {to} group '{group}'."),
                )
            }
            Mode::SetUserNode => {
                let (node, add) = second()?;
                let (verb, to) = verbs(add);
                changed_user = Some(first.clone());
                (
                    store.set_user_node(&first, &node, add),
                    format!("{verb} node '{node}' {to} user {first}."),
                )
            }
            Mode::SetGroupNode => {
                let (node, add) = second()?;
                let (verb, to) = verbs(add);
                (
                    store.set_group_node(&first, &node, add),
                    format!("{verb} node '{node}' {to} group '{first}'."),
                )
            }
            Mode::SetGroupParent => {
                let (parent, add) = second()?;
                let verb = if add {
                    "now inherits"
                } else {
                    "no longer inherits"
                };
                (
                    store.set_group_parent(&first, &parent, add),
                    format!("Group '{first}' {verb} '{parent}'."),
                )
            }
            Mode::CreateGroup => {
                store.create_group(&first);
                (false, format!("Group '{first}' created."))
            }
            _ => match store.delete_group(&first) {
                true => (true, format!("Group '{first}' deleted.")),
                false => (false, format!("No group named '{first}'.")),
            },
        };
        if self.config.has_file_support {
            let file = &self.permissions_file;
            if let Err(e) = self.permissions.save(file) {
                error!("Failed to save permissions to {}: {e}", file.display());
            }
        }
        if changed {
            let mut told = HashSet::new();
            for (_, addr) in self.players() {
                let peer = &self.peers[&addr];
                let affected = changed_user
                    .as_ref()
                    .is_none_or(|uuid| uuid.eq_ignore_ascii_case(&peer.did));
                if affected && peer.verified && told.insert(peer.did.clone()) {
                    self.send_metadata(addr);
                }
            }
        }
        Ok(reply)
    }

    // ---- who may join

    fn restrict(&mut self, value: u8) -> String {
        let Some(&mode) = RestrictionMode::ALL.get(usize::from(value)) else {
            return format!("Unknown restriction mode value {value}.");
        };
        self.config.restriction_mode = mode;
        if mode != RestrictionMode::RejoinOnly {
            self.rejoin = None;
        } else if self.rejoin.is_none() {
            let here = self
                .peers
                .values()
                .filter(|p| p.authenticated && p.verified);
            self.rejoin = Some(here.map(|peer| peer.did.clone()).collect());
        }
        self.save_settings(&["BasisUserRestrictionMode"]);
        self.broadcast_state(Mode::GlobalGetLockState);
        match mode {
            RestrictionMode::AllowList => {
                let listed = self.allowlist.len();
                let outside = self
                    .peers
                    .values()
                    .filter(|p| p.authenticated && p.verified)
                    .filter(|p| !self.allowlist.is_allowed(&p.did) && !self.is_staff(&p.did))
                    .count();
                let consequence = match outside {
                    0 => "Staff can always join.".to_string(),
                    _ => format!("{outside} player(s) here now are not on it: they stay connected but cannot rejoin until added."),
                };
                format!("Restriction mode set to AllowList ({listed} on the list). {consequence}")
            }
            RestrictionMode::RejoinOnly => {
                let count = self.rejoin.as_ref().map_or(0, HashSet::len);
                format!("Restriction mode set to RejoinOnly. {count} player(s) here now may rejoin; staff can always join.")
            }
            _ => format!("Restriction mode set to {mode:?}."),
        }
    }

    fn allow(&mut self, uuid: &str) -> String {
        let Some(id) = AllowList::sanitize(uuid) else {
            return if uuid.trim().is_empty() {
                "UUID was empty.".into()
            } else {
                format!(
                    "UUID is longer than {} characters.",
                    AllowList::MAX_ID_LENGTH
                )
            };
        };
        let let_through = self
            .rejoin
            .as_mut()
            .is_some_and(|allowed| allowed.insert(id.clone()));
        let added = self.allowlist.add(&id);
        if added {
            self.save_allowlist();
        }
        match (added, let_through) {
            (true, true) => {
                format!("Added {id} to allowlist and let through the current lockdown.")
            }
            (true, false) => format!("Added {id} to allowlist."),
            (false, true) => {
                format!("{id} was already on the allowlist; let through the current lockdown.")
            }
            (false, false) => format!("{id} is already on the allowlist."),
        }
    }

    fn disallow(&mut self, uuid: &str) -> String {
        let Some(id) = AllowList::sanitize(uuid) else {
            return "UUID was empty.".into();
        };
        if !self.allowlist.remove(&id) {
            return format!("{id} is not on the allowlist.");
        }
        self.save_allowlist();
        let stays = match self.session_of(&id) {
            Some(_) => " They are connected now and stay until they leave or are kicked.",
            None => "",
        };
        format!("Removed {id} from allowlist.{stays}")
    }

    fn allow_everyone(&mut self) -> String {
        let mut added = 0;
        for (_, addr) in self.players() {
            let peer = &self.peers[&addr];
            if peer.verified && self.allowlist.add(&peer.did) {
                added += 1;
            }
        }
        if added > 0 {
            self.save_allowlist();
        }
        let total = self.allowlist.len();
        format!("Added {added} connected player(s) to the allowlist ({total} total).")
    }

    fn save_allowlist(&self) {
        if self.config.has_file_support {
            let file = data_file(&self.config, "BasisAllowList.txt");
            self.allowlist.save(&file);
        }
    }

    fn send_allowlist(&mut self, to: SocketAddr) {
        const PAGE: usize = 32;
        let entries = self.allowlist.entries().to_vec();
        let pages = entries.len().div_ceil(PAGE).max(1);
        for page in 0..pages {
            let offset = page * PAGE;
            let shown = &entries[offset..entries.len().min(offset + PAGE)];
            let mut w = message(Mode::AllowlistResult);
            w.put_i32(entries.len() as i32);
            w.put_i32(offset as i32);
            w.put_u16(shown.len() as u16);
            for id in shown {
                let here = self.peers.values();
                let mut here = here.filter(|p| p.authenticated && p.did.eq_ignore_ascii_case(id));
                w.put_string(id);
                w.put_string(here.next().map_or("", |p| &p.metadata.display_name));
            }
            self.send_reliable(to, ADMIN_CHANNEL, w.as_slice());
        }
    }

    // ---- default library

    fn add_library_item(&mut self, mode: u8, url: &str, password: String) -> String {
        if url.trim().is_empty() {
            return "URL was empty.".into();
        }
        if mode > 2 {
            return format!("Unknown library mode {mode} (expected 0=Avatar, 1=World, 2=Prop).");
        }
        // A copied share link carries the password behind the '#'.
        let (url, fragment) = url.split_once('#').unwrap_or((url, ""));
        let password = match basis_health::api::base64_decode(fragment) {
            Some(bytes) if password.is_empty() => String::from_utf8_lossy(&bytes).into_owned(),
            _ => password,
        };
        let item = ServerLibraryItem {
            mode,
            url: url.to_string(),
            password,
        };
        let file = match library::save(&item) {
            Ok(file) => file,
            Err(e) => {
                error!("Failed to save default library entry: {e}");
                return "Failed to persist default library entry \u{2014} see server log.".into();
            }
        };
        self.library.push(item);
        self.broadcast_library();
        format!("Default library entry added ({file}).")
    }

    fn remove_library_item(&mut self, url: &str) -> String {
        if url.trim().is_empty() {
            return "URL was empty.".into();
        }
        let same = |other: &str| other.to_uppercase() == url.to_uppercase();
        let removed = library::remove(same);
        self.library.retain(|item| !same(&item.url));
        if removed == 0 {
            return format!("No default library entry matched URL '{url}'.");
        }
        self.broadcast_library();
        format!("Removed {removed} default library entry(ies) for URL '{url}'.")
    }

    /// The library with the keys of its items at the server instead of passwords.
    pub(super) fn library_message(&mut self) -> Option<Vec<u8>> {
        if self.library_message.is_none() {
            let mut items = self.library.clone();
            for item in &mut items {
                item.password = self.serve_keys(&item.url, &item.password);
            }
            self.library_message = build_server_library(&items);
        }
        self.library_message.clone()
    }

    fn broadcast_library(&mut self) {
        self.library_message = None;
        if let Some(library) = self.library_message() {
            self.broadcast_reliable_all(SERVER_LIBRARY_CHANNEL, &library);
        }
    }

    // ---- logs

    fn send_logs(&mut self, to: SocketAddr) {
        const CHUNK: usize = 32 * 1024;
        const MAX_MEGABYTES: usize = 256;
        if !self.config.has_file_support {
            let reply = "File support is disabled on this server; there are no logs to pull.";
            self.send_back(to, reply);
            return;
        }
        let (archive, files) = logs::archive(&self.config);
        if files == 0 {
            self.send_back(to, "No log files were found to send.");
            return;
        }
        let megabytes = archive.len() / (1024 * 1024);
        if megabytes > MAX_MEGABYTES {
            let reply = format!(
                "Log bundle is too large to send ({megabytes} MB, limit {MAX_MEGABYTES} MB)."
            );
            self.send_back(to, &reply);
            return;
        }
        let mut begin = message(Mode::LogBundleBegin);
        begin.put_string(&logs::file_name(&self.config.server_name));
        begin.put_string("logs");
        begin.put_bool(false); // not compressed
        begin.put_i32(archive.len() as i32);
        begin.put_i32(archive.len() as i32);
        begin.put_i32(archive.len().div_ceil(CHUNK) as i32);
        self.send_reliable(to, ADMIN_CHANNEL, begin.as_slice());
        for (index, chunk) in archive.chunks(CHUNK).enumerate() {
            let mut w = message(Mode::LogBundleChunk);
            w.put_i32(index as i32);
            w.put_bytes_with_length(chunk);
            self.send_reliable(to, ADMIN_CHANNEL, w.as_slice());
        }
        let mut end = message(Mode::LogBundleEnd);
        end.put_bool(true);
        let kilobytes = archive.len() / 1024;
        end.put_string(&format!(
            "Sent {files} log file(s), {kilobytes} KB compressed."
        ));
        self.send_reliable(to, ADMIN_CHANNEL, end.as_slice());
    }

    fn delete_logs(&mut self) -> String {
        if !self.config.has_file_support {
            return "File support is disabled on this server; there are no logs to delete.".into();
        }
        let deleted = logs::delete_all(&self.config);
        self.crash_seen.clear();
        format!("Deleted {deleted} log/crash file(s) from logs/ and CrashReports/.")
    }
}

#[cfg(test)]
mod tests {
    use super::super::tests::*;
    use super::*;

    fn ask(server: &mut Server, from: SocketAddr, mode: Mode, fields: &[u8]) -> Vec<Vec<u8>> {
        drain_outbox(server);
        let request = [&[mode as u8][..], fields].concat();
        let _ = server.handle_admin_request(from, &request);
        sent_on(server, from, ADMIN_CHANNEL)
    }

    fn strings(texts: &[&str]) -> Vec<u8> {
        let mut w = Writer::new();
        for text in texts {
            w.put_string(text);
        }
        w.into_vec()
    }

    fn said(messages: &[Vec<u8>]) -> Vec<String> {
        let texts = messages.iter().filter(|m| m[0] == Mode::Message as u8);
        texts
            .map(|m| Reader::new(&m[1..]).get_string().unwrap())
            .collect()
    }

    #[test]
    fn modes_have_the_csharp_numbers() {
        assert_eq!(MODES.len(), 111);
        for (mode, number) in [
            (Mode::GlobalToggleAvatars, 18),
            (Mode::ClearAllScenes, 51),
            (Mode::ForceAvatarApply, 74),
            (Mode::RenamePlayer, 93),
            (Mode::GlobalToggleAvatarShareRequests, 110),
        ] {
            assert_eq!(mode as u8, number, "{mode:?}");
        }
    }

    /// Every request a client can make is refused by name to a player without the permission.
    #[test]
    fn every_request_needs_its_permission() {
        let (mut server, _, alice, _) = server_with_players();
        for &mode in MODES {
            let answer = ask(&mut server, alice, mode, &[9, 0]);
            let expected = match (mode, required_permission(mode)) {
                (Mode::GetPermissions, _) => vec!["No permission: view".to_string()],
                (_, Some(node)) => vec![format!("No permission: {node}")],
                (_, None) => Vec::new(),
            };
            assert_eq!(said(&answer), expected, "{mode:?}");
        }
        assert!(server.config.worlds_locked && !server.config.avatars_locked);
    }

    #[test]
    fn each_toggle_flips_its_own_place_in_the_lock_state() {
        let (mut server, admin, _, _) = server_with_players();
        let mut places = HashSet::new();
        for &mode in MODES.iter().filter(|mode| lock_of(**mode).is_some()) {
            let before = server.state(Mode::GlobalGetLockState);
            let answer = ask(&mut server, admin, mode, &[]);
            let after = answer.last().unwrap();
            assert_eq!((before.len(), after.len()), (31, 31));
            let changed: Vec<usize> = (0..31).filter(|i| before[*i] != after[*i]).collect();
            assert_eq!(changed.len(), 1, "{mode:?}");
            assert!(places.insert(changed[0]), "{mode:?}");
        }
        assert_eq!(places.len(), 24);
    }

    #[test]
    fn bans_name_the_player_and_survive_only_until_lifted() {
        let (mut server, admin, alice, bob) = server_with_players();
        let mut say = |mode, texts: &[&str]| said(&ask(&mut server, admin, mode, &strings(texts)));
        assert_eq!(say(Mode::Ban, &["", "x"]), ["UUID invalid"]);
        assert_eq!(say(Mode::Kick, &["did:key:bob", ""]), ["Reason invalid"]);
        assert_eq!(say(Mode::Ban, &["nobody", "x"]), ["Player not found"]);
        assert_eq!(
            say(Mode::Ban, &["did:key:test", "x"]),
            ["Target is protected"]
        );
        assert_eq!(
            say(Mode::Kick, &["did:key:bob", "x"]),
            ["Player did:key:bob kicked."]
        );
        let banned = "Player did:key:alice and IP 127.0.0.1 banned.";
        assert_eq!(say(Mode::IpAndBan, &["did:key:alice", "x"]), [banned]);
        assert_eq!(say(Mode::UnBan, &["did:key:bob"]), ["Failed"]);
        assert!(!server.peers.contains_key(&alice) && !server.peers.contains_key(&bob));
        assert!(server.bans.is_ip_banned("127.0.0.1".parse().unwrap()));
        let lifted = ask(&mut server, admin, Mode::UnBanIP, &strings(&["127.0.0.1"]));
        assert_eq!(said(&lifted), ["Unbanned"]);
        assert_eq!(server.bans.reason("did:key:alice"), None);
    }

    #[test]
    fn values_are_kept_in_range() {
        let (mut server, admin, _, _) = server_with_players();
        let two = |a: f32, b: f32| [a.to_le_bytes(), b.to_le_bytes()].concat();
        ask(
            &mut server,
            admin,
            Mode::SetGlobalAudioRangeLimits,
            &two(-1.0, 7.0),
        );
        assert_eq!(server.config.max_microphone_range_meters, 25.0);
        assert_eq!(server.config.max_hearing_range_meters, 7.0);
        ask(
            &mut server,
            admin,
            Mode::SetGlobalAvatarScaleLimits,
            &two(5.0, 1.0),
        );
        assert_eq!(server.config.max_avatar_eye_height_meters, 5.0);
        ask(
            &mut server,
            admin,
            Mode::SetGlobalPeerLimit,
            &0i32.to_le_bytes(),
        );
        assert_eq!(server.config.peer_limit, 1);
        ask(
            &mut server,
            admin,
            Mode::SetGlobalOpusBitrate,
            &1i32.to_le_bytes(),
        );
        assert_eq!(server.opus_global_bitrate, 6000);
        let nothing = ask(&mut server, admin, Mode::SetGlobalOpusPacketLoss, &[]);
        assert_eq!(
            said(&nothing),
            ["Failed to set Opus packet loss: missing value byte."]
        );
    }

    #[test]
    fn unverified_players_have_no_rights_even_under_an_admin_name() {
        let (mut server, admin, _, _) = server_with_players();
        server.peers.get_mut(&admin).unwrap().verified = false;
        let answer = ask(&mut server, admin, Mode::GlobalToggleProps, &[]);
        assert_eq!(said(&answer), ["UUID not found"]);
        assert!(!server.config.props_locked);
    }

    #[test]
    fn permission_edits_reach_the_player_only_when_something_changed() {
        let (mut server, admin, alice, _) = server_with_players();
        let mut request = strings(&["did:key:alice", "moderator"]);
        request.push(1);
        for told in [1, 0] {
            drain_outbox(&server);
            let edit = [&[Mode::SetUserGroup as u8][..], &request].concat();
            server.handle_admin_request(admin, &edit).unwrap();
            assert_eq!(sent_on(&server, alice, METADATA_CHANNEL).len(), told);
        }
        assert!(server.may(alice, "basis.moderation.kick"));
    }

    #[test]
    fn titles_are_split_at_words() {
        assert_eq!(humanize("MaxPendingLogins"), "Max Pending Logins");
        assert_eq!(humanize("BSRProfilingID"), "BSR Profiling ID");
    }
}
