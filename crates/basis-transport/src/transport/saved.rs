//! Objects the server keeps, and freezing them: ports of C# `BasisNetworkResourceDisk`,
//! `BasisLoadableLoader`, `BasisNetworkResourceManagement.SetStatic` and the parts of
//! `BasisContentKeyRelay` that keep content open for those who come later.

use super::*;
use crate::content_keys::{self, SERVER};
use crate::xml;
use basis_protocol::dotnet;

const FOLDER: &str = "initialresources";
/// Misspellings earlier versions used.
const FORMER_FOLDERS: [&str; 3] = ["initalresources", "initialressources", "intialresources"];
const EXAMPLE: &str = include_str!("example-resource.xml");
const SAVE_TO_DISK: &str = "basis.resource.savetodisk";
const TRANSFORM: [&str; 10] = [
    "PositionX",
    "PositionY",
    "PositionZ",
    "QuaternionX",
    "QuaternionY",
    "QuaternionZ",
    "QuaternionW",
    "ScaleX",
    "ScaleY",
    "ScaleZ",
];

/// Why the server asks the players for keys.
pub(super) enum KeyFetch {
    /// To open this address for those who join after its loader has left.
    Keep(String),
    Save(ModifyResource),
}

fn read(text: &str) -> Option<Resource> {
    text.contains("<BasisLoadableConfiguration").then_some(())?;
    let flag = |name| matches!(xml::text(text, name).as_str(), "true" | "1");
    let mode = xml::text(text, "Mode");
    // Without rotation and scale an object stands upright in its own size.
    let mut transform = [0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 1.0, 1.0, 1.0, 1.0];
    for (value, name) in transform.iter_mut().zip(TRANSFORM) {
        let given = xml::text(text, name);
        if !given.is_empty() {
            *value = given.parse().ok()?;
        }
    }
    let static_admin = flag("StaticAdminLocked");
    Some(Resource {
        mode: if mode.is_empty() {
            0
        } else {
            mode.parse().ok()?
        },
        id: xml::text(text, "LoadedNetID"),
        password: xml::text(text, "UnlockPassword"),
        url: xml::text(text, "CombinedURL"),
        creator: String::new(),
        admin_locked: true,
        persistent: flag("Persist"),
        is_static: flag("Static") || static_admin,
        static_admin,
        modify_scale: flag("ModifyScale"),
        strategy: 0,
        transform,
    })
}

fn write(resource: &Resource, password: &str) -> String {
    let flag = |name: &str, value: bool| xml::element(name, if value { "true" } else { "false" });
    let mut fields = vec![
        xml::element("Mode", &resource.mode.to_string()),
        xml::element("LoadedNetID", &resource.id),
        xml::element("UnlockPassword", password),
        xml::element("CombinedURL", &resource.url),
    ];
    for (name, value) in TRANSFORM.iter().zip(resource.transform) {
        fields.push(xml::element(name, &dotnet::float(value)));
    }
    fields.push(flag("Persist", true));
    fields.push(flag("ModifyScale", resource.modify_scale));
    fields.push(flag("Static", resource.is_static));
    fields.push(flag("StaticAdminLocked", resource.static_admin));
    let kind = "BasisLoadableConfiguration";
    let fields = fields.join("\n  ");
    format!("<?xml version=\"1.0\" encoding=\"utf-8\"?>\n<{kind}>\n  {fields}\n</{kind}>")
}

/// Ids come from clients, so only harmless ones become part of a file name.
fn file_name(id: &str) -> String {
    let harmless = |c: char| c.is_ascii_alphanumeric() || matches!(c, '-' | '_');
    if (1..=96).contains(&id.len()) && id.chars().all(harmless) {
        return format!("saved-{id}.xml");
    }
    use sha2::{Digest, Sha256};
    let digest = Sha256::digest(id);
    let hex: String = digest[..16]
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect();
    format!("saved-{hex}.xml")
}

/// Never leaves half a file behind.
fn replace_file(file: &std::path::Path, content: &str) -> io::Result<()> {
    xml::check(content)?;
    if let Some(folder) = file.parent() {
        std::fs::create_dir_all(folder)?;
    }
    let mut temporary = file.as_os_str().to_owned();
    temporary.push(".tmp");
    std::fs::write(&temporary, content)?;
    std::fs::rename(&temporary, file)
}

fn unique_id() -> String {
    let day = chrono::Utc::now().format("%Y%m%d");
    format!("{:032x}{day}", rand::random::<u128>())
}

