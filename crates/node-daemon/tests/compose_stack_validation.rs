//! Phase 1 Docker Compose quickstart & observability artifact verification.

use std::fs;
use std::path::{Path, PathBuf};

fn workspace_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .and_then(Path::parent)
        .expect("workspace root")
        .to_path_buf()
}

fn must_read(path: &Path) -> String {
    assert!(
        path.is_file(),
        "expected compose stack file to exist: {}",
        path.display()
    );
    fs::read_to_string(path).unwrap_or_else(|e| panic!("failed reading {}: {e}", path.display()))
}

#[test]
fn test_docker_compose_stack_and_observability_files() {
    let root = workspace_root();

    let compose = must_read(&root.join("docker-compose.yml"));
    for required in [
        "worker-1:",
        "worker-2:",
        "gateway:",
        "prometheus:",
        "grafana:",
        "0-14",
        "14-28",
        "7777",
        "7778",
        "7779",
        "8000",
        "HARMONY_CLUSTER_SECRET",
        "HARMONY_API_KEY",
        "--audit-log-path",
        "/models:ro",
        "healthcheck:",
        "deploy/grafana/prometheus.yml",
        "deploy/grafana/harmony-dashboard.json",
    ] {
        assert!(
            compose.contains(required),
            "docker-compose.yml missing required token `{required}`"
        );
    }
    assert!(
        !compose.contains("dev-swarm-cluster-secret")
            && !compose.contains("harmony-dev-cluster-secret"),
        "docker-compose.yml must not contain a hardcoded default cluster secret"
    );
    assert!(
        compose.contains("HARMONY_CLUSTER_SECRET:?"),
        "docker-compose.yml must require HARMONY_CLUSTER_SECRET to be set explicitly"
    );

    let gpu_compose = must_read(&root.join("deploy/compose/docker-compose.gpu.yml"));
    assert!(
        gpu_compose.contains("driver: nvidia") && gpu_compose.contains("devices:"),
        "GPU override must configure NVIDIA Container Toolkit device reservations"
    );

    let env_example = must_read(&root.join(".env.example"));
    for var in [
        "MODEL_DIR",
        "HARMONY_CLUSTER_SECRET",
        "HARMONY_API_KEY",
        "RAYON_NUM_THREADS",
        "WORKER_1_LAYERS",
        "WORKER_2_LAYERS",
    ] {
        assert!(
            env_example.contains(var),
            ".env.example must document `{var}`"
        );
    }

    assert!(
        !root.join("deploy/compose/prometheus.yml").exists(),
        "duplicate deploy/compose/prometheus.yml must be removed"
    );
    assert!(
        !root
            .join("deploy/compose/grafana/dashboards/harmony-dashboard.json")
            .exists(),
        "duplicate deploy/compose/grafana/dashboards/harmony-dashboard.json must be removed"
    );

    let prom = must_read(&root.join("deploy/grafana/prometheus.yml"));
    assert!(
        prom.contains("2s") && prom.contains("gateway:8000") && prom.contains("/metrics"),
        "deploy/grafana/prometheus.yml must scrape gateway:8000/metrics every 2s"
    );

    let ds = must_read(&root.join("deploy/grafana/provisioning/datasources/prometheus.yml"));
    assert!(
        ds.contains("http://prometheus:9090"),
        "Grafana datasource must target http://prometheus:9090"
    );

    let dash_prov = must_read(&root.join("deploy/grafana/provisioning/dashboards/dashboards.yml"));
    assert!(dash_prov.contains("/var/lib/grafana/dashboards"));

    let dash_json = must_read(&root.join("deploy/grafana/harmony-dashboard.json"));
    assert!(
        dash_json.contains("harmony_active_peers")
            && dash_json.contains("harmony_verified_tokens_total")
            && dash_json.contains("harmony_stage_forward_steps_total")
            && dash_json.contains("harmony_rag_indexed_documents"),
        "Grafana dashboard JSON must expose Harmony Sovereign Prometheus panels"
    );

    let smoke_sh = must_read(&root.join("deploy/compose/smoke_test.sh"));
    let smoke_ps1 = must_read(&root.join("deploy/compose/smoke_test.ps1"));
    for (name, script) in [("smoke_test.sh", &smoke_sh), ("smoke_test.ps1", &smoke_ps1)] {
        assert!(
            script.contains("/v1/swarm/status")
                && script.contains("total_layers")
                && script.contains("/metrics")
                && script.contains("work_receipts.jsonl"),
            "{name} must validate /v1/swarm/status, total_layers coverage, /metrics, and work_receipts.jsonl"
        );
    }
}
