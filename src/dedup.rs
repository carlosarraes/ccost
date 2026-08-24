use std::collections::{HashMap, HashSet};

/// Outcome of offering a Claude entry to the dedup set.
#[derive(Debug, PartialEq, Eq)]
pub enum Insert {
    /// Not seen before; caller appends it at the index it passed.
    New,
    /// A weaker duplicate was already stored at this index; caller overwrites it.
    Replace(usize),
    /// Duplicate of a stronger stored entry; caller drops it.
    Skip,
}

#[derive(Debug, Clone, Copy)]
pub struct ClaudeKey<'a> {
    pub message_id: &'a str,
    pub request_id: Option<&'a str>,
    pub is_sidechain: bool,
    pub total_tokens: u64,
}

#[derive(Default)]
struct Stored {
    index: usize,
    is_sidechain: bool,
    total_tokens: u64,
}

/// Cross-file dedup state. Generic sources use `insert` with an opaque key;
/// Claude uses `claude_insert`, which also collapses sidechain replays.
#[derive(Default)]
pub struct Dedup {
    seen: HashSet<String>,
    exact: HashMap<String, Stored>,
    by_message: HashMap<String, Vec<String>>,
}

impl Dedup {
    pub fn insert(&mut self, key: String) -> bool {
        self.seen.insert(key)
    }

    /// Claude rule (mirrors ccusage): exact key is `message.id + requestId`; when either
    /// side is a sidechain, a `message.id`-only match also counts. The non-sidechain
    /// entry wins; among equals the one with more tokens wins.
    pub fn claude_insert(&mut self, key: ClaudeKey, index: usize) -> Insert {
        let exact_key = format!("{}\u{0}{}", key.message_id, key.request_id.unwrap_or(""));
        let found = if self.exact.contains_key(&exact_key) {
            Some(exact_key.clone())
        } else {
            self.by_message.get(key.message_id).and_then(|keys| {
                keys.iter()
                    .find(|k| key.is_sidechain || self.exact[*k].is_sidechain)
                    .cloned()
            })
        };
        match found {
            None => {
                self.exact.insert(
                    exact_key.clone(),
                    Stored {
                        index,
                        is_sidechain: key.is_sidechain,
                        total_tokens: key.total_tokens,
                    },
                );
                self.by_message
                    .entry(key.message_id.to_string())
                    .or_default()
                    .push(exact_key);
                Insert::New
            }
            Some(k) => {
                let stored = self.exact.get_mut(&k).expect("key exists");
                let replace = match (key.is_sidechain, stored.is_sidechain) {
                    (false, true) => true,
                    (true, false) => false,
                    _ => key.total_tokens > stored.total_tokens,
                };
                if replace {
                    stored.is_sidechain = key.is_sidechain;
                    stored.total_tokens = key.total_tokens;
                    Insert::Replace(stored.index)
                } else {
                    Insert::Skip
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn k(
        msg: &'static str,
        req: Option<&'static str>,
        side: bool,
        tokens: u64,
    ) -> ClaudeKey<'static> {
        ClaudeKey {
            message_id: msg,
            request_id: req,
            is_sidechain: side,
            total_tokens: tokens,
        }
    }

    #[test]
    fn exact_duplicates_collapse() {
        let mut d = Dedup::default();
        assert_eq!(
            d.claude_insert(k("m1", Some("r1"), false, 10), 0),
            Insert::New
        );
        assert_eq!(
            d.claude_insert(k("m1", Some("r1"), false, 10), 1),
            Insert::Skip
        );
        assert_eq!(
            d.claude_insert(k("m1", Some("r2"), false, 10), 1),
            Insert::New
        );
    }

    #[test]
    fn sidechain_replay_collapses_on_message_id_and_parent_wins() {
        let mut d = Dedup::default();
        assert_eq!(
            d.claude_insert(k("m1", Some("r-side"), true, 50), 0),
            Insert::New
        );
        assert_eq!(
            d.claude_insert(k("m1", Some("r-parent"), false, 10), 1),
            Insert::Replace(0)
        );
        assert_eq!(
            d.claude_insert(k("m1", Some("r-side2"), true, 99), 2),
            Insert::Skip
        );
    }

    #[test]
    fn larger_entry_wins_among_equals() {
        let mut d = Dedup::default();
        assert_eq!(
            d.claude_insert(k("m1", Some("r1"), false, 10), 0),
            Insert::New
        );
        assert_eq!(
            d.claude_insert(k("m1", Some("r1"), false, 20), 1),
            Insert::Replace(0)
        );
    }

    #[test]
    fn generic_insert_is_a_set() {
        let mut d = Dedup::default();
        assert!(d.insert("a".into()));
        assert!(!d.insert("a".into()));
    }
}
