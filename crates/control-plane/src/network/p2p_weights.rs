//! P2P BLAKE3-verified `.safetensors` shard swarming over QUIC (`--p2p-weights`).

use super::{lock, short, ControlPlaneNetwork};
use crate::discovery::{DiscoveryError, Result as DiscoveryResult};
use bytes::Bytes;
use protocol::{
    Message, ShardChunkRequest, ShardChunkResponse, ShardManifestRequest, ShardManifestResponse,
};
use std::collections::{HashMap, HashSet};
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use tracing::{debug, warn};

/// Default chunk size for P2P `.safetensors` shard transfers (1 MiB).
pub const P2P_SHARD_CHUNK_BYTES: u32 = 1024 * 1024;
const MAX_SHARD_BYTES: u64 = 64 * 1024 * 1024 * 1024;

#[derive(Debug, Clone)]
struct IndexedShard {
    path: PathBuf,
    total_bytes: u64,
    chunk_size: u32,
    root_blake3: [u8; 32],
    chunk_blake3_hashes: Vec<[u8; 32]>,
}

/// Validate a shard file name, rejecting path traversal or non-safetensors targets.
pub fn is_valid_shard_name(name: &str) -> bool {
    if name.is_empty()
        || !name.ends_with(".safetensors")
        || name == ".safetensors"
        || name.starts_with('.')
        || name.contains("..")
    {
        return false;
    }
    name.bytes()
        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
}

fn index_shard_file(path: &Path, chunk_size: u32) -> Result<IndexedShard, String> {
    let mut file = std::fs::File::open(path)
        .map_err(|e| format!("failed to open shard {}: {e}", path.display()))?;
    let total_bytes = file
        .metadata()
        .map_err(|e| format!("failed to stat shard {}: {e}", path.display()))?
        .len();
    if total_bytes == 0 || total_bytes > MAX_SHARD_BYTES {
        return Err(format!(
            "shard {} size {total_bytes} is out of bounds",
            path.display()
        ));
    }

    let mut root_hasher = blake3::Hasher::new();
    let mut chunk_hashes = Vec::new();
    let mut buf = vec![0u8; chunk_size as usize];
    loop {
        let mut filled = 0usize;
        while filled < buf.len() {
            let n = file
                .read(&mut buf[filled..])
                .map_err(|e| format!("failed to read shard {}: {e}", path.display()))?;
            if n == 0 {
                break;
            }
            filled += n;
        }
        if filled == 0 {
            break;
        }
        let slice = &buf[..filled];
        root_hasher.update(slice);
        chunk_hashes.push(*blake3::hash(slice).as_bytes());
    }

    Ok(IndexedShard {
        path: path.to_path_buf(),
        total_bytes,
        chunk_size,
        root_blake3: *root_hasher.finalize().as_bytes(),
        chunk_blake3_hashes: chunk_hashes,
    })
}

/// Thread-safe catalog of locally hosted `.safetensors` shards indexed by BLAKE3.
#[derive(Debug, Default)]
pub struct LocalShardCatalog {
    shards: Mutex<HashMap<(String, String), IndexedShard>>,
}

impl LocalShardCatalog {
    /// Create an empty shard catalog.
    pub fn new() -> Self {
        Self::default()
    }

    /// Index one `.safetensors` shard file under `(model_id, shard_name)`.
    pub fn register_shard(
        &self,
        model_id: &str,
        shard_name: &str,
        path: PathBuf,
    ) -> Result<(), String> {
        if model_id.trim().is_empty() {
            return Err("model_id must not be empty".into());
        }
        if !is_valid_shard_name(shard_name) {
            return Err(format!("invalid shard name '{shard_name}'"));
        }
        if !path.is_file() {
            return Err(format!("shard path {} is not a file", path.display()));
        }
        let indexed = index_shard_file(&path, P2P_SHARD_CHUNK_BYTES)?;
        lock(&self.shards).insert((model_id.to_string(), shard_name.to_string()), indexed);
        Ok(())
    }

    /// Scan `dir` for `.safetensors` shards and index them under `model_id`.
    pub fn register_dir(&self, model_id: &str, dir: &Path) -> Result<usize, String> {
        if dir.is_file() {
            let Some(name) = dir.file_name().and_then(|n| n.to_str()) else {
                return Ok(0);
            };
            if is_valid_shard_name(name) {
                self.register_shard(model_id, name, dir.to_path_buf())?;
                return Ok(1);
            }
            return Ok(0);
        }
        if !dir.is_dir() {
            return Ok(0);
        }
        let entries = std::fs::read_dir(dir)
            .map_err(|e| format!("reading shard dir {}: {e}", dir.display()))?;
        let mut count = 0usize;
        for entry in entries.flatten() {
            let path = entry.path();
            if !path.is_file() {
                continue;
            }
            let Some(name) = path
                .file_name()
                .and_then(|n| n.to_str())
                .map(str::to_string)
            else {
                continue;
            };
            if is_valid_shard_name(&name) {
                self.register_shard(model_id, &name, path)?;
                count += 1;
            }
        }
        Ok(count)
    }

