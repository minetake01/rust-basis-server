//! The names of the permissions this server asks about or gives to its built-in groups.

pub const ALL: &str = "*";
pub const HELP: &str = "basis.command.help";
pub const CONFIGURATION: &str = "basis.configuration";
pub const PROTECTION: &str = "basis.protection";
pub const LOGS: &str = "basis.admin.logs";
pub const STATISTICS: &str = "basis.server.stats";
pub const VIEW_PERMISSIONS: &str = "basis.permissions.view";
pub const EDIT_PERMISSIONS: &str = "basis.permissions.edit";

pub const LOAD_PROP: &str = "basis.resource.load.prop";
pub const LOAD_WORLD: &str = "basis.resource.load.world";
pub const LOAD_AVATAR: &str = "basis.resource.load.avatar";
pub const UNLOAD_PROP: &str = "basis.resource.unload.prop";
pub const UNLOAD_WORLD: &str = "basis.resource.unload.world";
pub const UNLOAD_AVATAR: &str = "basis.resource.unload.avatar";
pub const SAVE_TO_DISK: &str = "basis.resource.savetodisk";
pub const GET_OWNERSHIP: &str = "basis.ownership.get";
pub const TRANSFER_OWNERSHIP: &str = "basis.ownership.transfer";
pub const REMOVE_OWNERSHIP: &str = "basis.ownership.remove";
pub const CREATE_SHARE: &str = "basis.contentshare.create";
pub const DELETE_SHARE: &str = "basis.contentshare.delete";
pub const CREATE_PORTAL: &str = "basis.contentshare.portal";
pub const USE_STORAGE: &str = "basis.storage.use";
pub const SHARE_SCREEN: &str = "basis.screenshare";

// What to do despite a lock.
pub const BYPASS_AVATAR_LOCK: &str = "basis.resource.lockbypass.avatar";
pub const BYPASS_PROP_LOCK: &str = "basis.resource.lockbypass.prop";
pub const BYPASS_WORLD_LOCK: &str = "basis.resource.lockbypass.world";
pub const BYPASS_SERVER_LOCK: &str = "basis.resource.lockbypass.server";
pub const BYPASS_CHAT_LOCK: &str = "basis.chat.lockbypass";
pub const BYPASS_VOICE_LOCK: &str = "basis.voice.lockbypass";
/// To lock things for everybody, and to use them all the same if they have no name of their own.
pub const GLOBAL_LOCK: &str = "basis.moderation.globallock";

pub const MODERATION: &str = "basis.moderation";
pub const BAN: &str = "basis.moderation.ban";
pub const KICK: &str = "basis.moderation.kick";
pub const IP_BAN: &str = "basis.moderation.ipban";
pub const UNBAN: &str = "basis.moderation.unban";
pub const UNBAN_IP: &str = "basis.moderation.unbanip";
pub const MESSAGE: &str = "basis.moderation.message";
pub const MESSAGE_ALL: &str = "basis.moderation.messageall";
pub const TELEPORT: &str = "basis.moderation.teleport";
pub const ANNOUNCE: &str = "basis.moderation.announce";
pub const HEADLESS_AUDIO: &str = "basis.moderation.headlessaudio";
pub const OPUS_BITRATE: &str = "basis.moderation.opusbitrate";
pub const FULL_QUALITY: &str = "basis.moderation.fullqualitybroadcast";
pub const FORCE_AVATAR: &str = "basis.moderation.forceavatar";
pub const LOCOMOTION: &str = "basis.moderation.locomotion";
pub const MUTE: &str = "basis.moderation.mute";
pub const RENAME: &str = "basis.moderation.rename";
pub const ALLOWLIST: &str = "basis.moderation.whitelist";
