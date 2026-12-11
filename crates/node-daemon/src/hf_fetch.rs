//! Selective HuggingFace Hub weight downloader (`--hf-model`) that fetches
//! `config.json`, `tokenizer.json`, and only the `.safetensors` shards
//! required for this node's assigned [`LayerRange`].

use anyhow::{anyhow, bail, Context, Result};
use compute_plane::CandleConfig;
use protocol::LayerRange;
use serde_json::Value;
use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

const HF_BASE_URL: &str = "https://huggingface.co";

#[derive(Debug, Clone)]
pub struct HfModelMetadata {
    pub cache_dir: PathBuf,
    pub total_layers: u16,
    pub layer_mem_mb: u32,
    pub vocab_size: usize,
    pub has_index: bool,
}

pub async fn prepare_model_metadata(
    repo_id: &str,
    cache_root: Option<&Path>,
) -> Result<HfModelMetadata> {
    prepare_model_metadata_with_air_gapped(
        repo_id,
        cache_root,
        crate::cli::config::env_flag_is_true("HARMONY_AIR_GAPPED"),
    )
    .await
}

/// Prepare model metadata while explicitly enforcing `--air-gapped` offline mode.
pub async fn prepare_model_metadata_with_air_gapped(
    repo_id: &str,
    cache_root: Option<&Path>,
    air_gapped: bool,
) -> Result<HfModelMetadata> {
    prepare_model_metadata_with_base_and_air_gapped(repo_id, cache_root, HF_BASE_URL, air_gapped)
        .await
}

pub async fn fetch_slice_artifacts(
    repo_id: &str,
    cache_root: Option<&Path>,
    range: LayerRange,
    total_layers: u16,
) -> Result<PathBuf> {
    fetch_slice_artifacts_with_p2p_and_base_and_air_gapped(
        repo_id,
        cache_root,
        range,
        total_layers,
        HF_BASE_URL,
        false,
        None,
        crate::cli::config::env_flag_is_true("HARMONY_AIR_GAPPED"),
    )
    .await
}

/// Fetch slice artifacts, also downloading `model.norm.weight` / `lm_head.weight`
/// on non-terminal slices when confidence-gated early exit is enabled.
pub async fn fetch_slice_artifacts_for_early_exit(
    repo_id: &str,
    cache_root: Option<&Path>,
    range: LayerRange,
    total_layers: u16,
    early_exit_enabled: bool,
) -> Result<PathBuf> {
    fetch_slice_artifacts_with_p2p_and_base_and_air_gapped(
        repo_id,
        cache_root,
        range,
        total_layers,
        HF_BASE_URL,
        early_exit_enabled,
        None,
        crate::cli::config::env_flag_is_true("HARMONY_AIR_GAPPED"),
    )
    .await
}

/// Fetch slice artifacts, trying BLAKE3-verified P2P shard swarming over QUIC first
/// when `p2p_net` is supplied (`--p2p-weights`), falling back transparently to Hugging Face HTTP.
pub async fn fetch_slice_artifacts_with_p2p(
    repo_id: &str,
    cache_root: Option<&Path>,
    range: LayerRange,
    total_layers: u16,
    early_exit_enabled: bool,
    p2p_net: Option<&control_plane::ControlPlaneNetwork>,
) -> Result<PathBuf> {
    fetch_slice_artifacts_with_p2p_and_air_gapped(
        repo_id,
        cache_root,
        range,
        total_layers,
        early_exit_enabled,
        p2p_net,
        crate::cli::config::env_flag_is_true("HARMONY_AIR_GAPPED"),
    )
    .await
}

/// Fetch slice artifacts with P2P weight swarming and explicit `--air-gapped` enforcement.
pub async fn fetch_slice_artifacts_with_p2p_and_air_gapped(
    repo_id: &str,
    cache_root: Option<&Path>,
    range: LayerRange,
    total_layers: u16,
    early_exit_enabled: bool,
    p2p_net: Option<&control_plane::ControlPlaneNetwork>,
    air_gapped: bool,
) -> Result<PathBuf> {
    fetch_slice_artifacts_with_p2p_and_base_and_air_gapped(
        repo_id,
        cache_root,
        range,
        total_layers,
        HF_BASE_URL,
        early_exit_enabled,
        p2p_net,
        air_gapped,
    )
    .await
}