impl Server {
    /// Loads what is saved, at startup.
    pub(super) fn load_saved_resources(&mut self) {
        let Some(folder) = self.saved_folder.clone() else {
            return;
        };
        for former in FORMER_FOLDERS {
            let former = folder.with_file_name(former);
            if former.is_dir() && !folder.exists() {
                if let Err(e) = std::fs::rename(&former, &folder) {
                    error!("Failed to migrate {}: {e}", former.display());
                }
            }
        }
        if !folder.exists() {
            let example = folder.join("ExampleConfigdisabled.xml[remove]");
            xml::write(&example, EXAMPLE);
        }
        let files = std::fs::read_dir(&folder).into_iter().flatten().flatten();
        let mut files: Vec<PathBuf> = files
            .map(|file| file.path())
            .filter(|file| file.extension().is_some_and(|kind| kind == "xml"))
            .collect();
        files.sort();
        for file in files {
            let text = std::fs::read_to_string(&file).unwrap_or_default();
            let Some(mut resource) = read(&text) else {
                error!("Could not read {}", file.display());
                continue;
            };
            if resource.id.is_empty() {
                resource.id = unique_id();
            }
            let id = resource.id.clone();
            info!("Loading saved content {}", resource.url);
            self.load_resource(resource, SERVER);
            self.saved_files.insert(id, file);
        }
    }

    pub(super) fn handle_modify_resource(
        &mut self,
        from: SocketAddr,
        payload: &[u8],
    ) -> Result<(), String> {
        let request = ModifyResource::parse(payload)?;
        match request.op {
            MODIFY_STATIC => self.set_static(from, request),
            MODIFY_SAVE_TO_DISK | MODIFY_REMOVE_FROM_DISK => {
                let reply = if !self.may(from, SAVE_TO_DISK) {
                    format!("No permission: {SAVE_TO_DISK}")
                } else if request.op == MODIFY_SAVE_TO_DISK {
                    self.save_resource(request)
                } else {
                    self.remove_saved(&request.id)
                };
                info!("{reply}");
                self.send_back(from, &reply);
            }
            _ => {}
        }
        Ok(())
    }

    fn set_static(&mut self, from: SocketAddr, mut request: ModifyResource) {
        let moderator = self.may(from, admin::PROTECTION);
        let peer = &self.peers[&from];
        let own = |creator: &str| peer.verified && !peer.did.is_empty() && peer.did == creator;
        let Some(current) = self.resources.get_mut(&request.id) else {
            return;
        };
        // Admin-locked implies frozen, and only a moderator may enter or leave that state.
        let admin = request.static_admin;
        let frozen = request.is_static || admin;
        let allowed = moderator || own(&current.creator) && !admin && !current.static_admin;
        let unchanged = (current.is_static, current.static_admin) == (frozen, admin);
        if !allowed || unchanged {
            return;
        }
        (current.is_static, current.static_admin) = (frozen, admin);
        request.is_static = frozen;
        request.mode = current.mode;
        self.update_saved(&request.id);
        self.broadcast_reliable_all(MODIFY_RESOURCE_CHANNEL, &request.build());
    }

    fn save_resource(&mut self, request: ModifyResource) -> String {
        const NO_FILES: &str =
            "This server does not write files, so content cannot be saved to it.";
        let folder = self.saved_folder.clone();
        let Some(folder) = folder.filter(|_| self.config.has_file_support) else {
            return NO_FILES.into();
        };
        let id = request.id.clone();
        let Some(mut resource) = self.resources.get(&id).cloned() else {
            return format!("Nothing is loaded with id {id}.");
        };
        if let Some(transform) = request.transform() {
            if resource.mode == 0 && transform.iter().all(|value| value.is_finite()) {
                resource.transform = transform;
                resource.modify_scale = true;
            }
        }
        let url = resource.url.clone();
        if content_keys::is_marker(self.secret_of(&resource)) {
            self.fetch_keys_to_save(&resource, request);
            return format!(
                "Getting the keys for {url} from the players who have it, then saving it."
            );
        }
        (resource.persistent, resource.admin_locked) = (true, true);
        let file = self.saved_files.get(&id).cloned();
        let file = file.unwrap_or_else(|| folder.join(file_name(&id)));
        if let Err(e) = replace_file(&file, &write(&resource, self.secret_of(&resource))) {
            return format!("Could not save {url}: {e}");
        }
        self.saved_files.insert(id.clone(), file);
        let state = saved_state(&resource, true);
        self.resources.insert(id, resource);
        self.publish_worlds();
        self.broadcast_reliable_all(MODIFY_RESOURCE_CHANNEL, &state);
        format!("Saved {url} to the server. It will load again after a restart.")
    }

