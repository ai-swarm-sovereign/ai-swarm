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

    assert!(out.ends_with(sanitize_repo_id(repo).unwrap()));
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

#[test]
fn repo_id_validation_rejects_traversal_and_malformed_ids() {
    assert!(validate_repo_id("Qwen/Qwen2.5-1.5B-Instruct").is_ok());
    assert!(validate_repo_id("gpt2").is_ok());
    assert!(validate_repo_id("meta-llama/Llama-3.1_8B-Instruct").is_ok());
    assert_eq!(
        sanitize_repo_id("Qwen/Qwen2.5-1.5B-Instruct").unwrap(),
        "Qwen-Qwen2.5-1.5B-Instruct"
    );

    for bad in [
        "",
        "   ",
        ".",
        "..",
        "../bar",
        "foo/..",
        "foo/../../bar",
        "/etc/passwd",
        "org/model/extra",
        "org/",
        "/model",
        "org//model",
        "org\\model",
        "org/model\0",
        " org/model",
    ] {
        assert!(
            validate_repo_id(bad).is_err(),
            "expected validate_repo_id to reject '{bad}'"
        );
        assert!(
            sanitize_repo_id(bad).is_err(),
            "expected sanitize_repo_id to reject '{bad}'"
        );
        assert!(
            model_cache_dir(bad, None).is_err(),
            "expected model_cache_dir to reject '{bad}'"
        );
    }
}

#[test]
fn needed_shards_rejects_traversal_and_invalid_shard_names() {
    let mid = LayerRange { start: 8, end: 16 };
    for bad_shard in [
        "../escape.safetensors",
        "../../etc/passwd",
        "/etc/passwd",
        "/tmp/evil.safetensors",
        "sub/model-00001.safetensors",
        "..\\escape.safetensors",
        ".hidden.safetensors",
        "model..safetensors",
        "weights.bin",
    ] {
        let index = serde_json::json!({
            "weight_map": {
                "model.layers.8.self_attn.q_proj.weight": bad_shard,
            }
        })
        .to_string();
        assert!(
            needed_shards_for_range(&index, mid, 28, false).is_err(),
            "expected needed_shards_for_range to reject shard '{bad_shard}'"
        );
    }
}

#[tokio::test]
async fn fetch_and_prepare_reject_traversal_repo_ids_and_malicious_weight_map() {
    let root = temp_dir("hf-sec-031");
    let cache_root = root.join("cache");
    std::fs::create_dir_all(&cache_root).unwrap();

    for bad_repo in ["..", ".", "foo/../../bar", "/etc/passwd"] {
        assert!(
            prepare_model_metadata_with_base(bad_repo, Some(&cache_root), "http://127.0.0.1:1")
                .await
                .is_err(),
            "prepare_model_metadata_with_base must reject '{bad_repo}'"
        );
        assert!(
            fetch_slice_artifacts_with_base(
                bad_repo,
                Some(&cache_root),
                LayerRange { start: 0, end: 1 },
                2,
                "http://127.0.0.1:1",
                false,
            )
            .await
            .is_err(),
            "fetch_slice_artifacts_with_base must reject '{bad_repo}'"
        );
    }

    let config = serde_json::json!({
        "model_type": "qwen2",
        "vocab_size": 32000,
        "hidden_size": 512,
        "intermediate_size": 1536,
        "num_hidden_layers": 4,
        "num_attention_heads": 8,
        "num_key_value_heads": 4,
        "head_dim": 64,
        "rms_norm_eps": 1e-5,
        "rope_theta": 10000.0,
        "max_position_embeddings": 4096,
        "attention_bias": true
    })
    .to_string();

    let evil_index = serde_json::json!({
        "weight_map": {
            "model.embed_tokens.weight": "../escape.safetensors",
            "model.layers.0.self_attn.q_proj.weight": "../escape.safetensors"
        }
    })
    .to_string();

    let repo = "Qwen/Evil-Index-Test";
    let requests = Arc::new(Mutex::new(Vec::<String>::new()));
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
            evil_index.into_bytes(),
        ),
        (
            format!("{repo}/resolve/main/../escape.safetensors"),
            b"pwned".to_vec(),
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

    let base = format!("http://{addr}");
    let res = fetch_slice_artifacts_with_base(
        repo,
        Some(&cache_root),
        LayerRange { start: 0, end: 2 },
        4,
        &base,
        false,
    )
    .await;
    assert!(
        res.is_err(),
        "expected fetch_slice_artifacts_with_base to reject traversal weight_map"
    );
    assert!(
        !cache_root.join("escape.safetensors").exists(),
        "traversal shard must never be written outside repo cache dir"
    );
    let calls = lock(&requests).clone();
    assert!(
        !calls.iter().any(|c| c.contains("escape.safetensors")),
        "traversal shard URL must never be requested: {calls:?}"
    );

    server.abort();
    let _ = std::fs::remove_dir_all(root);
}
