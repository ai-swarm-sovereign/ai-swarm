import { beforeEach, describe, expect, it, vi } from "vitest";
import { ExponentialBackoffPoller } from "../src/shared/api-client.js";
import type { PeerDetail, SwarmStatus } from "../src/shared/types.js";
import {
  computeCoverage,
  groupPeersByMachine,
  renderPipelineTopology,
  resolveWirePrecision,
} from "../src/dashboard/pipeline-topology.js";

function mountDashboardTopologyDom(): void {
  document.body.className = "dashboard-page dashboard-body";
  document.body.innerHTML = `
    <span class="dash-badge ok" id="connection-badge">Live</span>
    <div id="pipeline-meta"></div>
    <div id="pipeline-coverage"></div>
    <div id="pipeline-gaps"></div>
    <svg id="pipeline-svg"></svg>
    <div id="pipeline-machines"></div>
    <div id="node-inspector"></div>
  `;
}

function makePeer(overrides: Partial<PeerDetail>): PeerDetail {
  return {
    peer_id: "peer-default",
    listen_addr: "10.0.0.10:7777",
    host_ip: "10.0.0.10",
    role: "ComputeWorker",
    health_status: "HEALTHY",
    layer_range: { start: 0, end: 14 },
    rtt_ms: 1.5,
    forward_steps: 10,
    forwarded_tokens: 100,
    verified_tokens: 100,
    active_sessions: 1,
    queue_depth: 0,
    cpu_load_pct: 25,
    ram_used_mb: 1024,
    kv_quant_mode: "turboquant",
    kv_compression_ratio: 4.8,
    kv_saved_bytes: 32768,
    audit_rate: 0.05,
    rag_documents: 0,
    rag_chunks: 0,
    layer_count: 14,
    execution_mode: "TensorSlice",
    token_input: false,
    quantization_capable: true,
    available_ram_mb: 16384,
    available_vram_mb: 0,
    compute_score: 80,
    uptime_pct: 100,
    answers_subqueries: false,
    vocab_fingerprint: 1,
    total_layers: 28,
    advertised_models: ["qwen2.5"],
    specialization: "Balanced",
    advertised_adapters: [],
    ...overrides,
  };
}

