use super::*;
use axum::{extract::Path as AxumPath, http::StatusCode, routing::get, Router};
use std::collections::HashMap;
use std::sync::{Arc, Mutex};

fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
}

fn temp_dir(name: &str) -> PathBuf {
    let stamp = format!("{}-{}-{}", name, std::process::id(), chrono_like_now());
    std::env::temp_dir().join(stamp)
}

fn chrono_like_now() -> u128 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0)
}

#[tokio::test]
async fn assigned_middle_slice_downloads_only_needed_shards() {
    let repo = "Qwen/Qwen2.5-1.5B-Instruct";
    let requests = Arc::new(Mutex::new(Vec::<String>::new()));

    let config = serde_json::json!({
        "model_type": "qwen2",
        "vocab_size": 32000,
        "hidden_size": 512,
        "intermediate_size": 1536,
        "num_hidden_layers": 28,
        "num_attention_heads": 8,
        "num_key_value_heads": 4,
        "head_dim": 64,
        "rms_norm_eps": 1e-5,
        "rope_theta": 10000.0,
        "max_position_embeddings": 4096,
        "attention_bias": true
    })
    .to_string();

    let index = serde_json::json!({
        "weight_map": {
            "model.embed_tokens.weight": "model-00001-of-00003.safetensors",
            "model.layers.0.self_attn.q_proj.weight": "model-00001-of-00003.safetensors",
            "model.layers.7.self_attn.q_proj.weight": "model-00001-of-00003.safetensors",
            "model.layers.8.self_attn.q_proj.weight": "model-00002-of-00003.safetensors",
            "model.layers.15.self_attn.q_proj.weight": "model-00002-of-00003.safetensors",
            "model.layers.16.self_attn.q_proj.weight": "model-00003-of-00003.safetensors",
            "model.layers.27.self_attn.q_proj.weight": "model-00003-of-00003.safetensors",
            "model.norm.weight": "model-00003-of-00003.safetensors",
            "lm_head.weight": "model-00003-of-00003.safetensors"
        }
    })
    .to_string();

    let files: Arc<HashMap<String, Vec<u8>>> = Arc::new(HashMap::from([
        (
            format!("{repo}/resolve/main/config.json"),
            config.into_bytes(),
        ),
        (
            format!("{repo}/resolve/main/tokenizer.json"),
            b"{\"model\":{}}".to_vec(),
        ),
        (
            format!("{repo}/resolve/main/model.safetensors.index.json"),
            index.into_bytes(),
        ),
        (
            format!("{repo}/resolve/main/model-00001-of-00003.safetensors"),
            b"shard1".to_vec(),
        ),
        (
            format!("{repo}/resolve/main/model-00002-of-00003.safetensors"),
            b"shard2".to_vec(),
        ),
        (
            format!("{repo}/resolve/main/model-00003-of-00003.safetensors"),
            b"shard3".to_vec(),
        ),
    ]));

    let app = {
        let files = files.clone();
        let requests = requests.clone();
        Router::new().route(
            "/{*path}",
            get(move |AxumPath(path): AxumPath<String>| {
                let files = files.clone();
                let requests = requests.clone();
                async move {
                    lock(&requests).push(path.clone());
                    if let Some(body) = files.get(&path) {
                        (StatusCode::OK, body.clone())
                    } else {
                        (StatusCode::NOT_FOUND, Vec::new())
                    }
                }
            }),
        )
    };

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let server = tokio::spawn(async move {
        axum::serve(listener, app).await.unwrap();
    });

    let cache = temp_dir("hf-fetch-test");
    let range = LayerRange { start: 8, end: 16 };
    let base = format!("http://{addr}");
    let out = fetch_slice_artifacts_with_base(repo, Some(&cache), range, 28, &base, false)
        .await
        .unwrap();

    let calls = lock(&requests).clone();
    assert!(
        calls.contains(&format!("{repo}/resolve/main/config.json")),
        "missing config fetch: {calls:?}"
    );
    assert!(
        calls.contains(&format!("{repo}/resolve/main/tokenizer.json")),
        "missing tokenizer fetch: {calls:?}"
    );
    assert!(
        calls.contains(&format!("{repo}/resolve/main/model.safetensors.index.json")),
        "missing index fetch: {calls:?}"
    );
    assert!(
        calls.contains(&format!(
            "{repo}/resolve/main/model-00002-of-00003.safetensors"
        )),
        "missing middle shard fetch: {calls:?}"
    );
    assert!(
        !calls.contains(&format!(
            "{repo}/resolve/main/model-00001-of-00003.safetensors"
        )),
        "unexpected first shard fetch: {calls:?}"
    );
    assert!(
        !calls.contains(&format!(
            "{repo}/resolve/main/model-00003-of-00003.safetensors"
        )),
        "unexpected final shard fetch: {calls:?}"
    );

    assert!(out.ends_with(sanitize_repo_id(repo)));
    let _ = std::fs::remove_dir_all(cache);
    server.abort();
}

#[test]
fn needed_shards_includes_head_shard_only_when_early_exit_enabled() {
    let index = serde_json::json!({
        "weight_map": {
            "model.embed_tokens.weight": "shard1.safetensors",
            "model.layers.0.self_attn.q_proj.weight": "shard1.safetensors",
            "model.layers.15.self_attn.q_proj.weight": "shard2.safetensors",
            "model.layers.27.self_attn.q_proj.weight": "shard3.safetensors",
            "model.norm.weight": "shard3.safetensors",
            "lm_head.weight": "shard3.safetensors"
        }
    })
    .to_string();

    let mid = LayerRange { start: 8, end: 16 };
    let without = needed_shards_for_range(&index, mid, 28, false).unwrap();
    assert_eq!(without, vec!["shard2.safetensors"]);

    let with_exit = needed_shards_for_range(&index, mid, 28, true).unwrap();
    assert_eq!(with_exit, vec!["shard2.safetensors", "shard3.safetensors"]);
}
