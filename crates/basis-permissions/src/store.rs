//! C#-compatible permissions.xml store and effective permission resolution.

use std::collections::{HashMap, HashSet};
use std::path::Path;

pub const NODE_ALL: &str = "*";
pub const NODE_HELP: &str = "basis.command.help";
pub const NODE_CHAT_LOCK_BYPASS: &str = "basis.chat.lockbypass";
pub const NODE_VOICE_LOCK_BYPASS: &str = "basis.voice.lockbypass";
pub const NODE_RESOURCE_LOCK_BYPASS_AVATAR: &str = "basis.resource.lockbypass.avatar";
pub const NODE_RESOURCE_LOCK_BYPASS_PROP: &str = "basis.resource.lockbypass.prop";
pub const NODE_RESOURCE_LOCK_BYPASS_WORLD: &str = "basis.resource.lockbypass.world";
pub const NODE_RESOURCE_LOCK_BYPASS_SERVER: &str = "basis.resource.lockbypass.server";

const DEFAULT_NODES: &[&str] = &[
    NODE_HELP,
    "basis.resource.load.prop",
    "basis.resource.unload.prop",
    "basis.resource.load.avatar",
    "basis.resource.unload.avatar",
    "basis.resource.load.world",
    "basis.resource.unload.world",
    "basis.ownership.transfer",
    "basis.ownership.remove",
    "basis.ownership.get",
    "basis.contentshare.delete",
    "basis.contentshare.create",
    "basis.storage.use",
    "basis.screenshare",
];

const MODERATOR_NODES: &[&str] = &[
    "basis.moderation",
    "basis.moderation.ban",
    "basis.moderation.kick",
    "basis.moderation.ipban",
    "basis.moderation.unban",
    "basis.moderation.unbanip",
    "basis.moderation.message",
    "basis.moderation.messageall",
    "basis.moderation.teleport",
    "basis.moderation.announce",
    "basis.moderation.globallock",
    "basis.moderation.headlessaudio",
    "basis.moderation.opusbitrate",
    "basis.moderation.fullqualitybroadcast",
    "basis.moderation.forceavatar",
    "basis.moderation.locomotion",
    "basis.moderation.mute",
    "basis.moderation.rename",
    "basis.permissions.view",
    NODE_RESOURCE_LOCK_BYPASS_AVATAR,
    NODE_RESOURCE_LOCK_BYPASS_PROP,
    NODE_RESOURCE_LOCK_BYPASS_WORLD,
    NODE_RESOURCE_LOCK_BYPASS_SERVER,
    NODE_CHAT_LOCK_BYPASS,
    NODE_VOICE_LOCK_BYPASS,
];

/// Names that differ only in case are the same name, as with C# `OrdinalIgnoreCase`.
fn fold(name: &str) -> String {
    name.trim().to_uppercase()
}

#[derive(Default, Debug, Clone)]
pub struct Names(Vec<String>);

impl Names {
    pub fn contains(&self, name: &str) -> bool {
        self.0.iter().any(|known| fold(known) == fold(name))
    }

    /// False if it was there already.
    pub fn insert(&mut self, name: &str) -> bool {
        let new = !self.contains(name);
        if new {
            self.0.push(name.trim().to_string());
        }
        new
    }

    pub fn remove(&mut self, name: &str) -> bool {
        let before = self.0.len();
        self.0.retain(|known| fold(known) != fold(name));
        self.0.len() != before
    }

    pub fn iter(&self) -> std::slice::Iter<'_, String> {
        self.0.iter()
    }

    pub fn len(&self) -> usize {
        self.0.len()
    }

    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }
}

#[derive(Default, Debug, Clone)]
pub struct PermissionUser {
    pub uuid: String,
    pub nodes: Names,
    pub groups: Names,
}

#[derive(Default, Debug, Clone)]
pub struct PermissionGroup {
    pub name: String,
    pub nodes: Names,
    pub parents: Names,
}

#[derive(Default, Debug, Clone)]
pub struct PermissionStore {
    /// Keyed by [`fold`]ed name.
    users: HashMap<String, PermissionUser>,
    groups: HashMap<String, PermissionGroup>,
    seeded: HashMap<String, (String, Names)>,
}