    /// Check whether `(model_id, shard_name)` is indexed locally.
    pub fn has_shard(&self, model_id: &str, shard_name: &str) -> bool {
        if !is_valid_shard_name(shard_name) {
            return false;
        }
        lock(&self.shards).contains_key(&(model_id.to_string(), shard_name.to_string()))
    }

    /// Build a [`ShardManifestResponse`] for an incoming [`ShardManifestRequest`].
    pub fn handle_manifest_request(&self, req: &ShardManifestRequest) -> ShardManifestResponse {
        if !is_valid_shard_name(&req.shard_name) {
            return ShardManifestResponse {
                available: false,
                total_bytes: 0,
                chunk_size: P2P_SHARD_CHUNK_BYTES,
                root_blake3: [0u8; 32],
                chunk_blake3_hashes: Vec::new(),
            };
        }
        let guard = lock(&self.shards);
        match guard.get(&(req.model_id.clone(), req.shard_name.clone())) {
            Some(entry) => ShardManifestResponse {
                available: true,
                total_bytes: entry.total_bytes,
                chunk_size: entry.chunk_size,
                root_blake3: entry.root_blake3,
                chunk_blake3_hashes: entry.chunk_blake3_hashes.clone(),
            },
            None => ShardManifestResponse {
                available: false,
                total_bytes: 0,
                chunk_size: P2P_SHARD_CHUNK_BYTES,
                root_blake3: [0u8; 32],
                chunk_blake3_hashes: Vec::new(),
            },
        }
    }

    /// Serve a single [`ShardChunkRequest`] from disk with its expected BLAKE3 hash.
    pub fn handle_chunk_request(
        &self,
        req: &ShardChunkRequest,
    ) -> Result<ShardChunkResponse, String> {
        if !is_valid_shard_name(&req.shard_name) {
            return Err(format!("invalid shard name '{}'", req.shard_name));
        }
        let entry = lock(&self.shards)
            .get(&(req.model_id.clone(), req.shard_name.clone()))
            .cloned()
            .ok_or_else(|| {
                format!(
                    "shard '{}/{}' is not available",
                    req.model_id, req.shard_name
                )
            })?;
        let idx = req.chunk_index as usize;
        let expected_hash = entry
            .chunk_blake3_hashes
            .get(idx)
            .copied()
            .ok_or_else(|| format!("chunk index {} out of range", req.chunk_index))?;

        let offset = u64::from(req.chunk_index).saturating_mul(u64::from(entry.chunk_size));
        if offset >= entry.total_bytes {
            return Err(format!("chunk offset {offset} out of range"));
        }
        let remaining = entry.total_bytes.saturating_sub(offset);
        let to_read = remaining.min(u64::from(entry.chunk_size)) as usize;

        let mut file = std::fs::File::open(&entry.path)
            .map_err(|e| format!("failed to open shard {}: {e}", entry.path.display()))?;
        file.seek(SeekFrom::Start(offset))
            .map_err(|e| format!("failed to seek shard {}: {e}", entry.path.display()))?;
        let mut buf = vec![0u8; to_read];
        file.read_exact(&mut buf)
            .map_err(|e| format!("failed to read shard chunk: {e}"))?;

        Ok(ShardChunkResponse {
            model_id: req.model_id.clone(),
            shard_name: req.shard_name.clone(),
            chunk_index: req.chunk_index,
            data: Bytes::from(buf),
            chunk_blake3: expected_hash,
        })
    }
}

fn manifest_is_consistent(manifest: &ShardManifestResponse) -> bool {
    if !manifest.available || manifest.total_bytes == 0 || manifest.chunk_size == 0 {
        return false;
    }
    let chunk = u64::from(manifest.chunk_size);
    let expected_chunks = manifest.total_bytes.div_ceil(chunk);
    expected_chunks == manifest.chunk_blake3_hashes.len() as u64
}

impl ControlPlaneNetwork {
    /// Access this node's local P2P shard catalog.
    pub fn shard_catalog(&self) -> &Arc<LocalShardCatalog> {
        &self.shard_catalog
    }