    /// Rewrites the file of an object that changed.
    fn update_saved(&self, id: &str) {
        let Some((file, resource)) = self.saved_files.get(id).zip(self.resources.get(id)) else {
            return;
        };
        if let Err(e) = replace_file(file, &write(resource, self.secret_of(resource))) {
            let file = file.display();
            error!("Could not update saved resource file {file}: {e}");
        }
    }

    /// The object itself stays until it is removed or the server restarts.
    fn remove_saved(&mut self, id: &str) -> String {
        let Some(file) = self.saved_files.get(id) else {
            return "That item is not saved to the server.".into();
        };
        if let Err(e) = std::fs::remove_file(file) {
            if e.kind() != io::ErrorKind::NotFound {
                return format!("Could not remove the saved file: {e}");
            }
        }
        self.saved_files.remove(id);
        if let Some(resource) = self.resources.get(id) {
            let state = saved_state(resource, false);
            self.broadcast_reliable_all(MODIFY_RESOURCE_CHANNEL, &state);
        }
        "Removed from the server's saved content. It will not load after a restart.".into()
    }

    /// Somebody removed an object: without its file it would be back after a restart.
    pub(super) fn forget_saved(&mut self, id: &str) {
        self.custody.remove(id);
        let Some(file) = self.saved_files.remove(id) else {
            return;
        };
        let file = file.as_path();
        match std::fs::remove_file(file) {
            Ok(()) => info!("Deleted saved resource file {}", file.display()),
            Err(e) if e.kind() == io::ErrorKind::NotFound => {}
            Err(e) => error!("Could not delete {}: {e}", file.display()),
        }
    }

    /// Tells a joiner that an object is saved, if it is.
    pub(super) fn saved_state_of(&self, resource: &Resource) -> Option<Vec<u8>> {
        let saved = self.saved_files.contains_key(&resource.id);
        saved.then(|| saved_state(resource, true))
    }

    // ---- keys

    /// Keeps the password of an object, or its keys, and has clients ask the server for them.
    pub(super) fn take_custody(&mut self, resource: &mut Resource) {
        if resource.password.is_empty() || resource.url.is_empty() {
            return;
        }
        if content_keys::is_marker(&resource.password) {
            self.keep_keys(resource);
            return;
        }
        let marker = self.serve_keys(&resource.url, &resource.password);
        let password = std::mem::replace(&mut resource.password, marker);
        if !resource.id.is_empty() {
            self.custody.insert(resource.id.clone(), password);
        }
    }

    /// What clients get instead of a password.
    pub(super) fn serve_keys(&mut self, url: &str, password: &str) -> String {
        if password.is_empty() || url.is_empty() || content_keys::is_marker(password) {
            return password.to_string();
        }
        let content = content_keys::content_id(url);
        if self.content_keys.held(&content).is_none() {
            if let Some(grant) = content_keys::grant_from_token(password) {
                self.content_keys.hold(content, grant);
                self.flush_keys();
            } else {
                self.key_maker.prepare(content, url, password);
            }
        }
        content_keys::server_marker(&content)
    }

    /// Gets the keys of an object while whoever loaded it is here.
    fn keep_keys(&mut self, resource: &Resource) {
        let Some((origin, content)) = content_keys::parse_marker(&resource.password) else {
            return;
        };
        let content = content.unwrap_or_else(|| content_keys::content_id(&resource.url));
        if origin == SERVER || self.content_keys.held(&content).is_some() {
            return;
        }
        let ticket = self.content_keys.fetch(origin, content);
        let purpose = KeyFetch::Keep(resource.url.clone());
        self.key_fetches.insert(ticket, purpose);
        self.flush_keys();
    }

    fn secret_of<'a>(&'a self, resource: &'a Resource) -> &'a str {
        let kept = self.custody.get(&resource.id);
        kept.unwrap_or(&resource.password)
    }

    fn fetch_keys_to_save(&mut self, resource: &Resource, request: ModifyResource) {
        let Some((origin, content)) = content_keys::parse_marker(&resource.password) else {
            self.save_with_keys(request, None);
            return;
        };
        let content = content.unwrap_or_else(|| content_keys::content_id(&resource.url));
        if let Some(grant) = self.content_keys.held(&content).map(<[u8]>::to_vec) {
            self.save_with_keys(request, Some(&grant));
            return;
        }
        let ticket = self.content_keys.fetch(origin, content);
        self.key_fetches.insert(ticket, KeyFetch::Save(request));
        self.flush_keys();
    }

