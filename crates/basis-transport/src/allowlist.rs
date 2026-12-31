//! C#-compatible file-backed allowlist (BasisAllowList.txt), in the order players were added.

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

    pub fn parse(text: &str) -> Self {
        let mut list = Self::default();
        for line in text.lines() {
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

    /// Contents of the file.
    pub fn text(&self) -> String {
        self.entries.iter().map(|id| format!("{id}\n")).collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn allowlist_keeps_its_order_and_persists() {
        let mut list = AllowList::default();
        assert!(list.add(" did:key:b\r\n") && list.add("did:key:a"));
        assert!(!list.add("did:key:b") && !list.add(" ") && !list.add(&"x".repeat(257)));
        let mut loaded = AllowList::parse(&list.text());
        assert_eq!(loaded.entries(), ["did:key:b", "did:key:a"]);
        assert!(loaded.remove("did:key:b") && !loaded.remove("did:key:b"));
        assert!(!loaded.is_allowed("did:key:b"));
    }
}
