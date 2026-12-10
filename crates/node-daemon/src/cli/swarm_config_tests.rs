use super::*;
use crate::cli::{CliArgs, NodeMode};
use clap::Parser;
use std::net::{IpAddr, Ipv4Addr, UdpSocket};
use std::path::PathBuf;
use std::time::{SystemTime, UNIX_EPOCH};

fn temp_test_dir(tag: &str) -> PathBuf {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let dir = std::env::temp_dir().join(format!(
        "harmony_cfg_{tag}_{}_{}",
        std::process::id(),
        nanos
    ));
    let _ = std::fs::create_dir_all(&dir);
    dir
}

#[test]
fn swarm_uri_round_trips_and_rejects_malformed_inputs() {
    let peer_id = "a".repeat(64);
    let uri = SwarmJoinUri {
        peer_id: peer_id.clone(),
        host: "192.168.1.42".to_string(),
        port: 7777,
        token: "deadbeef01234567".to_string(),
    };
    let encoded = uri.format_swarm_uri();
    assert_eq!(
        encoded,
        format!("swarm://{peer_id}@192.168.1.42:7777?token=deadbeef01234567")
    );
    let decoded = parse_swarm_uri(&encoded).unwrap();
    assert_eq!(decoded, uri);
    assert_eq!(
        decoded.to_bootstrap_peer(),
        format!("{peer_id}@192.168.1.42:7777")
    );

    for bad in [
        "",
        "http://abc@127.0.0.1:7777?token=123",
        "swarm://127.0.0.1:7777?token=123",
        &format!("swarm://{peer_id}@127.0.0.1?token=123"),
        &format!("swarm://{peer_id}@127.0.0.1:7777"),
        &format!("swarm://{peer_id}@127.0.0.1:7777?token="),
        "swarm://shortpeer@127.0.0.1:7777?token=123",
    ] {
        assert!(parse_swarm_uri(bad).is_err(), "expected err for {bad}");
    }
}

#[test]
fn select_lan_ip_falls_back_to_loopback_when_offline_or_unspecified() {
    assert_eq!(
        select_lan_ip(Some(IpAddr::V4(Ipv4Addr::new(192, 168, 1, 55)))),
        IpAddr::V4(Ipv4Addr::new(192, 168, 1, 55))
    );
    assert_eq!(
        select_lan_ip(Some(IpAddr::V4(Ipv4Addr::UNSPECIFIED))),
        IpAddr::V4(Ipv4Addr::LOCALHOST)
    );
    assert_eq!(select_lan_ip(None), IpAddr::V4(Ipv4Addr::LOCALHOST));
}

#[test]
fn probe_available_udp_port_increments_past_bound_port() {
    let sock = UdpSocket::bind("127.0.0.1:0").unwrap();
    let busy_port = sock.local_addr().unwrap().port();
    let picked = probe_available_udp_port(IpAddr::V4(Ipv4Addr::LOCALHOST), busy_port, 16).unwrap();
    assert!(
        picked > busy_port,
        "expected port > {busy_port}, got {picked}"
    );
    drop(sock);
}

#[test]
fn ensure_cluster_secret_and_port_identity_persist_deterministically() {
    let dir = temp_test_dir("secret_id");

    let (secret_path, secret1) = ensure_cluster_secret(&dir).unwrap();
    assert_eq!(secret_path, dir.join("cluster.secret"));
    assert_eq!(secret1.len(), 64);
    let (_, secret2) = ensure_cluster_secret(&dir).unwrap();
    assert_eq!(secret1, secret2);

    let (id_path_7777, peer_7777) = resolve_identity_for_port(&dir, 7777).unwrap();
    assert_eq!(id_path_7777, dir.join("identity.key"));
    assert_eq!(peer_7777.len(), 64);

    let (id_path_7778, peer_7778) = resolve_identity_for_port(&dir, 7778).unwrap();
    assert_eq!(id_path_7778, dir.join("identity-7778.key"));
    assert_ne!(peer_7777, peer_7778);

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn saved_swarm_config_toml_round_trips_and_maps_all_runtime_flags() {
    let _env = crate::cli::tests::EnvGuard::acquire();
    let dir = temp_test_dir("toml_cfg");
    let model_dir = dir.join("qwen-local");
    std::fs::create_dir_all(&model_dir).unwrap();
    let tok_path = model_dir.join("tokenizer.json");
    std::fs::write(&tok_path, "{}").unwrap();

    let saved = SavedSwarmConfig {
        schema_version: 1,
        role: SwarmRole::GatewayWorker,
        listen_addr: "0.0.0.0:7778".to_string(),
        http_listen_addr: "127.0.0.1:8787".to_string(),
        identity_file: dir.join("identity-7778.key"),
        cluster_secret_file: dir.join("cluster.secret"),
        bootstrap_peers: vec![format!("{}@192.168.1.10:7777", "b".repeat(64))],
        model_source: ModelSourceConfig::Local {
            candle_model: model_dir.clone(),
            tokenizer_path: tok_path.clone(),
        },
        layers: "14-28".to_string(),
        resource_preset: WizardResourcePreset::Balanced,
        contribute_ram_gb: 8.5,
        contribute_vram_gb: 6.0,
        updated_at_unix_ms: 1_700_000_000_000,
    };

    let toml_path = save_swarm_config(&dir, &saved).unwrap();
    assert_eq!(toml_path, dir.join("config.toml"));
    let loaded = load_swarm_config(&dir).unwrap().unwrap();
    assert_eq!(loaded, saved);

    let base_args = CliArgs::try_parse_from(["harmony"]).unwrap();
    let runtime = build_runtime_config(&loaded, &base_args).unwrap();
    assert_eq!(runtime.mode, NodeMode::Hybrid);
    assert!(runtime.serve_http);
    assert_eq!(runtime.http_listen_addr, "127.0.0.1:8787");
    assert_eq!(runtime.listen_addr, "0.0.0.0:7778");
    assert!(
        !runtime.lan_discovery,
        "port 7778 disables UDP 7778 LAN beacon to avoid self-collision"
    );
    assert_eq!(
        runtime.identity_file.as_deref(),
        Some(saved.identity_file.as_path())
    );
    assert_eq!(
        runtime.cluster_secret_file.as_deref(),
        Some(saved.cluster_secret_file.as_path())
    );
    assert_eq!(runtime.bootstrap_peers, saved.bootstrap_peers);
    assert_eq!(runtime.candle_model.as_deref(), Some(model_dir.as_path()));
    assert_eq!(runtime.tokenizer_path.as_deref(), Some(tok_path.as_path()));
    assert_eq!(runtime.layers, Some((14, 28)));
    assert!(!runtime.auto_assign_layers);
    assert_eq!(runtime.contribute_ram_gb, Some(8.5));
    assert_eq!(runtime.contribute_vram_gb, Some(6.0));

    let _ = std::fs::remove_dir_all(&dir);
}
