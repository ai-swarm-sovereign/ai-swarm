//! Distributed KV cache state machines:
//! - [`PrefixKvCache`]: rolling FNV-1a chain-hashed block store in
//!   compressed [`TurboQuantBatch`] format with byte-bounded LRU eviction.
//! - [`KvCacheManager`]: per-session sequence offset and capacity tracker.

use crate::Result;
use protocol::{
    compute_kv_block_chain_hashes, kv_bloom_from_hashes, DraftId, SessionId, TurboQuantBatch,
};
use std::collections::{HashMap, VecDeque};
use std::time::{Duration, Instant};

/// Matched prefix blocks returned by [`PrefixKvCache::match_prefix`].
#[derive(Debug, Clone, Default)]
pub struct PrefixCacheMatch {
    pub matched_tokens: usize,
    /// Per-block vector of `(K, V)` batches across each hosted layer.
    pub blocks: Vec<Vec<(TurboQuantBatch, TurboQuantBatch)>>,
}

#[derive(Debug, Clone)]
struct PrefixBlockEntry {
    chain_hash: u64,
    layers: Vec<(TurboQuantBatch, TurboQuantBatch)>,
    byte_size: usize,
}

/// Content-addressed rolling-hash Prefix KV Cache storing `16`- or `32`-token
/// K/V blocks in compressed [`TurboQuantBatch`] format with byte-bounded LRU eviction.
pub struct PrefixKvCache {
    block_tokens: usize,
    max_bytes: usize,
    stored_bytes: usize,
    evictions: u64,
    lru: VecDeque<PrefixBlockEntry>,
}

impl PrefixKvCache {
    pub fn new(block_tokens: usize, max_bytes: usize) -> Self {
        Self {
            block_tokens: block_tokens.max(1),
            max_bytes,
            stored_bytes: 0,
            evictions: 0,
            lru: VecDeque::new(),
        }
    }

    pub fn block_tokens(&self) -> usize {
        self.block_tokens
    }

    pub fn stored_bytes(&self) -> usize {
        self.stored_bytes
    }

    pub fn evictions(&self) -> u64 {
        self.evictions
    }

    /// Return a 1024-bit (`16 x u64`) `KVCompass` Bloom filter of active cached blocks and block size.
    pub fn prefix_kv_bloom(&self) -> (Vec<u64>, u16) {
        if self.lru.is_empty() {
            return (Vec::new(), 0);
        }
        let hashes: Vec<u64> = self.lru.iter().map(|e| e.chain_hash).collect();
        (kv_bloom_from_hashes(&hashes), self.block_tokens as u16)
    }

    /// Insert consecutive full-block `(K, V)` batches starting from token offset `0`.
    pub fn insert_prefix_blocks(
        &mut self,
        vocab_fingerprint: u64,
        tokens: &[u32],
        block_layers: &[Vec<(TurboQuantBatch, TurboQuantBatch)>],
    ) {
        if self.max_bytes == 0 {
            return;
        }
        let max_blocks = (tokens.len() / self.block_tokens).min(block_layers.len());
        let hashes = compute_kv_block_chain_hashes(
            vocab_fingerprint,
            self.block_tokens,
            &tokens[..max_blocks * self.block_tokens],
        );

        for (layers, chain_hash) in block_layers.iter().take(max_blocks).zip(hashes) {
            let byte_size: usize = layers
                .iter()
                .map(|(k, v)| k.wire_bytes() + v.wire_bytes())
                .sum();
            if byte_size > self.max_bytes {
                return;
            }

            if let Some(pos) = self.lru.iter().position(|e| e.chain_hash == chain_hash) {
                if let Some(removed) = self.lru.remove(pos) {
                    self.stored_bytes = self.stored_bytes.saturating_sub(removed.byte_size);
                }
            }

            while self.stored_bytes + byte_size > self.max_bytes {
                let Some(oldest) = self.lru.pop_front() else {
                    break;
                };
                self.stored_bytes = self.stored_bytes.saturating_sub(oldest.byte_size);
                self.evictions += 1;
            }

            self.stored_bytes += byte_size;
            self.lru.push_back(PrefixBlockEntry {
                chain_hash,
                layers: layers.clone(),
                byte_size,
            });
        }
    }

    /// Match the longest prefix of complete blocks in `tokens`, always leaving at
    /// least 1 trailing token uncached so the caller can compute output activations/logits.
    pub fn match_prefix(&mut self, vocab_fingerprint: u64, tokens: &[u32]) -> PrefixCacheMatch {
        if tokens.len() <= self.block_tokens {
            return PrefixCacheMatch::default();
        }
        let max_blocks = (tokens.len() - 1) / self.block_tokens;
        let hashes = compute_kv_block_chain_hashes(
            vocab_fingerprint,
            self.block_tokens,
            &tokens[..max_blocks * self.block_tokens],
        );
        let mut blocks = Vec::new();

        for chain_hash in hashes {
            let Some(pos) = self.lru.iter().position(|e| e.chain_hash == chain_hash) else {
                break;
            };
            let Some(entry) = self.lru.remove(pos) else {
                break;
            };
            blocks.push(entry.layers.clone());
            self.lru.push_back(entry);
        }

        let matched_tokens = blocks.len() * self.block_tokens;
        PrefixCacheMatch {
            matched_tokens,
            blocks,
        }
    }
}

