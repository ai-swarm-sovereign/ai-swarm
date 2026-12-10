import type { PeerDetail, SwarmStatus } from "../shared/types.js";
import type { ParsedPrometheus } from "./kpi-grid.js";

export interface TelemetryHistoryPoint {
  at: number;
  totalVerified: number;
  tokPerSec: number;
  kvSessions: number;
  rttByPeer: Record<string, number>;
}

const PALETTE = ["#4493f8", "#a371f7", "#39c5cf", "#3fb950", "#d29922", "#f85149", "#ff9bce", "#8ddb8c"];

function shortPeer(peerId: string): string {
  return (peerId || "unknown").slice(0, 8);
}

function colorForPeer(peerId: string): string {
  let hash = 0;
  for (let i = 0; i < peerId.length; i++) hash = ((hash << 5) - hash + peerId.charCodeAt(i)) | 0;
  return PALETTE[Math.abs(hash) % PALETTE.length] ?? "#06b6d4";
}

function badge(kind: "ok" | "warn" | "bad", label: string): string {
  return `<span class="dash-badge ${kind}">${label}</span>`;
}

function drawLineChart(
  svg: SVGElement,
  seriesByName: Record<string, Array<{ y: number }>>,
  options: { colors?: Record<string, string>; minY?: number },
): void {
  const width = 800;
  const height = 190;
  const padL = 42;
  const padR = 10;
  const padT = 8;
  const padB = 20;
  const innerW = width - padL - padR;
  const innerH = height - padT - padB;
  const allValues: number[] = [];
  for (const series of Object.values(seriesByName)) {
    for (const point of series) allValues.push(point.y);
  }
  const maxY = Math.max(options.minY ?? 0, ...allValues, 1);
  const minY = Math.min(0, ...allValues, options.minY ?? 0);
  const spanY = Math.max(1e-6, maxY - minY);
  const grid: string[] = [];
  for (let i = 0; i <= 4; i++) {
    const y = padT + (innerH * i) / 4;
    const value = maxY - ((maxY - minY) * i) / 4;
    grid.push(`<line x1="${padL}" y1="${y}" x2="${width - padR}" y2="${y}" stroke="#1e293b" stroke-width="1" />`);
    grid.push(`<text x="4" y="${y + 4}" fill="#94a3b8" font-size="10" font-family="var(--mono)">${value.toFixed(2)}</text>`);
  }
  const lines: string[] = [];
  const xScale = (idx: number, len: number): number => padL + (len <= 1 ? 0 : (idx / (len - 1)) * innerW);
  const yScale = (value: number): number => padT + ((maxY - value) / spanY) * innerH;
  for (const [name, series] of Object.entries(seriesByName)) {
    if (!series.length) continue;
    const path = series.map((p, idx) => `${idx === 0 ? "M" : "L"}${xScale(idx, series.length)},${yScale(p.y)}`).join(" ");
    lines.push(`<path d="${path}" fill="none" stroke="${options.colors?.[name] ?? "#06b6d4"}" stroke-width="2" />`);
  }
  svg.innerHTML = `<rect x="0" y="0" width="${width}" height="${height}" fill="#0b0f14" />${grid.join("")}${lines.join("")}`;
}

export function updateRttChart(
  status: SwarmStatus,
  history: readonly TelemetryHistoryPoint[],
  hiddenRttPeers: Set<string>,
): void {
  const svg = document.getElementById("rtt-chart") as SVGElement | null;
  const legend = document.getElementById("rtt-legend");
  if (!svg || !legend) return;
  const peers = (status.peers || []).slice().sort((a, b) => (a.layer_range?.start || 0) - (b.layer_range?.start || 0));
  const colors: Record<string, string> = {};
  const seriesByPeer: Record<string, Array<{ y: number }>> = {};
  for (const peer of peers) {
    if (hiddenRttPeers.has(peer.peer_id)) continue;
    colors[peer.peer_id] = colorForPeer(peer.peer_id);
    seriesByPeer[peer.peer_id] = history.map((h) => ({
      y: Number.isFinite(Number(h.rttByPeer[peer.peer_id])) ? Number(h.rttByPeer[peer.peer_id]) : 0,
    }));
  }
  drawLineChart(svg, seriesByPeer, { colors, minY: 0 });
  legend.innerHTML = peers
    .map((peer) => {
      const color = colorForPeer(peer.peer_id);
      const cls = hiddenRttPeers.has(peer.peer_id) ? "legend-item off" : "legend-item";
      const label = `${shortPeer(peer.peer_id)} [${Number(peer.layer_range?.start || 0)}..${Number(peer.layer_range?.end || 0)}) ${
        Number.isFinite(Number(peer.rtt_ms)) && peer.rtt_ms !== null ? `${Number(peer.rtt_ms).toFixed(2)}ms` : "n/a"
      }`;
      return `<button class="${cls}" data-peer="${peer.peer_id}" type="button"><span class="legend-dot" style="background:${color}"></span>${label}</button>`;
    })
    .join("");
  for (const btn of Array.from(legend.querySelectorAll<HTMLButtonElement>("button[data-peer]"))) {
    btn.addEventListener("click", () => {
      const peer = btn.getAttribute("data-peer");
      if (!peer) return;
      if (hiddenRttPeers.has(peer)) hiddenRttPeers.delete(peer);
      else hiddenRttPeers.add(peer);
      updateRttChart(status, history, hiddenRttPeers);
    });
  }
}

