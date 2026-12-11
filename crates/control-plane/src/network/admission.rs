//! Shared-secret BLAKE3 cluster admission proofs and dynamic peer-ID allowlist
//! parsing and file hot-reloading.

use super::{
    lock, now_unix_ms, ControlPlaneNetwork, ALLOWED_PEERS_RELOAD_INTERVAL,
    MAX_ADMISSION_REPLAY_CACHE,
};
use protocol::serialization::WIRE_VERSION;
use protocol::{AdmissionProof, PeerId, PeerRegister};
use sha2::{Digest, Sha256};
use std::collections::HashSet;
use std::path::PathBuf;
use std::sync::atomic::Ordering;
use std::sync::Arc;
use std::time::Duration;
use subtle::ConstantTimeEq;
use tokio::sync::watch;
use tracing::debug;

const ACK_PROOF_PREFIX: &str = "harmony-ack-v1|";

/// Shared-secret cluster admission policy enforced on LAN beacons and `PeerRegister`.
#[derive(Debug, Clone)]
pub struct AdmissionConfig {
    /// 32-byte key derived from the cluster secret.
    pub secret_key: [u8; 32],
    /// Maximum allowed clock skew for replay-window validation of admission proofs.
    pub max_clock_skew: Duration,
}

impl AdmissionConfig {
    /// Derive a 32-byte admission key from a shared cluster secret string.
    pub fn from_secret(secret: &str) -> Self {
        let mut hasher = Sha256::new();
        hasher.update(secret.as_bytes());
        Self {
            secret_key: hasher.finalize().into(),
            max_clock_skew: Duration::from_secs(30),
        }
    }
}

/// Enterprise peer-ID allowlist configuration with optional periodic file reload.
#[derive(Debug, Clone)]
pub struct AllowlistConfig {
    /// Static seed set of permitted [`PeerId`]s.
    pub peers: HashSet<PeerId>,
    /// Optional newline-delimited allowlist file watched for dynamic membership updates.
    pub file_path: Option<PathBuf>,
    /// Poll interval when `file_path` is set.
    pub reload_interval: Duration,
}

pub(super) fn admission_payload(
    peer_id: &str,
    listen_addr: &str,
    wire_version: u8,
    vocab_fingerprint: u64,
    timestamp_ms: u64,
    nonce: u64,
) -> Vec<u8> {
    format!(
        "harmony-admission-v2|{peer_id}|{listen_addr}|{wire_version}|{vocab_fingerprint}|{timestamp_ms}|{nonce}"
    )
    .into_bytes()
}

pub(super) fn admission_tag(
    secret_key: &[u8; 32],
    peer_id: &str,
    listen_addr: &str,
    wire_version: u8,
    vocab_fingerprint: u64,
    timestamp_ms: u64,
    nonce: u64,
) -> [u8; 32] {
    *blake3::keyed_hash(
        secret_key,
        &admission_payload(
            peer_id,
            listen_addr,
            wire_version,
            vocab_fingerprint,
            timestamp_ms,
            nonce,
        ),
    )
    .as_bytes()
}

pub(super) fn lan_beacon_payload(
    peer_id: &str,
    listen_port: u16,
    wire_version: u8,
    vocab_fingerprint: u64,
    timestamp_ms: u64,
    nonce: u64,
) -> Vec<u8> {
    format!(
        "harmony-lan-beacon-v2|{peer_id}|{listen_port}|{wire_version}|{vocab_fingerprint}|{timestamp_ms}|{nonce}"
    )
    .into_bytes()
}

pub(super) fn lan_beacon_tag(
    secret_key: &[u8; 32],
    peer_id: &str,
    listen_port: u16,
    wire_version: u8,
    vocab_fingerprint: u64,
    timestamp_ms: u64,
    nonce: u64,
) -> [u8; 32] {
    *blake3::keyed_hash(
        secret_key,
        &lan_beacon_payload(
            peer_id,
            listen_port,
            wire_version,
            vocab_fingerprint,
            timestamp_ms,
            nonce,
        ),
    )
    .as_bytes()
}

pub(super) fn admission_ack_tag(
    secret_key: &[u8; 32],
    responder_id: &str,
    requester_id: &str,
    wire_version: u8,
    request_nonce: u64,
) -> [u8; 32] {
    let payload = format!(
        "harmony-admission-ack|{responder_id}|{requester_id}|{wire_version}|{request_nonce}"
    );
    *blake3::keyed_hash(secret_key, payload.as_bytes()).as_bytes()
}