    /// Stream `(model_id, shard_name)` from connected mesh peers over QUIC, verifying
    /// per-chunk BLAKE3 digests and full-file `root_blake3` before atomic rename to `dest_path`.
    /// Returns `Ok(true)` if fetched and verified, or `Ok(false)` on miss.
    pub async fn fetch_shard_p2p(
        &self,
        model_id: &str,
        shard_name: &str,
        dest_path: &Path,
    ) -> DiscoveryResult<bool> {
        if !is_valid_shard_name(shard_name) {
            return Err(DiscoveryError::Rejected(format!(
                "invalid shard name '{shard_name}'"
            )));
        }

        let mut candidates = Vec::new();
        let mut seen = HashSet::new();
        for peer in self
            .mesh_peers()
            .into_iter()
            .chain(self.transport.connected_peers())
            .chain(self.registry.registered().into_iter().map(|p| p.peer_id))
        {
            if &peer != self.local_peer_id() && seen.insert(peer.clone()) {
                candidates.push(peer);
            }
        }
        if candidates.is_empty() {
            return Ok(false);
        }

        let manifest_req = Message::ShardManifestRequest(ShardManifestRequest {
            model_id: model_id.to_string(),
            shard_name: shard_name.to_string(),
        });
        let mut manifests_by_root: HashMap<[u8; 32], (ShardManifestResponse, Vec<String>)> =
            HashMap::new();
        for peer in candidates {
            if self.has_admission_control() && !self.is_peer_admitted(&peer) {
                if let Err(e) = self.authenticate_pre_claim(&peer).await {
                    debug!(peer = %short(&peer), error = %e, "pre-shard admission failed");
                    continue;
                }
            }
            match self.transport.request(&peer, &manifest_req).await {
                Ok(Message::ShardManifestResponse(resp)) if manifest_is_consistent(&resp) => {
                    manifests_by_root
                        .entry(resp.root_blake3)
                        .or_insert_with(|| (resp, Vec::new()))
                        .1
                        .push(peer);
                }
                Ok(_) => {}
                Err(e) => {
                    debug!(peer = %short(&peer), error = %e, "shard manifest request failed");
                }
            }
        }
        if manifests_by_root.is_empty() {
            return Ok(false);
        }

        let mut groups: Vec<(ShardManifestResponse, Vec<String>)> =
            manifests_by_root.into_values().collect();
        groups.sort_by_key(|a| std::cmp::Reverse(a.1.len()));

        self.download_verified_shard_from_groups(model_id, shard_name, dest_path, groups)
            .await
    }

    async fn download_verified_shard_from_groups(
        &self,
        model_id: &str,
        shard_name: &str,
        dest_path: &Path,
        groups: Vec<(ShardManifestResponse, Vec<String>)>,
    ) -> DiscoveryResult<bool> {
        for (manifest, mut providers) in groups {
            let num_chunks = manifest.chunk_blake3_hashes.len();
            let mut assembled =
                Vec::with_capacity(usize::try_from(manifest.total_bytes).unwrap_or(0));
            let mut all_chunks_ok = true;

            for (chunk_idx, &expected_hash) in manifest.chunk_blake3_hashes.iter().enumerate() {
                let mut chunk_data: Option<Bytes> = None;
                let mut failed_peers = Vec::new();
                for peer in &providers {
                    let req = Message::ShardChunkRequest(ShardChunkRequest {
                        model_id: model_id.to_string(),
                        shard_name: shard_name.to_string(),
                        chunk_index: chunk_idx as u32,
                    });
                    match self.transport.request(peer, &req).await {
                        Ok(Message::ShardChunkResponse(resp))
                            if resp.model_id == model_id
                                && resp.shard_name == shard_name
                                && resp.chunk_index == chunk_idx as u32 =>
                        {
                            let data = resp.data;
                            let verified = tokio::task::spawn_blocking(move || {
                                let actual = *blake3::hash(&data).as_bytes();
                                (actual == expected_hash).then_some(data)
                            })
                            .await
                            .ok()
                            .flatten();
                            if let Some(valid) = verified {
                                chunk_data = Some(valid);
                                break;
                            }
                            warn!(
                                peer = %short(peer),
                                shard = %shard_name,
                                chunk = chunk_idx,
                                "rejecting P2P shard chunk with mismatched BLAKE3 digest"
                            );
                            failed_peers.push(peer.clone());
                        }
                        Ok(_) | Err(_) => {
                            failed_peers.push(peer.clone());
                        }
                    }
                }
                if !failed_peers.is_empty() {
                    providers.retain(|p| !failed_peers.contains(p));
                    providers.extend(failed_peers);
                }
                if let Some(valid) = chunk_data {
                    assembled.extend_from_slice(&valid);
                } else {
                    all_chunks_ok = false;
                    break;
                }
            }

            if !all_chunks_ok
                || assembled.len() as u64 != manifest.total_bytes
                || num_chunks != manifest.chunk_blake3_hashes.len()
            {
                continue;
            }

            let expected_root = manifest.root_blake3;
            let dest = dest_path.to_path_buf();
            let written = tokio::task::spawn_blocking(move || -> std::io::Result<bool> {
                let actual_root = *blake3::hash(&assembled).as_bytes();
                if actual_root != expected_root {
                    return Ok(false);
                }
                if let Some(parent) = dest.parent() {
                    std::fs::create_dir_all(parent)?;
                }
                let part = dest.with_extension("safetensors.part");
                std::fs::write(&part, &assembled)?;
                std::fs::rename(&part, &dest)?;
                Ok(true)
            })
            .await
            .map_err(|e| DiscoveryError::Transport(format!("shard write panicked: {e}")))?
            .map_err(|e| DiscoveryError::Transport(format!("writing shard: {e}")))?;

            if written {
                let _ = self.shard_catalog.register_shard(
                    model_id,
                    shard_name,
                    dest_path.to_path_buf(),
                );
                return Ok(true);
            }
        }

        Ok(false)
    }
}

#[cfg(test)]
#[path = "p2p_weights_tests.rs"]
mod tests;
