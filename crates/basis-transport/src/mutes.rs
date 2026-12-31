//! C#-compatible muted_players.xml persistence.

use basis_files::xml;
use std::collections::HashMap;

#[derive(Debug, Clone, Default)]
pub struct MutedPlayer {
    pub uuid: String,
    pub voice_muted: bool,
    pub text_muted: bool,
    pub time_of_mute: String,
}

#[derive(Debug, Clone, Default)]
pub struct MuteStore {
    players: HashMap<String, MutedPlayer>,
}

impl MuteStore {
    pub fn parse(text: &str) -> Self {
        let mut players = HashMap::new();
        for record in xml::records(text, "MutedPlayer") {
            let player = MutedPlayer {
                uuid: xml::text(record, "UUID"),
                voice_muted: xml::text(record, "VoiceMuted") == "true",
                text_muted: xml::text(record, "TextMuted") == "true",
                time_of_mute: xml::text(record, "TimeOfMute"),
            };
            if !player.uuid.is_empty() && (player.voice_muted || player.text_muted) {
                players.insert(player.uuid.clone(), player);
            }
        }
        Self { players }
    }

    pub fn state(&self, uuid: &str) -> (bool, bool) {
        self.players
            .get(uuid)
            .map(|player| (player.voice_muted, player.text_muted))
            .unwrap_or((false, false))
    }

    pub fn is_voice_muted(&self, uuid: &str) -> bool {
        self.players
            .get(uuid)
            .is_some_and(|player| player.voice_muted)
    }

    pub fn is_text_muted(&self, uuid: &str) -> bool {
        self.players
            .get(uuid)
            .is_some_and(|player| player.text_muted)
    }

    pub fn apply(&mut self, uuid: &str, voice: bool, muted: bool) {
        let player = self
            .players
            .entry(uuid.to_string())
            .or_insert_with(|| MutedPlayer {
                uuid: uuid.to_string(),
                time_of_mute: chrono::Utc::now().format("%Y-%m-%d %H:%M:%S").to_string(),
                ..Default::default()
            });
        if voice {
            player.voice_muted = muted;
        } else {
            player.text_muted = muted;
        }
        if !player.voice_muted && !player.text_muted {
            self.players.remove(uuid);
        }
    }

    /// Contents of the file.
    pub fn text(&self) -> String {
        let flag = |value| if value { "true" } else { "false" };
        let record = |player: &MutedPlayer| {
            vec![
                xml::element("UUID", &player.uuid),
                xml::element("VoiceMuted", flag(player.voice_muted)),
                xml::element("TextMuted", flag(player.text_muted)),
                xml::element("TimeOfMute", &player.time_of_mute),
            ]
        };
        xml::list("MutedPlayer", self.players.values().map(record))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mutes_are_independent_and_persisted() {
        let xml = "<ArrayOfMutedPlayer><MutedPlayer><UUID>did:key:a</UUID><VoiceMuted>true</VoiceMuted><TextMuted>false</TextMuted><TimeOfMute>2026-01-01</TimeOfMute></MutedPlayer></ArrayOfMutedPlayer>";
        let mut store = MuteStore::parse(xml);
        assert!(store.is_voice_muted("did:key:a"));
        assert!(!store.is_text_muted("did:key:a"));
        store.apply("did:key:a", false, true);
        assert!(store.is_text_muted("did:key:a"));
        store.apply("did:key:a", true, false);
        assert_eq!(store.state("did:key:a"), (false, true));
        let loaded = MuteStore::parse(&store.text());
        assert_eq!(loaded.state("did:key:a"), (false, true));
    }
}
