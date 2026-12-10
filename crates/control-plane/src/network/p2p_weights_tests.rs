use super::*;
use crate::network::tests::{fast_cfg, seed_addr, start_with};
use crate::transport::RequestHandler;
use async_trait::async_trait;
use protocol::{LayerRange, Message, PeerId, RpcErrorCode, ShardChunkResponse};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

struct CorruptChunkHandler {
    catalog: Arc<LocalShardCatalog>,
    corrupted_sent: AtomicBool,
}

#[async_trait]
impl RequestHandler for CorruptChunkHandler {
    async fn handle(&self, _from: &PeerId, request: Message) -> Message {
        match request {
            Message::ShardManifestRequest(req) => {
                Message::ShardManifestResponse(self.catalog.handle_manifest_request(&req))
            }
            Message::ShardChunkRequest(req) => match self.catalog.handle_chunk_request(&req) {
                Ok(mut resp) => {
                    if !resp.data.is_empty() {
                        let mut tampered = resp.data.to_vec();
                        tampered[0] ^= 0xFF;
                        resp.data = bytes::Bytes::from(tampered);
                        self.corrupted_sent.store(true, Ordering::SeqCst);
                    }
                    Message::ShardChunkResponse(ShardChunkResponse { ..resp })
                }
                Err(msg) => Message::error(RpcErrorCode::BadRequest, msg),
            },
            _ => Message::error(RpcErrorCode::Unsupported, "unused"),
        }
    }
}

fn temp_shard_dir(label: &str) -> PathBuf {
    let stamp = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let dir = std::env::temp_dir().join(format!(
        "harmony-p2p-{label}-{}-{stamp}",
        std::process::id()
    ));
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

#[tokio::test]
async fn test_p2p_blake3_shard_swarming_verifies_chunks_and_rejects_corrupted_peer() {
    let dir_a = temp_shard_dir("peer-a");
    let dir_b = temp_shard_dir("peer-b");
    let dir_c = temp_shard_dir("peer-c");

    let model_id = "org/model-test";
    let shard_name = "model-00001-of-00002.safetensors";
    let total_len = (P2P_SHARD_CHUNK_BYTES as usize) * 2 + 12345;
    let payload: Vec<u8> = (0..total_len).map(|i| ((i * 31 + 7) % 251) as u8).collect();
    let shard_a = dir_a.join(shard_name);
    let shard_b = dir_b.join(shard_name);
    std::fs::write(&shard_a, &payload).unwrap();
    std::fs::write(&shard_b, &payload).unwrap();

    // Peer A: honest catalog served via ControlPlaneNetwork default handler.
    let peer_a = start_with(fast_cfg()).await;
    peer_a
        .shard_catalog()
        .register_shard(model_id, shard_name, shard_a.clone())
        .unwrap();

    // Peer B: Byzantine peer whose catalog returns valid manifest but tampers chunk bytes.
    let corrupt_catalog = Arc::new(LocalShardCatalog::new());
    corrupt_catalog
        .register_shard(model_id, shard_name, shard_b)
        .unwrap();
    let corrupt_handler = Arc::new(CorruptChunkHandler {
        catalog: corrupt_catalog,
        corrupted_sent: AtomicBool::new(false),
    });
    let peer_b = ControlPlaneNetwork::start(fast_cfg(), corrupt_handler)
        .await
        .unwrap();

    // Peer C connects to Peer B first, then Peer A.
    let peer_c = start_with(fast_cfg()).await;
    peer_c.connect_bootstrap(&seed_addr(&peer_b)).await.unwrap();
    peer_c.connect_bootstrap(&seed_addr(&peer_a)).await.unwrap();
    peer_c.set_local_capability(crate::network::tests::capability(
        peer_c.local_peer_id(),
        LayerRange { start: 0, end: 8 },
    ));
    peer_b.set_local_capability(crate::network::tests::capability(
        peer_b.local_peer_id(),
        LayerRange { start: 0, end: 8 },
    ));
    peer_a.set_local_capability(crate::network::tests::capability(
        peer_a.local_peer_id(),
        LayerRange { start: 0, end: 8 },
    ));
    peer_c.register_with_bootstrap().await.unwrap();

    // Path traversal shard names must be refused locally and remotely.
    assert!(peer_a
        .shard_catalog()
        .register_shard(model_id, "../escape.safetensors", shard_a.clone())
        .is_err());
    assert!(peer_c
        .fetch_shard_p2p(
            model_id,
            "../escape.safetensors",
            &dir_c.join("bad.safetensors")
        )
        .await
        .is_err());

    let dest = dir_c.join(shard_name);
    let ok = peer_c
        .fetch_shard_p2p(model_id, shard_name, &dest)
        .await
        .unwrap();
    assert!(ok, "Peer C should recover shard from honest Peer A");
    assert_eq!(std::fs::read(&dest).unwrap(), payload);

    peer_c.shutdown().await;
    peer_b.shutdown().await;
    peer_a.shutdown().await;
    let _ = std::fs::remove_dir_all(dir_a);
    let _ = std::fs::remove_dir_all(dir_b);
    let _ = std::fs::remove_dir_all(dir_c);
}