#[cfg(test)]
async fn prepare_model_metadata_with_base(
    repo_id: &str,
    cache_root: Option<&Path>,
    base_url: &str,
) -> Result<HfModelMetadata> {
    prepare_model_metadata_with_base_and_air_gapped(repo_id, cache_root, base_url, false).await
}

async fn prepare_model_metadata_with_base_and_air_gapped(
    repo_id: &str,
    cache_root: Option<&Path>,
    base_url: &str,
    air_gapped: bool,
) -> Result<HfModelMetadata> {
    validate_repo_id(repo_id)?;
    let cache_dir = model_cache_dir(repo_id, cache_root)?;
    let client = if air_gapped {
        None
    } else {
        Some(build_hf_client()?)
    };

    download_if_missing(
        client.as_ref(),
        base_url,
        repo_id,
        "config.json",
        &cache_dir,
        false,
    )
    .await
    .context("downloading config.json")?;
    download_if_missing(
        client.as_ref(),
        base_url,
        repo_id,
        "tokenizer.json",
        &cache_dir,
        false,
    )
    .await
    .context("downloading tokenizer.json")?;
    let has_index = download_if_missing(
        client.as_ref(),
        base_url,
        repo_id,
        "model.safetensors.index.json",
        &cache_dir,
        true,
    )
    .await
    .context("probing model.safetensors.index.json")?;

    let cfg_text = tokio::fs::read_to_string(cache_dir.join("config.json"))
        .await
        .context("reading cached config.json")?;
    let cfg = CandleConfig::from_hf_json(&cfg_text).map_err(|e| anyhow!(e.to_string()))?;

    Ok(HfModelMetadata {
        cache_dir,
        total_layers: cfg.n_layers,
        layer_mem_mb: cfg.estimated_layer_mb(),
        vocab_size: cfg.vocab_size,
        has_index,
    })
}

#[cfg(test)]
async fn fetch_slice_artifacts_with_base(
    repo_id: &str,
    cache_root: Option<&Path>,
    range: LayerRange,
    total_layers: u16,
    base_url: &str,
    include_exit_head: bool,
) -> Result<PathBuf> {
    fetch_slice_artifacts_with_p2p_and_base_and_air_gapped(
        repo_id,
        cache_root,
        range,
        total_layers,
        base_url,
        include_exit_head,
        None,
        false,
    )
    .await
}

#[allow(clippy::too_many_arguments)]
async fn fetch_slice_artifacts_with_p2p_and_base_and_air_gapped(
    repo_id: &str,
    cache_root: Option<&Path>,
    range: LayerRange,
    total_layers: u16,
    base_url: &str,
    include_exit_head: bool,
    p2p_net: Option<&control_plane::ControlPlaneNetwork>,
    air_gapped: bool,
) -> Result<PathBuf> {
    validate_repo_id(repo_id)?;
    if !range.is_valid() {
        bail!("invalid layer range {}..{}", range.start, range.end);
    }

    let metadata =
        prepare_model_metadata_with_base_and_air_gapped(repo_id, cache_root, base_url, air_gapped)
            .await?;
    let client = if air_gapped {
        None
    } else {
        Some(build_hf_client()?)
    };

    let shards = if metadata.has_index {
        let index_path = metadata.cache_dir.join("model.safetensors.index.json");
        let index_text = tokio::fs::read_to_string(&index_path)
            .await
            .with_context(|| format!("reading {}", index_path.display()))?;
        needed_shards_for_range(&index_text, range, total_layers, include_exit_head)?
    } else {
        vec!["model.safetensors".to_string()]
    };

    for shard in shards {
        if !control_plane::is_valid_shard_name(&shard) {
            bail!("invalid shard filename '{shard}'");
        }
        let target = metadata.cache_dir.join(&shard);
        let exists = tokio::fs::try_exists(&target)
            .await
            .with_context(|| format!("checking {}", target.display()))?;
        if !exists {
            let fetched_p2p = match p2p_net {
                Some(net) => match net.fetch_shard_p2p(repo_id, &shard, &target).await {
                    Ok(hit) => hit,
                    Err(e) => {
                        tracing::debug!(shard = %shard, error = %e, "P2P shard fetch missed; falling back to HF HTTP");
                        false
                    }
                },
                None => false,
            };
            if !fetched_p2p {
                download_if_missing(
                    client.as_ref(),
                    base_url,
                    repo_id,
                    &shard,
                    &metadata.cache_dir,
                    false,
                )
                .await
                .with_context(|| format!("downloading required shard {shard}"))?;
            }
        }
        if let Some(net) = p2p_net {
            let catalog = net.shard_catalog().clone();
            let repo = repo_id.to_string();
            let shard_name = shard.clone();
            let path = target.clone();
            let _ = tokio::task::spawn_blocking(move || {
                catalog.register_shard(&repo, &shard_name, path)
            })
            .await;
        }
    }

    Ok(metadata.cache_dir)
}

