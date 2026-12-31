//! C#-compatible permissions.xml model and first-boot admin seeding.

pub mod store;

pub use store::{
    EffectivePermissions, Names, PermissionGroup, PermissionStore, PermissionUser, NODE_ALL,
    NODE_CHAT_LOCK_BYPASS, NODE_HELP, NODE_RESOURCE_LOCK_BYPASS_AVATAR,
    NODE_RESOURCE_LOCK_BYPASS_PROP, NODE_RESOURCE_LOCK_BYPASS_SERVER,
    NODE_RESOURCE_LOCK_BYPASS_WORLD, NODE_VOICE_LOCK_BYPASS,
};

use std::path::Path;

/// The UUIDs in a list as an operator writes it, `$BasisFirstAdmin` for one.
pub fn split_admins(list: &str) -> Vec<&str> {
    list.split([',', ';', ' ', '\t', '\r', '\n'])
        .map(str::trim)
        .filter(|uuid| !uuid.is_empty())
        .collect()
}

/// Adds every one of `uuids` to the `admin` group and writes a
/// permissions.xml C# `PermissionXml.Load` can read. The file contains the
/// built-in default/moderator/admin groups and their `SeededDefaults`, exactly
/// like the C# setup wizard's `EnsureDefaults` + save. Returns the number added.
pub fn seed_first_admins(path: &Path, uuids: &[&str]) -> std::io::Result<usize> {
    if path.exists() {
        return Ok(0);
    }
    let mut uuids = uuids.to_vec();
    uuids.sort();
    uuids.dedup();
    if uuids.is_empty() {
        return Ok(0);
    }
    let mut store = PermissionStore::with_defaults();
    for uuid in &uuids {
        store.set_user_group(uuid, "admin", true);
    }
    store.save(path)?;
    Ok(uuids.len())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn seeds_admins_once() {
        let path = std::env::current_dir()
            .unwrap()
            .join(format!("basis-permissions-test-{}.xml", std::process::id()));
        let _ = std::fs::remove_file(&path);
        assert_eq!(
            seed_first_admins(&path, &split_admins("did:key:a, did:key:b did:key:a")).unwrap(),
            2
        );
        let text = std::fs::read_to_string(&path).unwrap();
        assert!(text.contains("uuid=\"did:key:a\""));
        assert!(text.contains("uuid=\"did:key:b\""));
        assert!(text.contains("<Node value=\"*\" />"));
        assert!(text.contains("<SeededDefaults>"));
        let store = PermissionStore::load(&path).unwrap();
        let admin = store.effective("did:key:a");
        assert!(admin.has(NODE_ALL));
        assert!(admin.has("basis.resource.load.world"));
        assert!(admin.has("basis.resource.load.prop"));
        assert_eq!(seed_first_admins(&path, &["did:key:c"]).unwrap(), 0);
        let _ = std::fs::remove_file(path);
    }
}