/// Compare an untrusted MAC/tag slice against an expected 32-byte digest in constant time.
pub(super) fn constant_time_tag_eq(provided: &[u8], expected: &[u8; 32]) -> bool {
    provided.len() == expected.len() && bool::from(provided.ct_eq(expected))
}

pub(super) fn hex_encode(bytes: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(bytes.len() * 2);
    for b in bytes {
        out.push(HEX[(b >> 4) as usize] as char);
        out.push(HEX[(b & 0x0f) as usize] as char);
    }
    out
}

pub(super) fn hex_decode(s: &str) -> Option<Vec<u8>> {
    let bytes = s.as_bytes();
    if !bytes.len().is_multiple_of(2) {
        return None;
    }
    let mut out = Vec::with_capacity(bytes.len() / 2);
    let mut i = 0;
    while i < bytes.len() {
        let hi = (bytes[i] as char).to_digit(16)?;
        let lo = (bytes[i + 1] as char).to_digit(16)?;
        out.push(((hi << 4) | lo) as u8);
        i += 2;
    }
    Some(out)
}

/// Parse and normalize one allowlist entry (stripping optional `sha256:` prefix
/// and validating a 64-character SHA-256 hex digest). Returns `None` on invalid input.
pub fn parse_allowed_peer_id(raw: &str) -> Option<PeerId> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.starts_with('#') {
        return None;
    }
    let stripped = trimmed
        .strip_prefix("sha256:")
        .or_else(|| trimmed.strip_prefix("SHA256:"))
        .unwrap_or(trimmed)
        .trim();
    if stripped.len() == 64 && stripped.bytes().all(|b| b.is_ascii_hexdigit()) {
        Some(stripped.to_ascii_lowercase())
    } else {
        tracing::warn!(entry = %trimmed, "ignoring invalid allowed-peers entry (expected 64-char hex or sha256:<64-hex>)");
        None
    }
}

/// Parse newline-delimited peer identities, ignoring blank lines, `#` comments,
/// and invalid hex entries while stripping optional `sha256:` prefixes.
pub fn parse_allowed_peers_text(text: &str) -> HashSet<PeerId> {
    text.lines().filter_map(parse_allowed_peer_id).collect()
}
impl ControlPlaneNetwork {
    pub(super) fn admission_proof_for(
        &self,
        peer_id: &str,
        listen_addr: &str,
        vocab_fingerprint: u64,
    ) -> Option<AdmissionProof> {
        let admission = self.admission.as_ref()?;
        let timestamp_ms = now_unix_ms();
        let nonce = self.nonce.fetch_add(1, Ordering::Relaxed);
        let tag = admission_tag(
            &admission.secret_key,
            peer_id,
            listen_addr,
            WIRE_VERSION,
            vocab_fingerprint,
            timestamp_ms,
            nonce,
        )
        .to_vec();
        Some(AdmissionProof {
            timestamp_ms,
            nonce,
            tag,
        })
    }

    pub(super) fn record_admission_nonce_at(
        &self,
        peer_id: &str,
        timestamp_ms: u64,
        nonce: u64,
        max_clock_skew: Duration,
        now_ms: u64,
    ) -> bool {
        let ttl_ms = (max_clock_skew.as_millis() as u64).saturating_mul(2);
        let mut cache = lock(&self.admission_replay_cache);
        cache.retain(|_, seen_at| now_ms.saturating_sub(*seen_at) <= ttl_ms);
        let key = (peer_id.to_string(), timestamp_ms, nonce);
        if cache.contains_key(&key) {
            return false;
        }
        if cache.len() >= MAX_ADMISSION_REPLAY_CACHE {
            if let Some(oldest_key) = cache
                .iter()
                .min_by_key(|(_, seen_at)| *seen_at)
                .map(|(k, _)| k.clone())
            {
                cache.remove(&oldest_key);
            }
        }
        cache.insert(key, now_ms);
        true
    }

