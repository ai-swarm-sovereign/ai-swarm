import type { DeepResearchEvent, RagChunkItem } from "../shared/types.js";
import { escapeHtml } from "./message-list.js";

export const EXTRACTED_DOCUMENT_INSTRUCTION =
  "The following excerpts were automatically extracted from the user's uploaded document(s). Use these excerpts directly to answer the user's question—do not say you cannot open files or view attachments.";

function cleanSourceFilename(sourceId: string): string {
  const trimmed = String(sourceId || "").trim();
  if (!trimmed) return "document";
  const base = trimmed.split("#")[0]?.trim();
  return base || "document";
}

export function formatRagSystemContextMessage(chunks: readonly RagChunkItem[]): string {
  const excerpts: string[] = [];
  let alias = 1;
  for (const chunk of chunks) {
    const rawText = String(chunk.text || "").trim();
    if (!rawText) continue;
    const filename = cleanSourceFilename(chunk.source_id);
    if (rawText.startsWith("[doc:")) {
      excerpts.push(`[${alias}] ${rawText}`);
    } else {
      excerpts.push(`[${alias}] (${filename})\n${rawText}`);
    }
    alias += 1;
  }
  if (excerpts.length === 0) return "";
  return `${EXTRACTED_DOCUMENT_INSTRUCTION}\n\n${excerpts.join("\n\n")}`;
}

export function renderRagDisclosure(
  timelineHost: HTMLElement,
  chunks: readonly RagChunkItem[],
  queriedPeers: number,
  label = "Retrieved",
): void {
  if (!Array.isArray(chunks) || chunks.length === 0) {
    timelineHost.innerHTML = "";
    return;
  }
  const items = chunks
    .map(
      (c) =>
        `<li><strong>${escapeHtml(c.source_id)}</strong> (peer=${escapeHtml(String(c.peer_id || "").slice(0, 8))}, score=${Number(c.score || 0).toFixed(3)}, hamming=${c.hamming_distance ?? 0})</li>`,
    )
    .join("");
  timelineHost.innerHTML = `<details class="timeline"><summary>${escapeHtml(label)} ${chunks.length} federated chunk(s) across ${queriedPeers ?? 1} peer(s)</summary><ul class="timeline-list">${items}</ul></details>`;
}

export function createResearchTimeline(timelineHost: HTMLElement): HTMLUListElement | null {
  timelineHost.innerHTML =
    `<details class="timeline" open><summary>Starlark Recursive Planner Timeline</summary><ul class="timeline-list"></ul></details>`;
  return timelineHost.querySelector<HTMLUListElement>(".timeline-list");
}

export function appendResearchEvent(
  listEl: HTMLUListElement | null,
  ev: DeepResearchEvent,
  emptyLabel: string,
): void {
  if (!listEl) return;
  const li = document.createElement("li");
  if (ev.type === "progress") {
    li.textContent = ev.message || `${emptyLabel} — running parametric synthesis`;
  } else if (ev.type === "iteration_start") {
    const count = ev.sub_queries_planned;
    const noun = count === 1 ? "sub-query" : "sub-queries";
    li.textContent = `Iteration ${ev.iteration + 1}/${ev.max_iterations}: planned ${count} ${noun} (${ev.plan_ticks} ticks)`;
  } else if (ev.type === "sub_query_dispatched") {
    li.textContent = `Dispatched #${ev.sub_query_id}: "${ev.question}"`;
  } else if (ev.type === "sub_query_completed") {
    const target = String(ev.served_by).slice(0, 8);
    const prefill = Number(ev.prefill_ms ?? 0).toFixed(1);
    const decode = Number(ev.decode_ms ?? ev.latency_ms ?? 0).toFixed(1);
    li.textContent = `Completed #${ev.sub_query_id} via ${target} (prefill: ${prefill} ms, decode: ${ev.tokens_used} tok in ${decode} ms)`;
  } else {
    return;
  }
  listEl.appendChild(li);
}