pub(crate) fn needed_shards_for_range(
    index_text: &str,
    range: LayerRange,
    total_layers: u16,
    include_exit_head: bool,
) -> Result<Vec<String>> {
    let json: Value = serde_json::from_str(index_text).context("index json is invalid")?;
    let map = json["weight_map"]
        .as_object()
        .ok_or_else(|| anyhow!("index json is missing weight_map"))?;

    let has_lm_head = map.contains_key("lm_head.weight");
    let mut shards = BTreeSet::new();

    for (tensor, shard) in map {
        let Some(shard_name) = shard.as_str() else {
            continue;
        };
        if !control_plane::is_valid_shard_name(shard_name) {
            bail!(
                "invalid shard filename '{shard_name}' for tensor '{tensor}' in model.safetensors.index.json"
            );
        }
        if is_needed_tensor(tensor, range, total_layers, has_lm_head, include_exit_head) {
            shards.insert(shard_name.to_string());
        }
    }

    if shards.is_empty() {
        bail!(
            "no shard files cover requested layer range {}..{}",
            range.start,
            range.end
        );
    }

    Ok(shards.into_iter().collect())
}

fn is_needed_tensor(
    name: &str,
    range: LayerRange,
    total_layers: u16,
    has_lm_head: bool,
    include_exit_head: bool,
) -> bool {
    if let Some(rest) = name.strip_prefix("model.layers.") {
        let idx = rest.split('.').next().and_then(|n| n.parse::<u16>().ok());
        if let Some(layer) = idx {
            return layer >= range.start && layer < range.end;
        }
    }

    if range.start == 0 && name == "model.embed_tokens.weight" {
        return true;
    }

    let needs_head = range.end == total_layers
        || (include_exit_head
            && range.end < total_layers
            && u32::from(range.end) * 2 >= u32::from(total_layers));

    if needs_head && (name == "model.norm.weight" || name == "lm_head.weight") {
        return true;
    }

    // Tied embeddings on terminal (or early-exit) stages with no explicit lm_head.
    needs_head && !has_lm_head && name == "model.embed_tokens.weight"
}

pub(crate) fn validate_repo_id(repo_id: &str) -> Result<&str> {
    if repo_id.trim().is_empty() {
        bail!("--hf-model must not be empty");
    }
    let segments: Vec<&str> = repo_id.split('/').collect();
    if segments.is_empty() || segments.len() > 2 {
        bail!("invalid Hugging Face repo_id '{repo_id}': expected 1 or 2 path segments");
    }
    for seg in segments {
        if seg.is_empty()
            || seg == "."
            || seg == ".."
            || !seg
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
        {
            bail!("invalid Hugging Face repo_id '{repo_id}': disallowed segment '{seg}'");
        }
    }
    Ok(repo_id)
}

fn model_cache_dir(repo_id: &str, cache_root: Option<&Path>) -> Result<PathBuf> {
    let root = cache_root
        .map(Path::to_path_buf)
        .unwrap_or_else(|| PathBuf::from(".hf-cache"));
    Ok(root.join(sanitize_repo_id(repo_id)?))
}

fn sanitize_repo_id(repo_id: &str) -> Result<String> {
    let valid = validate_repo_id(repo_id)?;
    let sanitized: String = valid
        .chars()
        .map(|c| if c == '/' { '-' } else { c })
        .collect();
    if sanitized.is_empty() || sanitized == "." || sanitized == ".." {
        bail!("invalid Hugging Face repo_id '{repo_id}'");
    }
    Ok(sanitized)
}