    pub(super) fn verify_registration_admission(
        &self,
        peer_id: &str,
        reg: &PeerRegister,
    ) -> Result<(), String> {
        let Some(admission) = self.admission.as_ref() else {
            return Ok(());
        };
        let Some(proof) = reg.admission.as_ref() else {
            return Err("invalid or missing cluster key (missing admission proof)".into());
        };
        let now = now_unix_ms();
        let age = now.abs_diff(proof.timestamp_ms);
        if age > admission.max_clock_skew.as_millis() as u64 {
            return Err("admission proof timestamp is outside the allowed skew".into());
        }
        let expected = admission_tag(
            &admission.secret_key,
            peer_id,
            &reg.capability.listen_addr,
            WIRE_VERSION,
            reg.capability.vocab_fingerprint,
            proof.timestamp_ms,
            proof.nonce,
        );
        if !constant_time_tag_eq(&proof.tag, &expected) {
            return Err("invalid or missing cluster key (admission proof mismatch)".into());
        }
        if !self.record_admission_nonce_at(
            peer_id,
            proof.timestamp_ms,
            proof.nonce,
            admission.max_clock_skew,
            now,
        ) {
            return Err("replayed cluster key admission proof".into());
        }
        Ok(())
    }

    pub(super) fn admission_ack_reason(
        &self,
        responder_id: &str,
        requester_id: &str,
        request_nonce: u64,
    ) -> String {
        let Some(admission) = self.admission.as_ref() else {
            return String::new();
        };
        let tag = admission_ack_tag(
            &admission.secret_key,
            responder_id,
            requester_id,
            WIRE_VERSION,
            request_nonce,
        );
        format!("{ACK_PROOF_PREFIX}{}", hex_encode(&tag))
    }

    pub(super) fn verify_register_ack_admission(
        &self,
        responder_id: &str,
        request_nonce: u64,
        reason: &str,
    ) -> Result<(), String> {
        let Some(admission) = self.admission.as_ref() else {
            return Ok(());
        };
        let Some(hex_tag) = reason.strip_prefix(ACK_PROOF_PREFIX) else {
            return Err("rejected peer join — invalid or missing cluster key on seed ack".into());
        };
        let Some(decoded) = hex_decode(hex_tag) else {
            return Err("rejected peer join — malformed cluster key proof on seed ack".into());
        };
        let expected = admission_ack_tag(
            &admission.secret_key,
            responder_id,
            self.local_peer_id(),
            WIRE_VERSION,
            request_nonce,
        );
        if !constant_time_tag_eq(&decoded, &expected) {
            return Err("rejected peer join — cluster key mismatch on seed ack".into());
        }
        Ok(())
    }

    pub(super) async fn allowlist_reload_loop(net: Arc<Self>, mut shutdown: watch::Receiver<bool>) {
        let Some(cfg) = net.cfg.allowlist.clone() else {
            return;
        };
        let Some(path) = cfg.file_path.clone() else {
            return;
        };
        let mut ticker =
            tokio::time::interval(cfg.reload_interval.max(ALLOWED_PEERS_RELOAD_INTERVAL));
        ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);

        loop {
            tokio::select! {
                _ = ticker.tick() => {}
                _ = shutdown.changed() => return,
            }

            let path_clone = path.clone();
            let loaded = tokio::task::spawn_blocking(move || {
                let metadata = std::fs::metadata(&path_clone)?;
                let modified = metadata.modified().ok();
                let text = std::fs::read_to_string(&path_clone)?;
                Ok::<_, std::io::Error>((modified, parse_allowed_peers_text(&text)))
            })
            .await;

            let (modified, from_file) = match loaded {
                Ok(Ok(v)) => v,
                Ok(Err(e)) => {
                    debug!(path = %path.display(), error = %e, "allowlist reload skipped");
                    continue;
                }
                Err(e) => {
                    debug!(path = %path.display(), error = %e, "allowlist reload task failed");
                    continue;
                }
            };

            let mut changed = true;
            if let Some(ts) = modified {
                let mut slot = lock(&net.last_allowed_file_modified);
                if slot.is_some_and(|last| last == ts) {
                    changed = false;
                } else {
                    *slot = Some(ts);
                }
            }
            if !changed {
                continue;
            }

            let mut merged = cfg.peers.clone();
            merged.extend(from_file);
            net.registry.set_allowed_peers(Some(merged.clone()));

            for peer in net.mesh_peers() {
                if !merged.contains(&peer) {
                    net.forget_peer(&peer);
                }
            }
        }
    }
}