    fn save_with_keys(&mut self, request: ModifyResource, grant: Option<&[u8]>) {
        let Some(grant) = grant else {
            let id = &request.id;
            info!("Could not save {id}: nobody still here could share its keys with the server.");
            return;
        };
        let token = content_keys::token(grant);
        self.custody.insert(request.id.clone(), token);
        let result = self.save_resource(request);
        info!("{result}");
    }

    /// Sends what the ledger has to say and uses the keys that arrived.
    pub(super) fn flush_keys(&mut self) {
        for (player, message) in self.content_keys.take_out() {
            self.send_plugin(player, &message);
        }
        for (ticket, grant) in self.content_keys.take_fetched() {
            match self.key_fetches.remove(&ticket) {
                Some(KeyFetch::Save(request)) => self.save_with_keys(request, grant.as_deref()),
                Some(KeyFetch::Keep(url)) if grant.is_none() => {
                    warn!("Could not keep the keys for {url}: players joining after its loader leaves will not be able to open it.");
                }
                _ => {}
            }
        }
    }

    pub(super) fn update_keys(&mut self, now: Instant) {
        while let Some(prepared) = self.key_maker.finished() {
            match prepared.grant {
                Ok(grant) => self.content_keys.hold(prepared.content, grant),
                Err(e) => warn!("Could not prepare the keys for {}: {e}", prepared.url),
            }
        }
        self.content_keys.tick(now);
        self.flush_keys();
    }
}

/// C# `BasisNetworkResourceDisk.StateMessage`.
fn saved_state(resource: &Resource, saved: bool) -> Vec<u8> {
    let state = ModifyResource {
        id: resource.id.clone(),
        mode: resource.mode,
        is_static: resource.is_static,
        static_admin: resource.static_admin,
        op: MODIFY_DISK_STATE,
        saved,
        transform: Vec::new(),
    };
    state.build()
}

pub(super) fn default_folder() -> PathBuf {
    base_dir().join(FOLDER)
}

#[cfg(test)]
mod tests {
    use super::super::tests::*;
    use super::*;

    fn modify(server: &mut Server, from: SocketAddr, request: ModifyResource) {
        server
            .handle_modify_resource(from, &request.build())
            .unwrap();
    }

    fn request(op: u8) -> ModifyResource {
        ModifyResource {
            id: "p".into(),
            op,
            ..Default::default()
        }
    }

    fn told(server: &Server, to: SocketAddr) -> (String, Vec<ModifyResource>) {
        let sent = drain_outbox(server);
        let on = |channel: u8| {
            sent.iter()
                .filter(move |(addr, p)| *addr == to && p[3] / 4 == channel)
                .map(|(_, p)| &p[CHANNELED_HEADER..])
        };
        let reply = on(ADMIN_CHANNEL).next().unwrap_or_default();
        let reply = String::from_utf8_lossy(reply.get(3..).unwrap_or_default()).into_owned();
        let states = on(MODIFY_RESOURCE_CHANNEL).map(|m| ModifyResource::parse(m).unwrap());
        (reply, states.collect())
    }

    #[test]
    fn creators_freeze_objects_and_moderators_lock_them() {
        let (mut server, admin, alice, bob) = server_with_players();
        let load = client_load(0, "p", [false; 4], 0);
        server.handle_load_resource(alice, &load).unwrap();
        drain_outbox(&server);
        let mut apply = |from, is_static, static_admin| {
            let request = ModifyResource {
                mode: 1,
                is_static,
                static_admin,
                transform: vec![7; 40],
                ..request(MODIFY_STATIC)
            };
            modify(&mut server, from, request);
            let stored = &server.resources["p"];
            let state = (stored.is_static, stored.static_admin);
            (state, told(&server, bob).1.len())
        };
        assert_eq!(apply(bob, true, false), ((false, false), 0));
        assert_eq!(apply(alice, true, false), ((true, false), 1));
        assert_eq!(apply(alice, true, false), ((true, false), 0), "unchanged");
        assert_eq!(apply(alice, false, true), ((true, false), 0));
        assert_eq!(
            apply(admin, false, true),
            ((true, true), 1),
            "implies static"
        );
        assert_eq!(apply(alice, false, false), ((true, true), 0));
        assert_eq!(apply(admin, false, false), ((false, false), 1));
    }

