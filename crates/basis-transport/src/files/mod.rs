//! The files next to config.xml. With `HasFileSupport` off they are neither read nor written; only
//! bans and mutes are still read, as C# does.

pub mod allowlist;
pub mod bans;
pub mod mutes;

use allowlist::AllowList;
use bans::BanStore;
use mutes::MuteStore;

use basis_config::ServerConfig;
use basis_files::xml;
use basis_logging::{error, info, warn};
use basis_permissions::PermissionStore;
use std::collections::HashSet;
use std::path::{Path, PathBuf};

const ALLOWED: &str = "BasisAllowList.txt";
const BANNED: &str = "banned_players.xml";
const MUTED: &str = "muted_players.xml";
const PERMISSIONS: &str = "permissions.xml";

/// Writes a file, folder included. Failing only costs the file.
pub fn write(path: &Path, content: &str) {
    let _ = basis_files::create_folder_of(path);
    if let Err(e) = std::fs::write(path, content) {
        error!("Could not save {}: {e}", path.display());
    }
}

pub struct Files<'a>(pub &'a ServerConfig);

impl Files<'_> {
    fn are_kept(&self) -> bool {
        self.0.has_file_support
    }

    /// Where a file is. One an earlier version left in the working directory is used on.
    fn path(&self, name: &str) -> PathBuf {
        let folder = Path::new(&self.0.config_path).parent();
        let own = folder.unwrap_or(Path::new("")).join(name);
        if own.exists() {
            return own;
        }
        ["config", "Configuration"]
            .iter()
            .map(|legacy| Path::new(legacy).join(name))
            .find(|path| path.exists())
            .unwrap_or(own)
    }

    fn read(&self, name: &str) -> Option<String> {
        if !self.are_kept() {
            return None;
        }
        std::fs::read_to_string(self.path(name)).ok()
    }

    fn write(&self, name: &str, content: &str) {
        if self.are_kept() {
            write(&self.path(name), content);
        }
    }

    pub fn admins(&self) -> HashSet<String> {
        const NAME: &str = "admins.xml";
        let Some(text) = self.read(NAME) else {
            if self.are_kept() {
                info!("Creating a new admin list...");
                let empty = "<?xml version=\"1.0\"?>\n<ArrayOfString>\n</ArrayOfString>\n";
                self.write(NAME, empty);
            }
            return HashSet::new();
        };
        let ids = xml::records(&text, "string").into_iter().map(str::trim);
        ids.filter(|id| !id.is_empty()).map(Into::into).collect()
    }

    /// C# `BasisBanList`, a list the operator edits; only used in the BanList mode.
    pub fn ban_list(&self) -> HashSet<String> {
        let text = self.read("BasisBanList.txt").unwrap_or_default();
        let ids = text.lines().map(str::trim).filter(|id| !id.is_empty());
        ids.map(str::to_string).collect()
    }

    pub fn allowlist(&self) -> AllowList {
        AllowList::parse(&self.read(ALLOWED).unwrap_or_default())
    }

    pub fn save_allowlist(&self, list: &AllowList) {
        if self.are_kept() {
            let path = self.path(ALLOWED);
            if let Err(e) = basis_files::replace(&path, &list.text()) {
                error!("Could not save {}: {e}", path.display());
            }
        }
    }

    pub fn bans(&self) -> BanStore {
        let text = std::fs::read_to_string(self.path(BANNED));
        BanStore::parse(&text.unwrap_or_default())
    }

    pub fn save_bans(&self, bans: &BanStore) {
        self.write(BANNED, &bans.text());
    }

    pub fn mutes(&self) -> MuteStore {
        let text = std::fs::read_to_string(self.path(MUTED));
        MuteStore::parse(&text.unwrap_or_default())
    }

    pub fn save_mutes(&self, mutes: &MuteStore) {
        self.write(MUTED, &mutes.text());
    }

    /// permissions.xml with the C# built-in groups added to it. They are what give `admin` its
    /// `*` node and `default` the resource-load nodes, so a file that only names the admin works
    /// too.
    pub fn permissions(&self) -> PermissionStore {
        let path = self.path(PERMISSIONS);
        if self.are_kept() && path.exists() {
            match PermissionStore::load(&path) {
                Ok(mut store) => {
                    store.ensure_defaults();
                    return store;
                }
                Err(e) => warn!("Failed to load {}: {e}", path.display()),
            }
        }
        PermissionStore::with_defaults()
    }

    pub fn save_permissions(&self, store: &PermissionStore) {
        if self.are_kept() {
            let path = self.path(PERMISSIONS);
            if let Err(e) = store.save(&path) {
                error!("Failed to save permissions to {}: {e}", path.display());
            }
        }
    }

    pub fn blocked_words(&self) -> Vec<String> {
        const NAME: &str = "chat_word_filter.txt";
        if !self.are_kept() {
            return Vec::new();
        }
        let words: Vec<String> = match self.read(NAME) {
            Some(text) => text
                .lines()
                .map(str::trim)
                .filter(|line| !line.is_empty() && !line.starts_with('#'))
                .map(str::to_string)
                .collect(),
            None => {
                self.write(NAME, &basis_protocol::wordfilter::default_file_contents());
                let path = self.path(NAME);
                info!("Created default chat word filter file: {}", path.display());
                basis_protocol::wordfilter::default_words_vec()
            }
        };
        info!(
            "Loaded {} words into chat filter (using homoglyph + trigram detection)",
            words.len()
        );
        words
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn folder(name: &str) -> (PathBuf, ServerConfig) {
        let folder = std::env::temp_dir().join(format!("basis-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&folder);
        std::fs::create_dir_all(&folder).unwrap();
        let config = ServerConfig {
            config_path: folder.join("config.xml").display().to_string(),
            ..ServerConfig::default()
        };
        (folder, config)
    }

    #[test]
    fn admins_are_read_from_a_string_array() {
        let (folder, config) = folder("admins");
        assert!(Files(&config).admins().is_empty());
        let created = std::fs::read_to_string(folder.join("admins.xml")).unwrap();
        assert!(created.contains("<ArrayOfString>"));
        let list = "<ArrayOfString><string>did:key:one</string><string> did:key:two </string></ArrayOfString>";
        std::fs::write(folder.join("admins.xml"), list).unwrap();
        let expected = ["did:key:one", "did:key:two"].map(String::from);
        assert_eq!(Files(&config).admins(), expected.into());
        std::fs::remove_dir_all(folder).unwrap();
    }

    #[test]
    fn nothing_is_touched_without_file_support() {
        let (folder, mut config) = folder("no-files");
        config.has_file_support = false;
        let files = Files(&config);
        assert!(files.admins().is_empty() && files.blocked_words().is_empty());
        files.save_bans(&files.bans());
        files.save_mutes(&files.mutes());
        files.save_allowlist(&files.allowlist());
        files.save_permissions(&files.permissions());
        assert_eq!(std::fs::read_dir(&folder).unwrap().count(), 0);
        std::fs::remove_dir_all(folder).unwrap();
    }

    #[test]
    fn permissions_receive_the_csharp_defaults() {
        let (folder, config) = folder("permissions");
        std::fs::write(
            folder.join(PERMISSIONS),
            r#"<?xml version="1.0" encoding="utf-8"?>
<Permissions>
  <Groups>
    <Group name="admin"><Parent name="default" /></Group>
  </Groups>
  <Users>
    <User uuid="did:key:admin"><Group name="admin" /></User>
  </Users>
</Permissions>"#,
        )
        .unwrap();
        let store = Files(&config).permissions();
        for (uuid, all) in [("did:key:admin", true), ("did:key:regular", false)] {
            let rights = store.effective(uuid);
            assert_eq!(rights.has(basis_permissions::nodes::ALL), all);
            assert!(rights.has("basis.resource.load.world"));
            assert!(rights.has("basis.resource.load.prop"));
        }
        std::fs::remove_dir_all(folder).unwrap();
    }
}