impl PermissionStore {
    pub fn with_defaults() -> Self {
        let mut store = Self::default();
        store.ensure_defaults();
        store
    }

    /// C# `PermissionManager.EnsureDefaults`: seed the built-in groups and nodes into a
    /// store loaded from disk. Nodes already recorded in `<SeededDefaults>` are not added
    /// again, so an operator who removed one from the group keeps that removal across
    /// restarts. A group that already exists keeps its configured parents.
    pub fn ensure_defaults(&mut self) {
        self.seed_group("default", None, DEFAULT_NODES);
        self.seed_group("moderator", Some("default"), MODERATOR_NODES);
        self.seed_group("admin", Some("moderator"), &[NODE_ALL]);
    }

    fn seed_group(&mut self, name: &str, parent: Option<&str>, nodes: &[&str]) {
        let new = !self.groups.contains_key(&fold(name));
        let group = self.group_mut(name);
        if let (true, Some(parent)) = (new, parent) {
            group.parents.insert(parent);
        }
        let mut denied: Vec<&str> = nodes.to_vec();
        denied.retain(|node| group.nodes.contains(&format!("-{node}")));
        let seeded = &mut self.seeded_mut(name).1;
        if new {
            *seeded = Names::default();
        }
        let mut wanted = Vec::new();
        for node in nodes {
            if seeded.insert(node) && !denied.contains(node) {
                wanted.push(*node);
            }
        }
        for node in wanted {
            self.group_mut(name).nodes.insert(node);
        }
    }

    fn group_mut(&mut self, name: &str) -> &mut PermissionGroup {
        self.groups
            .entry(fold(name))
            .or_insert_with(|| PermissionGroup {
                name: name.to_string(),
                ..Default::default()
            })
    }

    fn seeded_mut(&mut self, name: &str) -> &mut (String, Names) {
        self.seeded
            .entry(fold(name))
            .or_insert_with(|| (name.to_string(), Names::default()))
    }

    /// C# `GetOrCreateUser`: whoever gets a record of their own keeps the default group.
    fn user_mut(&mut self, uuid: &str) -> &mut PermissionUser {
        self.users.entry(fold(uuid)).or_insert_with(|| {
            let mut groups = Names::default();
            groups.insert("default");
            PermissionUser {
                uuid: uuid.to_string(),
                groups,
                ..Default::default()
            }
        })
    }

    pub fn load(path: &Path) -> std::io::Result<Self> {
        let text = std::fs::read_to_string(path)?;
        Ok(Self::parse(&text))
    }

