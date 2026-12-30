//! The default library: one XML file per item in `defaultlibrary/` next to the program, as C#
//! `BasisDefaultLibraryLoader` keeps it.

use super::base_dir;
use crate::xml;
use basis_protocol::ServerLibraryItem;
use std::path::PathBuf;

fn folder() -> PathBuf {
    let own = base_dir().join("defaultlibrary");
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

pub fn load() -> Vec<ServerLibraryItem> {
    files().into_iter().map(|(_, item)| item).collect()
}

/// Returns the name of the new file.
pub fn save(item: &ServerLibraryItem) -> std::io::Result<String> {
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
    ]
    .join("\n  ");
    let kind = "BasisDefaultLibraryConfiguration";
    let document =
        format!("<?xml version=\"1.0\" encoding=\"utf-8\"?>\n<{kind}>\n  {fields}\n</{kind}>");
    xml::check(&document)?;
    std::fs::write(folder.join(&name), document)?;
    Ok(name)
}

/// Deletes the files whose address is `wanted` and returns how many there were.
pub fn remove(wanted: impl Fn(&str) -> bool) -> usize {
    files()
        .into_iter()
        .filter(|(path, item)| wanted(&item.url) && std::fs::remove_file(path).is_ok())
        .count()
}