    #[test]
    fn saved_objects_come_back_after_a_restart() {
        let folder = std::env::temp_dir().join(format!("basis-saved-{}", rand::random::<u32>()));
        let (mut server, admin, alice, bob) = server_with_players();
        server.config.has_file_support = true;
        server.saved_folder = Some(folder.clone());
        let mut load = Resource::parse(&client_load(0, "p", [false; 4], 0)).unwrap();
        load.password = "secret & more".into();
        load.url = "file:///x".into();
        server.handle_load_resource(alice, &load.build()).unwrap();
        assert!(content_keys::is_marker(&server.resources["p"].password));
        drain_outbox(&server);

        modify(&mut server, alice, request(MODIFY_SAVE_TO_DISK));
        assert!(told(&server, alice).0.starts_with("No permission"));
        let moved = [5.0f32, 0.0, 0.0, 0.0, 0.0, 0.0, 1.0, 2.0, 2.0, 2.0];
        let save = ModifyResource {
            transform: moved.iter().flat_map(|v| v.to_le_bytes()).collect(),
            ..request(MODIFY_SAVE_TO_DISK)
        };
        modify(&mut server, admin, save);
        let (reply, states) = told(&server, admin);
        assert!(reply.starts_with("Saved file:///x"), "{reply}");
        assert_eq!((states[0].op, states[0].saved), (MODIFY_DISK_STATE, true));
        leave(&mut server, alice);
        assert!(server.resources.contains_key("p"), "it outlives its loader");
        modify(
            &mut server,
            admin,
            ModifyResource {
                is_static: true,
                ..request(MODIFY_STATIC)
            },
        );

        let (mut later, admin, _, _) = server_with_players();
        later.config.has_file_support = true;
        later.saved_folder = Some(folder.clone());
        later.load_saved_resources();
        let back = &later.resources["p"];
        assert_eq!((back.transform, back.is_static), (moved, true));
        assert_eq!(later.custody["p"], "secret & more");
        assert_eq!(later.resources_for_joiner(9).len(), 2, "with its state");
        drain_outbox(&later);
        modify(&mut later, admin, request(MODIFY_REMOVE_FROM_DISK));
        let (reply, states) = told(&later, admin);
        assert!(reply.starts_with("Removed from"), "{reply}");
        assert!(!states[0].saved && later.resources.contains_key("p"));
        assert!(!folder.join("saved-p.xml").exists());

        modify(&mut server, admin, request(MODIFY_SAVE_TO_DISK));
        assert!(folder.join("saved-p.xml").exists());
        let unload = build_unload_resource(0, "p");
        server.handle_unload_resource(admin, &unload).unwrap();
        assert!(!folder.join("saved-p.xml").exists(), "removed means gone");
        let _ = (bob, std::fs::remove_dir_all(folder));
    }

    #[test]
    fn keys_only_players_have_are_fetched_before_saving() {
        let folder = std::env::temp_dir().join(format!("basis-saved-{}", rand::random::<u32>()));
        let (mut server, admin, alice, _) = server_with_players();
        server.config.has_file_support = true;
        server.saved_folder = Some(folder.clone());
        let mut load = Resource::parse(&client_load(0, "p", [false; 4], 0)).unwrap();
        load.password = "\u{1}basis-keyreq-v1:".into();
        server.handle_load_resource(alice, &load.build()).unwrap();
        assert_eq!(server.resources["p"].password, "\u{1}basis-keyreq-v1:2");
        modify(&mut server, admin, request(MODIFY_SAVE_TO_DISK));
        assert!(told(&server, admin).0.starts_with("Getting the keys"));
        assert!(server.saved_files.is_empty());
        let grant = [&[1, 0][..], &[7; 48]].concat();
        let content = content_keys::content_id(&server.resources["p"].url);
        server.content_keys.hold(content, grant);
        modify(&mut server, admin, request(MODIFY_SAVE_TO_DISK));
        assert!(server.custody["p"].contains("basis-keys-v1"));
        drain_outbox(&server);
        // C# fails here too: the text for the keys begins with a character XML cannot hold.
        modify(&mut server, admin, request(MODIFY_SAVE_TO_DISK));
        assert!(told(&server, admin).0.starts_with("Could not save"));
        assert!(server.saved_files.is_empty() && !folder.exists());
    }

    #[test]
    fn ids_cannot_escape_the_folder() {
        assert_eq!(file_name("a-b_1"), "saved-a-b_1.xml");
        for id in ["../../x", "", "a b", &"x".repeat(97)] {
            let name = file_name(id);
            assert_eq!(name.len(), "saved-.xml".len() + 32, "{name}");
        }
    }

    #[test]
    fn the_example_can_be_filled_in() {
        let read = read(EXAMPLE).unwrap();
        assert_eq!(read.transform, [0., 0., 0., 0., 0., 0., 1., 1., 1., 1.]);
        assert!(super::read("<Other/>").is_none());
    }
}