    pub fn parse(text: &str) -> Self {
        let mut store = Self::default();
        let mut section = Section::None;
        let mut group: Option<String> = None;
        let mut user: Option<String> = None;
        let mut seeded: Option<String> = None;

        let mut rest = text;
        while let Some(start) = rest.find('<') {
            if let Some(comment) = rest[start..].strip_prefix("<!--") {
                rest = comment.split_once("-->").map_or("", |(_, after)| after);
                continue;
            }
            let Some(end) = rest[start..].find('>').map(|offset| start + offset) else {
                break;
            };
            let raw_tag = &rest[start + 1..end];
            rest = &rest[end + 1..];
            let closing = raw_tag.starts_with('/');
            let body = raw_tag.trim_start_matches('/').trim_end_matches('/').trim();
            let name = body.split_whitespace().next().unwrap_or("");
            match (closing, name) {
                (false, "Groups") => section = Section::Groups,
                (false, "Users") => section = Section::Users,
                (false, "SeededDefaults") => section = Section::Seeded,
                (false, "Group") => {
                    let value = attr(body, "name");
                    match section {
                        Section::Groups => {
                            if !value.is_empty() {
                                store.group_mut(&value);
                                group = Some(value);
                            }
                        }
                        Section::Users => {
                            if let (Some(uuid), false) = (user.clone(), value.is_empty()) {
                                if let Some(existing) = store.users.get_mut(&fold(&uuid)) {
                                    existing.groups.insert(&value);
                                }
                            }
                        }
                        Section::Seeded => {
                            if !value.is_empty() {
                                store.seeded_mut(&value);
                                seeded = Some(value);
                            }
                        }
                        Section::None => {}
                    }
                }
                (false, "User") => {
                    let uuid = attr(body, "uuid");
                    if !uuid.is_empty() {
                        store
                            .users
                            .entry(fold(&uuid))
                            .or_insert_with(|| PermissionUser {
                                uuid: uuid.clone(),
                                ..Default::default()
                            });
                        user = Some(uuid);
                    }
                }
                (false, "Parent") => {
                    if let Some(group_name) = group.as_ref() {
                        let parent = attr(body, "name");
                        if !parent.is_empty() {
                            if let Some(existing) = store.groups.get_mut(&fold(group_name)) {
                                existing.parents.insert(&parent);
                            }
                        }
                    }
                }
                (false, "Node") => {
                    let mut value = attr(body, "value");
                    if value.is_empty() {
                        continue;
                    }
                    value = migrate_legacy_node(value.trim());
                    match section {
                        Section::Groups => {
                            if let Some(group_name) = group.as_ref() {
                                if let Some(existing) = store.groups.get_mut(&fold(group_name)) {
                                    existing.nodes.insert(&value);
                                }
                            }
                        }
                        Section::Users => {
                            if let Some(uuid) = user.as_ref() {
                                if let Some(existing) = store.users.get_mut(&fold(uuid)) {
                                    existing.nodes.insert(&value);
                                }
                            }
                        }
                        Section::Seeded => {
                            if let Some(name) = seeded.as_ref() {
                                store.seeded_mut(name).1.insert(&value);
                            }
                        }
                        Section::None => {}
                    }
                }
                (true, "Group") => {
                    if section == Section::Groups {
                        group = None;
                    } else if section == Section::Seeded {
                        seeded = None;
                    }
                }
                (true, "User") => user = None,
                (true, "Groups") => {
                    section = Section::None;
                    group = None;
                }
                (true, "Users") => {
                    section = Section::None;
                    user = None;
                }
                (true, "SeededDefaults") => {
                    section = Section::None;
                    seeded = None;
                }
                _ => {}
            }
            // Self-closing elements have no EndElement event.
            if raw_tag.ends_with('/') {
                match name {
                    "Group" if section == Section::Groups => group = None,
                    "Group" if section == Section::Seeded => seeded = None,
                    "User" => user = None,
                    _ => {}
                }
            }
        }
        store
    }

    pub fn effective(&self, uuid: &str) -> EffectivePermissions {
        let mut decisions = HashMap::new();
        let mut visited = HashSet::new();
        match self.users.get(&fold(uuid)) {
            Some(user) => {
                for group in user.groups.iter() {
                    self.apply_group(group, &mut visited, &mut decisions);
                }
                apply_nodes(&user.nodes, &mut decisions);
            }
            None => self.apply_group("default", &mut visited, &mut decisions),
        }
        EffectivePermissions { decisions }
    }

    fn apply_group(
        &self,
        name: &str,
        visited: &mut HashSet<String>,
        decisions: &mut HashMap<String, (String, bool)>,
    ) {
        if !visited.insert(fold(name)) {
            return;
        }
        let Some(group) = self.groups.get(&fold(name)) else {
            return;
        };
        for parent in group.parents.iter() {
            self.apply_group(parent, visited, decisions);
        }
        apply_nodes(&group.nodes, decisions);
    }

    // Edits return whether they changed anything. Blank names never do.

    pub fn set_user_group(&mut self, uuid: &str, group: &str, add: bool) -> bool {
        if uuid.trim().is_empty() || group.trim().is_empty() {
            return false;
        }
        if add {
            return self.user_mut(uuid).groups.insert(group);
        }
        self.users
            .get_mut(&fold(uuid))
            .is_some_and(|user| user.groups.remove(group))
    }

    pub fn set_user_node(&mut self, uuid: &str, node: &str, add: bool) -> bool {
        if uuid.trim().is_empty() || node.trim().is_empty() {
            return false;
        }
        if add {
            return self.user_mut(uuid).nodes.insert(node);
        }
        self.users
            .get_mut(&fold(uuid))
            .is_some_and(|user| user.nodes.remove(node))
    }

