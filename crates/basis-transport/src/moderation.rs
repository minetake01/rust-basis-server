//! C#-compatible banned_players.xml persistence.

use crate::xml;
use std::collections::HashMap;
use std::net::IpAddr;
use std::path::Path;

#[derive(Debug, Clone, Default)]
struct BannedPlayer {
    /// Empty unless the address is banned too.
    ip: String,
    reason: String,
    time: String,
}

#[derive(Debug, Clone, Default)]
pub struct BanStore {
    players: HashMap<String, BannedPlayer>,
}

impl BanStore {
    pub fn load(path: &Path) -> Self {
        Self::parse(&std::fs::read_to_string(path).unwrap_or_default())
    }

    pub fn parse(text: &str) -> Self {
        let read = |record: &str| {
            let with_ip = xml::text(record, "HasBannedIp") == "true";
            let player = BannedPlayer {
                ip: xml::text(record, if with_ip { "BannedIp" } else { "" }),
                reason: xml::text(record, "Reason"),
                time: xml::text(record, "TimeOfBan"),
            };
            (xml::text(record, "UUID"), player)
        };
        let records = xml::records(text, "BannedPlayer").into_iter().map(read);
        Self {
            players: records.filter(|(uuid, _)| !uuid.is_empty()).collect(),
        }
    }

    /// Why a player is banned; `None` if they are not.
    pub fn reason(&self, uuid: &str) -> Option<&str> {
        self.players.get(uuid).map(|player| player.reason.as_str())
    }

    pub fn is_ip_banned(&self, ip: IpAddr) -> bool {
        let ip = ip.to_canonical();
        self.players
            .values()
            .any(|player| player.ip.parse::<IpAddr>().map(|ip| ip.to_canonical()) == Ok(ip))
    }

    pub fn ban(&mut self, uuid: &str, reason: &str, ip: Option<IpAddr>) {
        let player = BannedPlayer {
            ip: ip.map_or_else(String::new, |ip| ip.to_string()),
            reason: reason.to_string(),
            time: chrono::Utc::now().format("%Y-%m-%d %H:%M:%S").to_string(),
        };
        self.players.insert(uuid.to_string(), player);
    }

    pub fn unban(&mut self, uuid: &str) -> bool {
        self.players.remove(uuid).is_some()
    }

    /// Lifts the bans of everybody banned with this address.
    pub fn unban_ip(&mut self, ip: &str) -> bool {
        let before = self.players.len();
        self.players
            .retain(|_, player| player.ip.is_empty() || player.ip != ip);
        self.players.len() != before
    }

    pub fn save(&self, path: &Path) {
        let record = |(uuid, player): (&String, &BannedPlayer)| {
            let with_ip = !player.ip.is_empty();
            vec![
                xml::element("UUID", uuid),
                xml::element("BannedIp", &player.ip),
                xml::element("Reason", &player.reason),
                xml::element("HasBannedIp", if with_ip { "true" } else { "false" }),
                xml::element("TimeOfBan", &player.time),
            ]
        };
        let list = xml::list("BannedPlayer", self.players.iter().map(record));
        xml::write(path, &list);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bans_survive_the_file() {
        let xml = "<ArrayOfBannedPlayer><BannedPlayer><UUID>did:key:a</UUID><BannedIp></BannedIp><Reason>spam &amp; &lt;b&gt;</Reason><HasBannedIp>false</HasBannedIp><TimeOfBan>2026-01-01 00:00:00</TimeOfBan></BannedPlayer></ArrayOfBannedPlayer>";
        let mut store = BanStore::parse(xml);
        let ip = "192.0.2.1".parse().unwrap();
        store.ban("did:key:b", "harassment", Some(ip));
        let path = std::env::temp_dir().join(format!("basis-bans-{}.xml", std::process::id()));
        store.save(&path);
        let mut loaded = BanStore::load(&path);
        let _ = std::fs::remove_file(path);
        assert_eq!(loaded.reason("did:key:a"), Some("spam & <b>"));
        assert_eq!(loaded.reason("did:key:b"), Some("harassment"));
        assert!(loaded.is_ip_banned("::ffff:192.0.2.1".parse().unwrap()));
        assert!(!loaded.unban_ip("192.0.2.9") && !loaded.unban_ip(""));
        assert!(loaded.unban_ip("192.0.2.1") && !loaded.is_ip_banned(ip));
        assert!(loaded.unban("did:key:a") && !loaded.unban("did:key:a"));
    }
}
