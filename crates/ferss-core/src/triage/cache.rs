//! Bounded in-memory LRU cache for deterministic Tier 1 semantic criterion scores.

use std::collections::HashMap;
use std::sync::{Mutex, PoisonError};

use sha2::{Digest, Sha256};

use crate::domain::ConfidenceScore;

/// Default maximum number of `(model_key, text_hash, normalized_clause)` entries retained.
pub const MAX_SCORE_CACHE_ENTRIES: usize = 16_384;

/// SHA-256 digest of truncated semantic classifier input text.
pub type TextHash = [u8; 32];

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
struct ScoreCacheKey {
    model_key: String,
    text_hash: TextHash,
    normalized_clause: String,
}

#[derive(Debug, Default)]
struct ScoreCacheState {
    entries: Option<HashMap<ScoreCacheKey, (ConfidenceScore, u64)>>,
    next_tick: u64,
}

/// Thread-safe, bounded LRU cache mapping `(model_key, text_hash, normalized_clause)` to its
/// deterministic [`ConfidenceScore`].
///
/// Allocates lazily on first insert so Tier-0-only engines incur zero heap overhead.
#[derive(Debug)]
pub struct SemanticScoreCache {
    capacity: usize,
    state: Mutex<ScoreCacheState>,
}

impl Default for SemanticScoreCache {
    fn default() -> Self {
        Self::new()
    }
}

impl SemanticScoreCache {
    /// Creates a cache with [`MAX_SCORE_CACHE_ENTRIES`] capacity.
    #[must_use]
    pub const fn new() -> Self {
        Self::with_capacity(MAX_SCORE_CACHE_ENTRIES)
    }

    /// Creates a cache bounded to at most `capacity` entries (`0` disables caching).
    #[must_use]
    pub const fn with_capacity(capacity: usize) -> Self {
        Self {
            capacity,
            state: Mutex::new(ScoreCacheState {
                entries: None,
                next_tick: 0,
            }),
        }
    }

    /// Looks up a cached score, refreshing its LRU tick on hit.
    #[must_use]
    pub fn lookup(
        &self,
        model_key: &str,
        text_hash: TextHash,
        normalized_clause: &str,
    ) -> Option<ConfidenceScore> {
        if self.capacity == 0 {
            return None;
        }
        let key = ScoreCacheKey {
            model_key: model_key.to_owned(),
            text_hash,
            normalized_clause: normalized_clause.to_owned(),
        };
        let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        let tick = next_access_tick(&mut state.next_tick);
        let found = state.entries.as_mut().and_then(|entries| {
            let (score, last_used) = entries.get_mut(&key)?;
            *last_used = tick;
            Some(*score)
        });
        drop(state);
        found
    }

    /// Inserts or updates a cached score, evicting the oldest ~10% batch when full.
    pub fn insert(
        &self,
        model_key: &str,
        text_hash: TextHash,
        normalized_clause: &str,
        score: ConfidenceScore,
    ) {
        if self.capacity == 0 {
            return;
        }
        let key = ScoreCacheKey {
            model_key: model_key.to_owned(),
            text_hash,
            normalized_clause: normalized_clause.to_owned(),
        };
        let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        let tick = next_access_tick(&mut state.next_tick);
        let entries = state.entries.get_or_insert_with(HashMap::new);

        if !entries.contains_key(&key) && entries.len() >= self.capacity {
            evict_oldest_batch(entries, self.capacity);
        }
        entries.insert(key, (score, tick));
        drop(state);
    }
}

/// Computes the deterministic SHA-256 hash of `text` for cache keying.
#[must_use]
pub fn hash_text(text: &str) -> TextHash {
    Sha256::digest(text.as_bytes()).into()
}

/// Normalizes a semantic clause for case- and whitespace-insensitive cache keying.
#[must_use]
pub fn normalize_clause(clause: &str) -> String {
    let mut out = String::with_capacity(clause.len());
    for word in clause.split_whitespace() {
        if !out.is_empty() {
            out.push(' ');
        }
        out.extend(word.chars().flat_map(char::to_lowercase));
    }
    out
}

const fn next_access_tick(counter: &mut u64) -> u64 {
    let current = *counter;
    *counter = counter.wrapping_add(1);
    current
}

fn evict_oldest_batch(
    entries: &mut HashMap<ScoreCacheKey, (ConfidenceScore, u64)>,
    capacity: usize,
) {
    let evict_count = (capacity / 10).max(1).min(entries.len());
    let Some(split) = evict_count.checked_sub(1) else {
        return;
    };
    let mut ranked: Vec<(u64, ScoreCacheKey)> = entries
        .iter()
        .map(|(k, &(_, last_used))| (last_used, k.clone()))
        .collect();
    ranked.select_nth_unstable_by_key(split, |&(tick, _)| tick);
    for (_, old_key) in ranked.into_iter().take(evict_count) {
        entries.remove(&old_key);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn evicts_oldest_batch_preserving_recently_used_entries()
    -> Result<(), Box<dyn std::error::Error>> {
        let cache = SemanticScoreCache::with_capacity(10);
        let h = hash_text("sample article");
        let score = ConfidenceScore::new(0.75)?;

        for i in 0..10 {
            cache.insert("model-a", h, &format!("clause-{i}"), score);
        }
        // Touch clause-0 so clause-1 becomes the oldest entry.
        assert_eq!(cache.lookup("model-a", h, "clause-0"), Some(score));

        cache.insert("model-a", h, "clause-10", score);
        assert_eq!(cache.lookup("model-a", h, "clause-0"), Some(score));
        assert_eq!(cache.lookup("model-a", h, "clause-10"), Some(score));
        assert_eq!(cache.lookup("model-a", h, "clause-1"), None);
        Ok(())
    }

    #[test]
    fn zero_capacity_disables_caching() -> Result<(), Box<dyn std::error::Error>> {
        let cache = SemanticScoreCache::with_capacity(0);
        let h = hash_text("text");
        cache.insert("model-a", h, "topic", ConfidenceScore::new(0.9)?);
        assert_eq!(cache.lookup("model-a", h, "topic"), None);
        Ok(())
    }

    #[test]
    fn normalizes_clause_case_and_whitespace() {
        assert_eq!(
            normalize_clause("  Rust   Compilers\t\nInternals  "),
            "rust compilers internals"
        );
    }
}