    pub fn set_group_node(&mut self, group: &str, node: &str, add: bool) -> bool {
        if group.trim().is_empty() || node.trim().is_empty() {
            return false;
        }
        if add {
            return self.group_mut(group).nodes.insert(node);
        }
        self.groups
            .get_mut(&fold(group))
            .is_some_and(|group| group.nodes.remove(node))
    }

    pub fn set_group_parent(&mut self, group: &str, parent: &str, add: bool) -> bool {
        if group.trim().is_empty() || parent.trim().is_empty() {
            return false;
        }
        if add {
            return self.group_mut(group).parents.insert(parent);
        }
        self.groups
            .get_mut(&fold(group))
            .is_some_and(|group| group.parents.remove(parent))
    }

    pub fn create_group(&mut self, group: &str) {
        self.group_mut(group);
    }

    pub fn delete_group(&mut self, group: &str) -> bool {
        if self.groups.remove(&fold(group)).is_none() {
            return false;
        }
        for user in self.users.values_mut() {
            user.groups.remove(group);
        }
        for existing in self.groups.values_mut() {
            existing.parents.remove(group);
        }
        true
    }

    pub fn save(&self, path: &Path) -> std::io::Result<()> {
        if let Some(parent) = path.parent() {
            if !parent.as_os_str().is_empty() {
                std::fs::create_dir_all(parent)?;
            }
        }
        let mut xml =
            String::from("<?xml version=\"1.0\" encoding=\"utf-8\"?>\n<Permissions>\n  <Groups>\n");
        for group in self.groups.values() {
            xml.push_str(&format!("    <Group name=\"{}\">\n", escape(&group.name)));
            for parent in group.parents.iter() {
                xml.push_str(&format!("      <Parent name=\"{}\" />\n", escape(parent)));
            }
            for node in group.nodes.iter() {
                xml.push_str(&format!("      <Node value=\"{}\" />\n", escape(node)));
            }
            xml.push_str("    </Group>\n");
        }
        xml.push_str("  </Groups>\n  <Users>\n");
        for user in self.users.values() {
            xml.push_str(&format!("    <User uuid=\"{}\">\n", escape(&user.uuid)));
            for group in user.groups.iter() {
                xml.push_str(&format!("      <Group name=\"{}\" />\n", escape(group)));
            }
            for node in user.nodes.iter() {
                xml.push_str(&format!("      <Node value=\"{}\" />\n", escape(node)));
            }
            xml.push_str("    </User>\n");
        }
        xml.push_str("  </Users>\n  <SeededDefaults>\n");
        for (group, nodes) in self.seeded.values() {
            xml.push_str(&format!("    <Group name=\"{}\">\n", escape(group)));
            for node in nodes.iter() {
                xml.push_str(&format!("      <Node value=\"{}\" />\n", escape(node)));
            }
            xml.push_str("    </Group>\n");
        }
        xml.push_str("  </SeededDefaults>\n</Permissions>\n");
        std::fs::write(path, xml)
    }

    pub fn groups(&self) -> impl Iterator<Item = &PermissionGroup> {
        self.groups.values()
    }

    pub fn users(&self) -> impl Iterator<Item = &PermissionUser> {
        self.users.values()
    }

    pub fn is_in_group(&self, uuid: &str, target: &str) -> bool {
        if uuid.trim().is_empty() || target.trim().is_empty() {
            return false;
        }
        let mut visited = HashSet::new();
        match self.users.get(&fold(uuid)) {
            Some(user) => user
                .groups
                .iter()
                .any(|group| self.group_inherits(group, target, &mut visited)),
            None => self.group_inherits("default", target, &mut visited),
        }
    }