describe("Dashboard Topology & ExponentialBackoffPoller (Phase 8 Red->Green)", () => {
  beforeEach(() => {
    mountDashboardTopologyDom();
    vi.restoreAllMocks();
  });

  it("groups peers by machine, colors FP16/INT8/INT4 edges, animates SVG pulse, and updates inspector on click", () => {
    const p0 = makePeer({
      peer_id: "stage0-lan-fp16",
      listen_addr: "10.0.0.10:7777",
      host_ip: "10.0.0.10",
      layer_range: { start: 0, end: 14 },
      rtt_ms: 1.4,
      token_input: true,
      quantization_capable: false,
      available_vram_mb: 8192,
      specialization: "PrefillHeavy",
      advertised_adapters: ["sql-lora"],
    });
    const p1 = makePeer({
      peer_id: "stage1-wan-int4",
      listen_addr: "10.0.0.20:7777",
      host_ip: "10.0.0.20",
      health_status: "DEGRADED",
      layer_range: { start: 14, end: 28 },
      rtt_ms: 32.0,
      rag_documents: 2,
      rag_chunks: 6,
      specialization: "DecodeHeavy",
    });
    const p2 = makePeer({
      peer_id: "stage0-lan-standby",
      listen_addr: "10.0.0.10:7778",
      host_ip: "10.0.0.10",
      role: "Hybrid",
      layer_range: { start: 0, end: 14 },
      rtt_ms: 1.8,
      available_ram_mb: 8192,
    });
    const status: SwarmStatus = {
      peer_id: "gw-peer-0001",
      known_peers: 3,
      mesh_peers: 3,
      model_count: 1,
      total_layers: 28,
      models: ["qwen2.5"],
      verified_tokens_total: 120,
      requests_total: 4,
      failovers_total: 0,
      active_kv_sessions: 1,
      tokens_per_second: 24.5,
      kv_quant_mode: "turboquant",
      kv_compression_ratio: 4.82,
      kv_saved_bytes: 65536,
      cache_hit: "none",
      cache_hits_total: { exact: 0, semantic: 0, none: 4 },
      early_exit_layer: null,
      early_exits_total: 0,
      active_adapter: null,
      available_adapters: [],
      rag_route_peers: [],
      rag_silos: 1,
      indexed_documents: 2,
      indexed_chunks: 6,
      rag_route_top_peers: 3,
      rag_max_context_tokens: 1500,
      cluster_auth_enabled: true,
      api_auth_enabled: true,
      allowed_peers_count: 3,
      audit_rate: 0.05,
      queue_tier: "contributor",
      status_generated_unix_ms: 1730000000000,
      layer_coverage: { covered_layers: 28, coverage_ratio: 1 },
      stages: [
        { stage_index: 0, peer_id: p0.peer_id, layer_range: p0.layer_range, status: "HEALTHY", rtt_ms: p0.rtt_ms, forward_steps: 12 },
        { stage_index: 1, peer_id: p1.peer_id, layer_range: p1.layer_range, status: "DEGRADED", rtt_ms: p1.rtt_ms, forward_steps: 12 },
      ],
      local_model: null,
      peers: [p0, p1, p2],
    };

    const groups = groupPeersByMachine(status.peers);
    expect(groups).toHaveLength(2);
    expect(groups[0]?.hostIp).toBe("10.0.0.10");
    expect(groups[0]?.peers).toHaveLength(2);
    expect(groups[0]?.totalRamMb).toBe(24576);
    expect(groups[0]?.totalVramMb).toBe(8192);

    expect(resolveWirePrecision(p0).precision).toBe("FP16");
    expect(resolveWirePrecision(p1).precision).toBe("INT4");
    expect(resolveWirePrecision(p2).precision).toBe("INT8");

    let selected: string | null = null;
    const coverage = computeCoverage(status);
    renderPipelineTopology(status, coverage, {
      peerCounters: new Map(),
      prevForwards: new Map(),
      selectedPeerId: selected,
      onSelect: (pid) => {
        selected = pid;
      },
    });

    const svgHtml = (document.getElementById("pipeline-svg") as HTMLElement).innerHTML;
    expect(svgHtml).toContain("animateMotion");
    expect(svgHtml).toContain("FP16");
    expect(svgHtml).toContain("INT4");

    (document.querySelector('[data-peer-id="stage1-wan-int4"].stage') as HTMLElement).click();
    expect(selected).toBe("stage1-wan-int4");
    expect((document.getElementById("node-inspector") as HTMLElement).textContent).toContain("stage1-wan-int4");
  });

  it("transitions Live -> Reconnecting with exponential backoff and never surfaces raw Failed to fetch", async () => {
    const badge = document.getElementById("connection-badge") as HTMLElement;
    let calls = 0;
    const poller = new ExponentialBackoffPoller(
      async () => {
        calls += 1;
        if (calls <= 2) {
          throw new TypeError("Failed to fetch");
        }
      },
      (live, detail) => {
        badge.className = live ? "dash-badge ok" : "dash-badge warn";
        badge.textContent = live ? "Live" : detail ? `Reconnecting (${detail})` : "Reconnecting";
      },
      undefined,
      1500,
      15000,
    );

    await poller.runOnce();
    expect(badge.textContent).toBe("Reconnecting (retry #1)");
    expect(poller.nextDelayMs()).toBe(1500);
    await poller.runOnce();
    expect(badge.textContent).toBe("Reconnecting (retry #2)");
    expect(poller.nextDelayMs()).toBe(3000);
    await poller.runOnce();
    expect(badge.textContent).toBe("Live");
    expect(poller.nextDelayMs()).toBe(1500);
    expect(document.body.textContent ?? "").not.toContain("Failed to fetch");
    poller.pause();
  });
});