fn is_allowed_artifact_rel_path(rel_path: &str) -> bool {
    matches!(
        rel_path,
        "config.json" | "tokenizer.json" | "model.safetensors.index.json"
    ) || control_plane::is_valid_shard_name(rel_path)
}

/// Return `true` when `url` is an HTTPS Hugging Face Hub or CDN/LFS/Xet redirect target.
pub(crate) fn is_allowed_hf_redirect_url(url: &reqwest::Url) -> bool {
    if url.scheme() != "https" || !url.username().is_empty() || url.password().is_some() {
        return false;
    }
    let Some(raw_host) = url.host_str() else {
        return false;
    };
    let host = raw_host
        .trim_matches(['[', ']'])
        .trim_end_matches('.')
        .to_ascii_lowercase();
    if host.is_empty() || host.parse::<std::net::IpAddr>().is_ok() {
        return false;
    }
    host == "huggingface.co"
        || host.ends_with(".huggingface.co")
        || host == "hf.co"
        || host.ends_with(".hf.co")
}

pub(crate) fn build_hf_client() -> Result<reqwest::Client> {
    reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::custom(|attempt| {
            if attempt.previous().len() >= 10 {
                return attempt.error("too many Hugging Face redirects");
            }
            if is_allowed_hf_redirect_url(attempt.url()) {
                attempt.follow()
            } else {
                let msg = format!(
                    "blocked Hugging Face redirect to disallowed target {}://{}",
                    attempt.url().scheme(),
                    attempt.url().host_str().unwrap_or("<unknown>")
                );
                attempt.error(msg)
            }
        }))
        .build()
        .context("building Hugging Face HTTP client")
}

fn hf_url(base: &str, repo_id: &str, rel_path: &str) -> String {
    format!(
        "{}/{}/resolve/main/{}",
        base.trim_end_matches('/'),
        repo_id.trim_matches('/'),
        rel_path
    )
}

async fn download_if_missing(
    client: Option<&reqwest::Client>,
    base_url: &str,
    repo_id: &str,
    rel_path: &str,
    cache_dir: &Path,
    optional: bool,
) -> Result<bool> {
    validate_repo_id(repo_id)?;
    if !is_allowed_artifact_rel_path(rel_path) {
        bail!("refusing unsafe Hugging Face artifact path '{rel_path}'");
    }
    let target = cache_dir.join(rel_path);
    if tokio::fs::try_exists(&target)
        .await
        .with_context(|| format!("checking {}", target.display()))?
    {
        return Ok(true);
    }

    let Some(client) = client else {
        if optional
            && rel_path == "model.safetensors.index.json"
            && tokio::fs::try_exists(cache_dir.join("model.safetensors"))
                .await
                .unwrap_or(false)
        {
            return Ok(false);
        }
        bail!(
            "--air-gapped mode blocks outbound Hugging Face HTTP download for '{repo_id}/{rel_path}'; pre-populate --hf-cache-dir or pass --candle-model"
        );
    };

    let url = hf_url(base_url, repo_id, rel_path);
    let response = client
        .get(&url)
        .send()
        .await
        .with_context(|| format!("requesting {url}"))?;

    if response.status() == reqwest::StatusCode::NOT_FOUND && optional {
        return Ok(false);
    }

    if !response.status().is_success() {
        bail!("{} returned HTTP {}", url, response.status());
    }

    let bytes = response
        .bytes()
        .await
        .with_context(|| format!("reading response body for {url}"))?;

    write_atomic(&target, &bytes).await?;
    Ok(true)
}

async fn write_atomic(path: &Path, bytes: &[u8]) -> Result<()> {
    let path = path.to_path_buf();
    let data = bytes.to_vec();
    tokio::task::spawn_blocking(move || {
        let parent = path
            .parent()
            .ok_or_else(|| anyhow!("no parent directory for {}", path.display()))?;
        std::fs::create_dir_all(parent)
            .with_context(|| format!("creating {}", parent.display()))?;
        let part = path.with_extension("part");
        std::fs::write(&part, data).with_context(|| format!("writing {}", part.display()))?;
        std::fs::rename(&part, &path)
            .with_context(|| format!("renaming {} -> {}", part.display(), path.display()))?;
        Ok::<(), anyhow::Error>(())
    })
    .await
    .context("atomic cache write task panicked")?
}

#[cfg(test)]
#[path = "hf_fetch_tests.rs"]
mod tests;