/// Ring-buffer session state tracker for distributed KV cache.
pub struct KvCacheManager {
    sessions: HashMap<SessionId, SessionKvCache>,
    settled_drafts: HashMap<SessionId, (DraftId, u32)>,
}

struct SessionKvCache {
    sequence_offset: u32,
    max_capacity: u32,
    last_touched: Instant,
}

impl Default for KvCacheManager {
    fn default() -> Self {
        Self::new()
    }
}

impl KvCacheManager {
    pub fn new() -> Self {
        Self {
            sessions: HashMap::new(),
            settled_drafts: HashMap::new(),
        }
    }

    /// Create or retrieve session KV cache.
    pub fn get_or_create(&mut self, session_id: SessionId, capacity: u32) -> Result<u32> {
        self.sessions
            .entry(session_id)
            .or_insert_with(|| SessionKvCache {
                sequence_offset: 0,
                max_capacity: capacity,
                last_touched: Instant::now(),
            });
        if let Some(cache) = self.sessions.get_mut(&session_id) {
            cache.last_touched = Instant::now();
        }
        Ok(capacity)
    }

    /// Append to KV cache (increment sequence offset). Fails if the session's
    /// capacity would be exceeded.
    pub fn append(&mut self, session_id: SessionId, num_tokens: u32) -> Result<u32> {
        if let Some(cache) = self.sessions.get_mut(&session_id) {
            let new_offset = cache.sequence_offset.saturating_add(num_tokens);
            if new_offset > cache.max_capacity {
                return Err(crate::ComputeError::KvCacheError(format!(
                    "session {:?} would exceed capacity {} ({} tokens)",
                    session_id, cache.max_capacity, new_offset
                )));
            }
            cache.sequence_offset = new_offset;
            cache.last_touched = Instant::now();
            Ok(cache.sequence_offset)
        } else {
            Err(crate::ComputeError::KvCacheError(format!(
                "Session {:?} not found",
                session_id
            )))
        }
    }

    /// Evict KV cache entries before offset.
    pub fn evict_before(&mut self, session_id: SessionId, offset: u32) -> Result<()> {
        if let Some(cache) = self.sessions.get_mut(&session_id) {
            if offset < cache.sequence_offset {
                cache.sequence_offset = offset;
            }
            cache.last_touched = Instant::now();
            Ok(())
        } else {
            Err(crate::ComputeError::KvCacheError(format!(
                "Session {:?} not found",
                session_id
            )))
        }
    }

    /// Remove session (cleanup after inference complete).
    pub fn remove_session(&mut self, session_id: SessionId) -> Result<()> {
        self.sessions.remove(&session_id);
        self.settled_drafts.remove(&session_id);
        Ok(())
    }

    /// Apply `committed_kv_len` iff `draft_id` has not yet been settled for `session_id`.
    /// Returns `Ok(true)` if this `draft_id` (or a newer one) was already settled (idempotent no-op).
    pub fn settle_draft_idempotent(
        &mut self,
        session_id: SessionId,
        draft_id: DraftId,
        committed_kv_len: u32,
    ) -> Result<bool> {
        if let Some(&(last_draft_id, _)) = self.settled_drafts.get(&session_id) {
            if draft_id <= last_draft_id {
                return Ok(true);
            }
        }
        let Some(cache) = self.sessions.get_mut(&session_id) else {
            return Err(crate::ComputeError::KvCacheError(format!(
                "Session {:?} not found",
                session_id
            )));
        };
        if committed_kv_len > cache.max_capacity {
            return Err(crate::ComputeError::KvCacheError(format!(
                "session {:?} committed_kv_len {} exceeds capacity {}",
                session_id, committed_kv_len, cache.max_capacity
            )));
        }
        cache.sequence_offset = committed_kv_len;
        cache.last_touched = Instant::now();
        self.settled_drafts
            .insert(session_id, (draft_id, committed_kv_len));
        Ok(false)
    }

    pub fn session_count(&self) -> usize {
        self.sessions.len()
    }

    /// Return all currently active session identifiers.
    pub fn active_session_ids(&self) -> Vec<SessionId> {
        self.sessions.keys().copied().collect()
    }

    /// Mark a session as recently used.
    pub fn touch(&mut self, session_id: SessionId) -> Result<()> {
        let cache = self.sessions.get_mut(&session_id).ok_or_else(|| {
            crate::ComputeError::KvCacheError(format!("Session {:?} not found", session_id))
        })?;
        cache.last_touched = Instant::now();
        Ok(())
    }

    /// Sessions idle for at least `ttl`.
    pub fn stale_sessions(&self, ttl: Duration) -> Vec<SessionId> {
        self.sessions
            .iter()
            .filter_map(|(id, cache)| (cache.last_touched.elapsed() >= ttl).then_some(*id))
            .collect()
    }

    /// Get current sequence offset.
    pub fn current_offset(&self, session_id: SessionId) -> Result<u32> {
        self.sessions
            .get(&session_id)
            .map(|c| c.sequence_offset)
            .ok_or_else(|| {
                crate::ComputeError::KvCacheError(format!("Session {:?} not found", session_id))
            })
    }
}

#[cfg(test)]
#[path = "cache_tests.rs"]
mod tests;
