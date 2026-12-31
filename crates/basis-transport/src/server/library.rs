//! The default library: one XML file per item in `defaultlibrary/` next to the program, as C#
//! `BasisDefaultLibraryLoader` keeps it.

use super::*;
use basis_files::{program_folder, xml};

fn folder() -> PathBuf {
    let own = program_folder().join("defaultlibrary");
    let current = PathBuf::from("defaultlibrary");
    // Earlier versions kept it in the working directory.
    if !own.exists() && current.exists() {
        current
    } else {
        own
    }
}

fn files() -> Vec<(PathBuf, ServerLibraryItem)> {
    let mut paths: Vec<PathBuf> = std::fs::read_dir(folder())
        .into_iter()
        .flatten()
        .filter_map(|entry| Some(entry.ok()?.path()))
        .filter(|path| path.extension().is_some_and(|kind| kind == "xml"))
        .collect();
    paths.sort();
    let read = |path: PathBuf| {
        let text = std::fs::read_to_string(&path).ok()?;
        let item = ServerLibraryItem {
            mode: xml::text(&text, "Mode").parse().ok()?,
            url: xml::text(&text, "Url"),
            password: xml::text(&text, "Password"),
        };
        (!item.url.is_empty()).then_some((path, item))
    };
    paths.into_iter().filter_map(read).collect()
}

pub(super) struct Library {
    pub items: Vec<ServerLibraryItem>,
    /// The library as clients get it, once somebody has asked.
    message: Option<Vec<u8>>,
}

impl Library {
    pub fn load() -> Self {
        Self {
            items: files().into_iter().map(|(_, item)| item).collect(),
            message: None,
        }
    }
}

/// Returns the name of the new file.
fn save(item: &ServerLibraryItem) -> std::io::Result<String> {
    let folder = folder();
    std::fs::create_dir_all(&folder)?;
    let kind = ["avatar", "world", "prop"][usize::from(item.mode.min(2))];
    let stamp = chrono::Utc::now().format("%Y%m%d%H%M%S%3f");
    let names = std::iter::once(format!("{kind}_{stamp}.xml"))
        .chain((1..).map(|count| format!("{kind}_{stamp}_{count}.xml")));
    let name = names
        .into_iter()
        .find(|name| !folder.join(name).exists())
        .expect("endless");
    let fields = [
        xml::element("Mode", &item.mode.to_string()),
        xml::element("Url", &item.url),
        xml::element("Password", &item.password),
    ];
    let document = xml::document("BasisDefaultLibraryConfiguration", &fields);
    xml::check(&document)?;
    std::fs::write(folder.join(&name), document)?;
    Ok(name)
}

/// Deletes the files whose address is `wanted` and returns how many there were.
fn remove(wanted: impl Fn(&str) -> bool) -> usize {
    files()
        .into_iter()
        .filter(|(path, item)| wanted(&item.url) && std::fs::remove_file(path).is_ok())
        .count()
}

impl Server {
    pub(super) fn add_library_item(&mut self, mode: u8, url: &str, password: String) -> String {
        if url.trim().is_empty() {
            return "URL was empty.".into();
        }
        if mode > 2 {
            return format!("Unknown library mode {mode} (expected 0=Avatar, 1=World, 2=Prop).");
        }
        // A copied share link carries the password behind the '#'.
        let (url, fragment) = url.split_once('#').unwrap_or((url, ""));
        let password = match dotnet::from_base64(fragment) {
            Some(bytes) if password.is_empty() => String::from_utf8_lossy(&bytes).into_owned(),
            _ => password,
        };
        let item = ServerLibraryItem {
            mode,
            url: url.to_string(),
            password,
        };
        let file = match save(&item) {
            Ok(file) => file,
            Err(e) => {
                error!("Failed to save default library entry: {e}");
                return "Failed to persist default library entry \u{2014} see server log.".into();
            }
        };
        self.library.items.push(item);
        self.broadcast_library();
        format!("Default library entry added ({file}).")
    }

    pub(super) fn remove_library_item(&mut self, url: &str) -> String {
        if url.trim().is_empty() {
            return "URL was empty.".into();
        }
        let same = |other: &str| other.to_uppercase() == url.to_uppercase();
        let removed = remove(same);
        self.library.items.retain(|item| !same(&item.url));
        if removed == 0 {
            return format!("No default library entry matched URL '{url}'.");
        }
        self.broadcast_library();
        format!("Removed {removed} default library entry(ies) for URL '{url}'.")
    }

    /// The library with the keys of its items at the server instead of passwords.
    pub(super) fn library_message(&mut self) -> Option<Vec<u8>> {
        if self.library.message.is_none() {
            let mut items = self.library.items.clone();
            for item in &mut items {
                item.password = self.serve_keys(&item.url, &item.password);
            }
            self.library.message = build_server_library(&items);
        }
        self.library.message.clone()
    }

    fn broadcast_library(&mut self) {
        self.library.message = None;
        if let Some(library) = self.library_message() {
            self.broadcast_reliable_all(SERVER_LIBRARY_CHANNEL, &library);
        }
    }
}
