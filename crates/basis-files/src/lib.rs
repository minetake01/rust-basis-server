//! Files the server keeps, and the little XML in them.

pub mod xml;

use std::io;
use std::path::{Path, PathBuf};

/// The folder of the program, where C# keeps its data.
pub fn program_folder() -> PathBuf {
    let program = std::env::current_exe().ok();
    program
        .and_then(|path| path.parent().map(PathBuf::from))
        .unwrap_or_else(|| ".".into())
}

/// Creates the folder a file is to be in.
pub fn create_folder_of(file: &Path) -> io::Result<()> {
    match file.parent() {
        Some(folder) => std::fs::create_dir_all(folder),
        None => Ok(()),
    }
}

/// Puts `content` in the place of a file. Even if the server dies meanwhile, what is there is
/// either the former content or all of the new one.
pub fn replace(path: &Path, content: &str) -> io::Result<()> {
    let mut temporary = path.as_os_str().to_owned();
    temporary.push(".tmp");
    std::fs::write(&temporary, content)?;
    // Whom the operator has kept from reading the file must not read the new one either.
    #[cfg(unix)]
    if let Ok(former) = std::fs::metadata(path) {
        std::fs::set_permissions(&temporary, former.permissions())?;
    }
    std::fs::rename(&temporary, path)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_changed_file_takes_the_place_of_the_former() {
        let folder = std::env::temp_dir().join(format!("basis-replace-{}", std::process::id()));
        let path = folder.join("config.xml");
        create_folder_of(&path).unwrap();
        replace(&path, "former").unwrap();
        let mut open = std::fs::File::open(&path).unwrap();
        replace(&path, "new").unwrap();
        let mut seen = String::new();
        io::Read::read_to_string(&mut open, &mut seen).unwrap();
        drop(open);
        assert_eq!(seen, "former", "overwritten while somebody reads it");
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "new");
        assert_eq!(std::fs::read_dir(&folder).unwrap().count(), 1);
        std::fs::remove_dir_all(folder).unwrap();
    }

    #[test]
    fn a_bare_name_needs_no_folder() {
        create_folder_of(Path::new("config.xml")).unwrap();
    }
}