export function updateThroughputChart(history: readonly TelemetryHistoryPoint[]): void {
  const svg = document.getElementById("throughput-chart") as SVGElement | null;
  const legend = document.getElementById("throughput-legend");
  if (!svg || !legend) return;
  drawLineChart(
    svg,
    {
      throughput: history.map((h) => ({ y: Number(h.tokPerSec || 0) })),
      kv: history.map((h) => ({ y: Number(h.kvSessions || 0) })),
    },
    { colors: { throughput: "#10b981", kv: "#06b6d4" }, minY: 0 },
  );
  const latest = history[history.length - 1] ?? { tokPerSec: 0, kvSessions: 0 };
  legend.innerHTML = `<span class="legend-item"><span class="legend-dot" style="background:#10b981"></span>throughput ${Number(latest.tokPerSec || 0).toFixed(2)} tok/s</span><span class="legend-item"><span class="legend-dot" style="background:#06b6d4"></span>kv sessions ${Number(latest.kvSessions || 0).toFixed(0)}</span>`;
}

function labelsToText(labels: Record<string, string>, peerMap: Map<string, PeerDetail>): string {
  const parts: string[] = [];
  for (const [k, v] of Object.entries(labels || {})) {
    if (k === "peer_id") {
      const peer = peerMap.get(v);
      if (peer) {
        parts.push(`${k}=${shortPeer(v)} [${Number(peer.layer_range?.start || 0)}..${Number(peer.layer_range?.end || 0)})`);
        continue;
      }
      parts.push(`${k}=${shortPeer(v)}`);
      continue;
    }
    parts.push(`${k}=${v}`);
  }
  return parts.join(", ");
}

function metricStatus(name: string, value: number): string {
  if (name === "harmony_failovers_total") {
    return value === 0 ? badge("ok", "0 failovers") : value <= 2 ? badge("warn", "recovering") : badge("bad", "frequent");
  }
  if (name === "harmony_peer_rtt_ms") {
    return value < 5 ? badge("ok", "low RTT") : value <= 50 ? badge("warn", "medium RTT") : badge("bad", "high RTT");
  }
  if (name === "harmony_active_peers") return value > 0 ? badge("ok", "online") : badge("bad", "no peers");
  if (name === "harmony_tokens_per_second") return value > 0 ? badge("ok", "decoding") : badge("warn", "idle");
  return badge("ok", "ok");
}

export function renderMetricsTable(
  metricsBodyEl: HTMLElement,
  metrics: ParsedPrometheus,
  peerMap: Map<string, PeerDetail>,
): void {
  const rows = metrics.samples
    .map((sample) => {
      const help = metrics.help[sample.name] ?? "";
      const type = metrics.type[sample.name] ?? "";
      const labels = labelsToText(sample.labels, peerMap);
      return `
      <tr>
        <td>${sample.name}</td>
        <td>${labels || "-"}</td>
        <td>${Number(sample.value).toLocaleString(undefined, { maximumFractionDigits: 6 })}</td>
        <td>${type || "-"}</td>
        <td>${help || "-"}</td>
        <td>${metricStatus(sample.name, Number(sample.value))}</td>
      </tr>
    `;
    })
    .join("");
  metricsBodyEl.innerHTML = rows || `<tr><td colspan="6">No metrics samples found</td></tr>`;
}