    fn group_inherits(&self, name: &str, target: &str, visited: &mut HashSet<String>) -> bool {
        if !visited.insert(fold(name)) {
            return false;
        }
        fold(name) == fold(target)
            || self.groups.get(&fold(name)).is_some_and(|group| {
                group
                    .parents
                    .iter()
                    .any(|parent| self.group_inherits(parent, target, visited))
            })
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Section {
    None,
    Groups,
    Users,
    Seeded,
}

/// A deny always wins over an allow of the same node.
fn apply_nodes(nodes: &Names, decisions: &mut HashMap<String, (String, bool)>) {
    for raw in nodes.iter() {
        let (node, allow) = match raw.trim().strip_prefix('-') {
            Some(denied) => (denied.trim(), false),
            None => (raw.trim(), true),
        };
        if node.is_empty() {
            continue;
        }
        let decision = decisions
            .entry(fold(node))
            .or_insert_with(|| (node.to_string(), allow));
        decision.1 &= allow;
    }
}

fn escape(value: &str) -> String {
    value
        .replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
        .replace('\'', "&apos;")
        // As they are, a reader would take them for spaces.
        .replace('\t', "&#x9;")
        .replace('\n', "&#xA;")
        .replace('\r', "&#xD;")
}

/// Undoes [`escape`], and whatever else another program may have written.
fn unescape(value: &str) -> String {
    let mut parts = value.split('&');
    let mut out = parts.next().unwrap_or_default().to_string();
    for part in parts {
        let known = part.split_once(';').and_then(|(name, rest)| {
            let c = match name {
                "amp" => '&',
                "lt" => '<',
                "gt" => '>',
                "quot" => '"',
                "apos" => '\'',
                _ => {
                    let number = name.strip_prefix('#')?;
                    let code = match number.strip_prefix('x') {
                        Some(hex) => u32::from_str_radix(hex, 16),
                        None => number.parse(),
                    };
                    char::from_u32(code.ok()?)?
                }
            };
            Some((c, rest))
        });
        match known {
            Some((c, rest)) => {
                out.push(c);
                out.push_str(rest);
            }
            None => {
                out.push('&');
                out.push_str(part);
            }
        }
    }
    out
}

fn attr(tag: &str, key: &str) -> String {
    let needle = format!("{key}=");
    let Some(start) = tag.find(&needle) else {
        return String::new();
    };
    let rest = &tag[start + needle.len()..];
    let Some(quote) = rest.chars().next() else {
        return String::new();
    };
    if quote != '"' && quote != '\'' {
        return String::new();
    }
    let rest = &rest[quote.len_utf8()..];
    rest.find(quote)
        .map(|end| unescape(&rest[..end]))
        .unwrap_or_default()
}

fn migrate_legacy_node(node: &str) -> String {
    // C# PermissionXml.MigrateLegacyNode: retired spellings are rewritten on load so an
    // existing grant/deny keeps working. The negated form must migrate too, or the deny
    // silently stops denying.
    const LEGACY: &str = "basis.moderation.shout";
    const CURRENT: &str = "basis.moderation.announce";
    match node.strip_prefix('-') {
        Some(value) if value.eq_ignore_ascii_case(LEGACY) => format!("-{CURRENT}"),
        Some(_) => node.to_string(),
        None if node.eq_ignore_ascii_case(LEGACY) => CURRENT.to_string(),
        None => node.to_string(),
    }
}

#[derive(Debug, Clone)]
pub struct EffectivePermissions {
    /// By [`fold`]ed node: the node as written and whether it is allowed.
    decisions: HashMap<String, (String, bool)>,
}

impl EffectivePermissions {
    pub fn has(&self, node: &str) -> bool {
        let node = fold(node);
        if node.is_empty() {
            return false;
        }
        if let Some((_, allowed)) = self.decisions.get(&node) {
            return *allowed;
        }
        let mut current = node.as_str();
        while let Some(index) = current.rfind('.') {
            current = &current[..index];
            if let Some((_, allowed)) = self.decisions.get(&format!("{current}.*")) {
                return *allowed;
            }
        }
        self.decisions
            .get(NODE_ALL)
            .is_some_and(|(_, allowed)| *allowed)
    }

    fn rules(&self, wanted: bool) -> Vec<String> {
        let rules = self.decisions.values();
        rules
            .filter(|(_, allowed)| *allowed == wanted)
            .map(|(node, _)| node.clone())
            .collect()
    }

    pub fn allowed_rules(&self) -> Vec<String> {
        self.rules(true)
    }

    pub fn denied_rules(&self) -> Vec<String> {
        self.rules(false)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const XML: &str = r#"<Permissions>
  <Groups>
    <Group name="default"><Node value="basis.command.help"/></Group>
    <Group name="moderator"><Parent name="default"/><Node value="basis.moderation.ban"/></Group>
    <Group name="admin"><Parent name="moderator"/><Node value="*"/></Group>
  </Groups>
  <Users>
    <User uuid="did:key:mod"><Group name="moderator"/></User>
    <User uuid="did:key:admin"><Group name="admin"/></User>
    <User uuid="did:key:banned"><Group name="default"/><Node value="-basis.command.help"/></User>
  </Users>
  <SeededDefaults/>
</Permissions>"#;

    #[test]
    fn resolves_groups_parents_and_denies() {
        let store = PermissionStore::parse(XML);
        let moderator = store.effective("did:key:mod");
        assert!(moderator.has("basis.moderation.ban"));
        assert!(moderator.has("basis.command.help"));
        let banned = store.effective("did:key:banned");
        assert!(!banned.has("basis.command.help"));
        let unknown = store.effective("did:key:new");
        assert!(unknown.has("basis.command.help"));
    }

    #[test]
    fn wildcard_admin_has_everything() {
        let store = PermissionStore::parse(XML);
        let admin = store.effective("did:key:admin");
        assert!(admin.has("basis.anything.at.all"));
    }

    #[test]
    fn legacy_shout_nodes_migrate_to_announce_on_load() {
        let text = r#"<Permissions>
  <Groups>
    <Group name="default">
      <Node value="basis.moderation.shout" />
      <Node value="-basis.moderation.shout" />
    </Group>
  </Groups>
  <Users />
</Permissions>"#;
        let store = PermissionStore::parse(text);
        let nodes = &store.groups["DEFAULT"].nodes;
        assert!(nodes.contains("basis.moderation.announce"));
        assert!(nodes.contains("-basis.moderation.announce"));
        assert!(!nodes.contains("basis.moderation.shout"));
    }

    #[test]
    fn permission_edits_round_trip_through_xml() {
        let mut store = PermissionStore::parse(XML);
        assert!(store.delete_group("moderator"));
        store.create_group("helpers");
        store.set_group_node("helpers", "basis.command.help", true);
        store.set_user_group("did:key:new", "helpers", true);
        store.set_user_node("did:key:new", "basis.custom", true);
        store.set_user_node("did:key:banned", "-basis.command.help", false);
        let path = std::env::current_dir()
            .unwrap()
            .join(format!("basis-permissions-edit-{}.xml", std::process::id()));
        store.save(&path).unwrap();
        let loaded = PermissionStore::load(&path).unwrap();
        assert!(loaded.is_in_group("did:key:new", "helpers"));
        assert!(loaded.effective("did:key:new").has("basis.custom"));
        assert!(loaded.effective("did:key:banned").has("basis.command.help"));
        assert!(!loaded.groups.contains_key("MODERATOR"));
        let _ = std::fs::remove_file(path);
    }

    #[test]
    fn any_name_survives_the_file() {
        let team = "R&D &amp; \"<\u{E9}>'\t1\n2\r3";
        let path = std::env::temp_dir().join(format!("basis-names-{}.xml", std::process::id()));
        let mut store = PermissionStore::with_defaults();
        store.set_group_node(team, "custom.<a>&b", true);
        store.set_user_group("did:key:a&b", team, true);
        for _ in 0..3 {
            store.save(&path).unwrap();
            store = PermissionStore::load(&path).unwrap();
        }
        let _ = std::fs::remove_file(path);
        assert_eq!(store.groups().count(), 4);
        assert!(store.groups().any(|group| group.name == team));
        assert!(store.users().any(|user| user.uuid == "did:key:a&b"));
        assert!(store.effective("did:key:a&b").has("custom.<a>&b"));
    }

    #[test]
    fn other_spellings_are_understood_and_comments_are_not_read() {
        let text = r#"<Permissions><Groups><Group name="a&#38;b&#x21;&unknown;&"/></Groups><Users>
  <!-- <User uuid="one"><Group name="admin"/></User> <User uuid="two"><Group name="admin"/></User> -->
</Users></Permissions>"#;
        let store = PermissionStore::parse(text);
        let names: Vec<_> = store.groups().map(|group| &group.name).collect();
        assert_eq!(names, ["a&b!&unknown;&"]);
        assert_eq!(store.users().count(), 0);
    }

    #[test]
    fn loaded_file_gets_csharp_default_groups_and_admin_wildcard() {
        // What the first-boot wizard writes: an admin group with only a parent, no nodes.
        let text = r#"<Permissions>
  <Groups>
    <Group name="admin"><Parent name="default" /></Group>
  </Groups>
  <Users>
    <User uuid="did:key:admin"><Group name="admin" /></User>
  </Users>
</Permissions>"#;
        let mut store = PermissionStore::parse(text);
        store.ensure_defaults();

        let admin = store.effective("did:key:admin");
        assert!(admin.has(NODE_ALL));
        assert!(admin.has("basis.resource.load.world"));
        assert!(admin.has("basis.resource.load.prop"));
        assert!(admin.has(NODE_RESOURCE_LOCK_BYPASS_WORLD));

        let default = store.effective("did:key:anyone");
        assert!(default.has("basis.resource.load.world"));
        assert!(default.has("basis.resource.load.prop"));
        assert!(!default.has(NODE_ALL));
    }

    #[test]
    fn seeded_defaults_are_not_reapplied_after_operator_removal() {
        let text = r#"<Permissions>
  <Groups>
    <Group name="default"><Node value="basis.command.help" /></Group>
  </Groups>
  <Users>
    <User uuid="did:key:any" />
  </Users>
  <SeededDefaults>
    <Group name="default">
      <Node value="basis.command.help" />
      <Node value="basis.resource.load.prop" />
    </Group>
  </SeededDefaults>
</Permissions>"#;
        let mut store = PermissionStore::parse(text);
        store.ensure_defaults();
        assert!(!store
            .effective("did:key:any")
            .has("basis.resource.load.prop"));
    }

    #[test]
    fn saved_seeded_defaults_survive_a_round_trip() {
        let mut store = PermissionStore::parse(XML);
        store.ensure_defaults();
        store.set_group_node("default", "basis.resource.load.prop", false);
        let path = std::env::current_dir().unwrap().join(format!(
            "basis-permissions-seeded-{}.xml",
            std::process::id()
        ));
        store.save(&path).unwrap();

        let mut loaded = PermissionStore::load(&path).unwrap();
        loaded.ensure_defaults();
        assert!(!loaded
            .effective("did:key:mod")
            .has("basis.resource.load.prop"));
        assert!(loaded.effective("did:key:mod").has("basis.command.help"));
        let _ = std::fs::remove_file(path);
    }

    #[test]
    fn default_store_seeds_three_groups() {
        let store = PermissionStore::with_defaults();
        assert!(store.groups.contains_key("DEFAULT"));
        assert!(store.groups.contains_key("MODERATOR"));
        assert!(store.groups.contains_key("ADMIN"));
        assert!(store.effective("did:key:any").has(NODE_HELP));
    }

    #[test]
    fn names_ignore_case_and_edits_tell_whether_they_changed_anything() {
        let mut store = PermissionStore::with_defaults();
        assert!(store.set_group_node("Helpers", "-Basis.Resource.Load.Prop", true));
        assert!(!store.set_group_node("helpers", "-basis.resource.load.prop", true));
        assert!(store.set_user_group("did:key:A", "HELPERS", true));
        assert!(!store.set_user_group("did:key:a", "helpers", true));
        assert!(!store.set_user_group(" ", "helpers", true));
        let user = store.effective("DID:key:a");
        assert!(!user.has("basis.resource.load.prop"));
        assert!(user.has("BASIS.resource.load.world"), "still in default");
        assert!(store.is_in_group("did:key:a", "hELPers"));
    }
}
