//! The keys to content.

pub(super) mod bee;
pub(super) mod ledger;

use std::collections::HashMap;

#[derive(Default)]
pub(super) struct Keys {
    pub ledger: ledger::ContentKeys,
    pub maker: bee::KeyMaker,
    pub fetches: HashMap<u32, super::saved::KeyFetch>,
    /// What objects were loaded with. Clients only learn that the server has the keys.
    pub custody: HashMap<String, String>,
}
