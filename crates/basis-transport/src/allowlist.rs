//! C#-compatible file-backed allowlist (BasisAllowList.txt), in the order players were added.

use std::path::Path;

#[derive(Debug, Clone, Default)]
pub struct AllowList {
    entries: Vec<String>,
}

impl AllowList {
    pub const MAX_ID_LENGTH: usize = 256;

    /// `None` if nothing usable is left or it is too long.
    pub fn sanitize(id: &str) -> Option<String> {
        let id = id.replace(['\r', '\n'], "").trim().to_string();
        let length = id.encode_utf16().count();
        (1..=Self::MAX_ID_LENGTH).contains(&length).then_some(id)
    }

    pub fn load(path: &Path) -> Self {
        let mut list = Self::default();
        for line in std::fs::read_to_string(path).unwrap_or_default().lines() {
            list.add(line);
        }
        list
    }

    pub fn is_allowed(&self, id: &str) -> bool {
        self.entries.iter().any(|entry| entry == id)
    }

    pub fn entries(&self) -> &[String] {
        &self.entries
    }

    pub fn len(&self) -> usize {
        self.entries.len()
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// False if it cannot be added or is there already.
    pub fn add(&mut self, id: &str) -> bool {
        let Some(id) = Self::sanitize(id).filter(|id| !self.is_allowed(id)) else {
            return false;
        };
        self.entries.push(id);
        true
    }

    pub fn remove(&mut self, id: &str) -> bool {
        let before = self.entries.len();
        self.entries.retain(|entry| entry != id);
        self.entries.len() != before
    }

    pub fn save(&self, path: &Path) {
        let lines: String = self.entries.iter().map(|id| format!("{id}\n")).collect();
        if let Err(e) = basis_config::replace_file(path, &lines) {
            basis_logging::error!("Could not save {}: {e}", path.display());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn allowlist_keeps_its_order_and_persists() {
        let path = std::env::temp_dir().join(format!("basis-allowlist-{}.txt", std::process::id()));
        let mut list = AllowList::default();
        assert!(list.add(" did:key:b\r\n") && list.add("did:key:a"));
        assert!(!list.add("did:key:b") && !list.add(" ") && !list.add(&"x".repeat(257)));
        list.save(&path);
        let mut loaded = AllowList::load(&path);
        assert_eq!(loaded.entries(), ["did:key:b", "did:key:a"]);
        assert!(loaded.remove("did:key:b") && !loaded.remove("did:key:b"));
        assert!(!loaded.is_allowed("did:key:b"));
        let _ = std::fs::remove_file(path);
    }
}
