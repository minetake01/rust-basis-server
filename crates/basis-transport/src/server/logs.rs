//! Log files and client error reports on disk: C# `BasisServerLogBundleService` and the writing
//! half of `BasisNetworkHandleErrorReport`.

use super::*;
use admin::Mode;
use basis_files::program_folder;
use std::io::Write as _;
use std::path::Path;

fn crash_reports() -> PathBuf {
    program_folder().join("CrashReports")
}

/// Every file below `folder` with its path relative to it.
fn files_in(folder: &Path) -> Vec<(PathBuf, String)> {
    let mut found = Vec::new();
    let mut open = vec![folder.to_path_buf()];
    while let Some(current) = open.pop() {
        for entry in std::fs::read_dir(current).into_iter().flatten().flatten() {
            let path = entry.path();
            if path.is_dir() {
                open.push(path);
            } else if let Ok(relative) = path.strip_prefix(folder) {
                let name = relative.to_string_lossy().replace('\\', "/");
                found.push((path, name));
            }
        }
    }
    found
}

/// `[count: i32]` and per file `[name][length: i32][bytes]`, the name as `BinaryWriter` has it.
fn archive(config: &ServerConfig) -> (Vec<u8>, usize) {
    let mut out = vec![0; 4];
    let mut count = 0;
    let folders = [
        (PathBuf::from(&config.log_dir), "logs"),
        (crash_reports(), "CrashReports"),
    ];
    for (folder, prefix) in folders {
        for (path, name) in files_in(&folder) {
            let Ok(bytes) = std::fs::read(path) else {
                continue;
            };
            let name = format!("{prefix}/{name}");
            let mut length = name.len();
            while length >= 0x80 {
                out.push(length as u8 | 0x80);
                length >>= 7;
            }
            out.push(length as u8);
            out.extend_from_slice(name.as_bytes());
            out.extend_from_slice(&(bytes.len() as i32).to_le_bytes());
            out.extend_from_slice(&bytes);
            count += 1;
        }
    }
    out[..4].copy_from_slice(&(count as i32).to_le_bytes());
    (out, count)
}

fn delete_all(config: &ServerConfig) -> usize {
    [PathBuf::from(&config.log_dir), crash_reports()]
        .iter()
        .flat_map(|folder| files_in(folder))
        .filter(|(path, _)| std::fs::remove_file(path).is_ok())
        .count()
}

/// `name` usable as part of a file name.
fn file_name(name: &str) -> String {
    let safe: String = name
        .chars()
        .map(|c| match c {
            '"' | '<' | '>' | '|' | ':' | '*' | '?' | '\\' | '/' => '_',
            c if c < ' ' => '_',
            c => c,
        })
        .collect();
    let safe = safe.trim().replace(' ', "_");
    if safe.is_empty() {
        "server".into()
    } else {
        safe
    }
}

/// Appends a report to the player's file unless the player or the folder has used up its space.
pub(super) fn save_report(config: &ServerConfig, uuid: &str, line: &str) -> std::io::Result<()> {
    let folder = crash_reports();
    std::fs::create_dir_all(&folder)?;
    let file = folder.join(format!("{}.jsonl", file_name(uuid)));
    let size = |path: &Path| std::fs::metadata(path).map_or(0, |data| data.len());
    let used: u64 = files_in(&folder).iter().map(|(path, _)| size(path)).sum();
    let limit = |value: i32, unit: u64| value.max(1) as u64 * unit;
    let own = limit(config.max_crash_report_kilobytes_per_player, 1024);
    let all = limit(config.max_crash_report_folder_megabytes, 1024 * 1024);
    let added = line.len() as u64;
    if size(&file) + added > own || used + added > all {
        return Err(std::io::Error::other("crash report storage is full"));
    }
    let mut file = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(file)?;
    file.write_all(line.as_bytes())
}

impl Server {
    pub(super) fn send_logs(&mut self, to: u16) {
        const CHUNK: usize = 32 * 1024;
        const MAX_MEGABYTES: usize = 256;
        if !self.config.has_file_support {
            let reply = "File support is disabled on this server; there are no logs to pull.";
            self.send_back(to, reply);
            return;
        }
        let (archive, files) = archive(&self.config);
        if files == 0 {
            self.send_back(to, "No log files were found to send.");
            return;
        }
        let megabytes = archive.len() / (1024 * 1024);
        if megabytes > MAX_MEGABYTES {
            let reply = format!(
                "Log bundle is too large to send ({megabytes} MB, limit {MAX_MEGABYTES} MB)."
            );
            self.send_back(to, &reply);
            return;
        }
        let mut begin = admin::message(Mode::LogBundleBegin);
        begin.put_string(&file_name(&self.config.server_name));
        begin.put_string("logs");
        begin.put_bool(false); // not compressed
        begin.put_i32(archive.len() as i32);
        begin.put_i32(archive.len() as i32);
        begin.put_i32(archive.len().div_ceil(CHUNK) as i32);
        self.send_reliable(to, ADMIN_CHANNEL, begin.as_slice());
        for (index, chunk) in archive.chunks(CHUNK).enumerate() {
            let mut w = admin::message(Mode::LogBundleChunk);
            w.put_i32(index as i32);
            w.put_bytes_with_length(chunk);
            self.send_reliable(to, ADMIN_CHANNEL, w.as_slice());
        }
        let mut end = admin::message(Mode::LogBundleEnd);
        end.put_bool(true);
        let kilobytes = archive.len() / 1024;
        end.put_string(&format!(
            "Sent {files} log file(s), {kilobytes} KB compressed."
        ));
        self.send_reliable(to, ADMIN_CHANNEL, end.as_slice());
    }

    pub(super) fn delete_logs(&mut self) -> String {
        if !self.config.has_file_support {
            return "File support is disabled on this server; there are no logs to delete.".into();
        }
        let deleted = delete_all(&self.config);
        self.crash_seen.clear();
        format!("Deleted {deleted} log/crash file(s) from logs/ and CrashReports/.")
    }
}
