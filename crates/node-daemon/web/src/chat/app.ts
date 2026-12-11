import {
  ApiError,
  apiChatStream,
  apiDeepResearchStream,
  apiGetModels,
  apiGetStatus,
  apiRagQuery,
  getAuthToken,
  mustGetElementById,
  readSse,
} from "../shared/api-client.js";
import type {
  ChatCompletionStreamEvent,
  ChatMessage,
  DeepResearchEvent,
  QueryMode,
  SwarmStatus,
  TelemetryMeta,
} from "../shared/types.js";
import { ChatAuthBannerController } from "./auth-banner.js";
import { ContextDrawerController } from "./context-drawer.js";
import {
  buildCompactedMessages,
  createAssistantCard,
  createUserMessage,
  estimateTokens,
  renderMarkdown,
  renderStreamingMarkdown,
  renderTelemetryStrip,
  renderThinkingLoader,
  scrollToBottom,
  updateThinkingPhase,
} from "./message-list.js";
import {
  appendResearchEvent,
  createResearchTimeline,
  formatRagSystemContextMessage,
  renderRagDisclosure,
} from "./research-timeline.js";
import { StreamTextSmoother } from "./stream-smoother.js";

const STORAGE_KEY = document.body.dataset.storageKey ?? "harmony.console.state.v2";
const EMPTY_RAG_LABEL = document.body.dataset.emptyRagLabel ?? "0 matching knowledge chunks";

const messagesEl = mustGetElementById("messages");
const form = mustGetElementById<HTMLFormElement>("chat-form");
const promptEl = mustGetElementById<HTMLTextAreaElement>("prompt");
const sendBtn = mustGetElementById<HTMLButtonElement>("send");
const stopBtn = mustGetElementById<HTMLButtonElement>("stop-btn");
const modelEl = mustGetElementById("model");
const peersEl = mustGetElementById("peers");
const layersEl = mustGetElementById("layers");
const kvBadgeEl = mustGetElementById("kv-badge");
const modeHintEl = mustGetElementById("mode-hint");
const modeBtns = Array.from(document.querySelectorAll<HTMLButtonElement>(".mode-btn"));
const newChatBtn = mustGetElementById<HTMLButtonElement>("new-chat-btn");
const attachContextBtn = mustGetElementById<HTMLButtonElement>("attach-context-btn");
const contextBudgetPill = mustGetElementById("context-budget-pill");
const compactionPill = mustGetElementById("compaction-pill");

let model = "swarm-auto";
let mode: QueryMode = "chat";
let history: ChatMessage[] = [];
let compactedSummary = "";
let ragMaxContextTokens = 1500;
let activeController: AbortController | null = null;
let activeSmoother: StreamTextSmoother | null = null;
let statusCache: Pick<SwarmStatus, "kv_quant_mode" | "kv_compression_ratio"> = {
  kv_quant_mode: "auto",
  kv_compression_ratio: 1.0,
};

const MODE_HINTS: Record<QueryMode, string> = {
  chat: "Streaming speculative chat via /v1/chat/completions",
  rag: "TurboQuant-reranked Federated RAG grounding via /v1/rag/query",
  research: "Starlark recursive sub-query planner via /v1/research/deep",
};

function updateContextBudgetPill(): void {
  const historyTokens = history.reduce((sum, m) => sum + estimateTokens(m.content), 0);
  const summaryTokens = estimateTokens(compactedSummary);
  const docTokens = contextDrawer.getTotalTokens();
  const draftTokens = estimateTokens(promptEl.value);
  const total = historyTokens + summaryTokens + docTokens + draftTokens;
  contextBudgetPill.textContent = `~${total} / ${ragMaxContextTokens} tok · ${contextDrawer.getDedupCount()} deduplicated`;
}

const chatAuth = new ChatAuthBannerController({
  onAuthenticated: () => {
    void refreshMeta();
    void contextDrawer.refreshDocuments(true);
  },
});

// Instantiate ContextDrawerController synchronously BEFORE restoreState() or submit handlers bind.
const contextDrawer = new ContextDrawerController({
  onDocumentsChanged: updateContextBudgetPill,
  onLayoutChange: () => scrollToBottom(messagesEl),
  onUnauthorized: (msg) => chatAuth.handleUnauthorized(msg),
});

function persistState(): void {
  try {
    localStorage.setItem(STORAGE_KEY, JSON.stringify({ version: 2, mode, history, compactedSummary }));
  } catch {
    // Ignore storage quota / disabled localStorage
  }
}

function updateCompactionPill(compactedTurns: number): void {
  if (compactedSummary && compactedSummary.trim().length > 0) {
    compactionPill.hidden = false;
    compactionPill.textContent =
      compactedTurns > 0 ? `Compacted ${compactedTurns} earlier turn(s)` : "Context compacted";
  } else {
    compactionPill.hidden = true;
    compactionPill.textContent = "";
  }
}

function setMode(nextMode: string): void {
  mode = nextMode === "rag" || nextMode === "research" ? nextMode : "chat";
  modeBtns.forEach((b) => b.classList.toggle("active", b.dataset.mode === mode));
  modeHintEl.textContent = MODE_HINTS[mode];
  contextDrawer.syncVisibility(mode);
  persistState();
}

modeBtns.forEach((btn) => btn.addEventListener("click", () => setMode(btn.dataset.mode ?? "chat")));

messagesEl.addEventListener("click", (e) => {
  const btn = (e.target as HTMLElement | null)?.closest<HTMLElement>(".copy-btn");
  if (!btn) return;
  void (async () => {
    try {
      await navigator.clipboard.writeText(decodeURIComponent(escape(atob(btn.dataset.code ?? ""))));
      btn.textContent = "Copied";
      setTimeout(() => {
        btn.textContent = "Copy";
      }, 1200);
    } catch {
      // Clipboard API unavailable in headless/non-HTTPS contexts
    }
  })();
});

function setGenerating(running: boolean): void {
  sendBtn.disabled = running;
  stopBtn.style.display = running ? "inline-block" : "none";
}

stopBtn.addEventListener("click", () => {
  activeSmoother?.flushAndStop();
  activeController?.abort();
});
attachContextBtn.addEventListener("click", () => contextDrawer.togglePinned(mode));
newChatBtn.addEventListener("click", () => {
  if (activeSmoother) {
    activeSmoother.flushAndStop();
    activeSmoother = null;
  }
  if (activeController) {
    activeController.abort();
    activeController = null;
  }
  history = [];
  compactedSummary = "";
  try {
    localStorage.removeItem(STORAGE_KEY);
  } catch {
    // Ignore
  }
  messagesEl.innerHTML = "";
  updateCompactionPill(0);
  updateContextBudgetPill();
  renderWelcomeCard();
  promptEl.focus();
});

promptEl.addEventListener("input", () => updateContextBudgetPill());
promptEl.addEventListener("keydown", (e) => {
  if (e.key === "Enter" && !e.shiftKey) {
    e.preventDefault();
    form.requestSubmit();
  }
});

async function refreshMeta(): Promise<void> {
  try {
    const [models, status] = await Promise.all([apiGetModels(), apiGetStatus()]);
    if (Array.isArray(models.data) && models.data.length > 0 && models.data[0]?.id) {
      model = models.data[0].id;
    }
    modelEl.textContent = `model: ${model}`;
    statusCache = status;
    peersEl.textContent = `peers: ${status.known_peers ?? "-"}`;
    layersEl.textContent = `layers: ${status.total_layers ?? "unknown"}`;
    ragMaxContextTokens = Number(status.rag_max_context_tokens) || 1500;
    const ratio = Number(status.kv_compression_ratio || 1.0);
    const qMode = status.kv_quant_mode || "auto";
    kvBadgeEl.textContent = `KV: ${qMode === "fp16" ? "FP16" : "TurboQuant"} (${ratio.toFixed(2)}x)`;
    if (status.api_auth_enabled && !getAuthToken()) {
      chatAuth.handleUnauthorized("Bearer token required", false);
    } else if (!status.api_auth_enabled) {
      chatAuth.confirmAuthNotRequired();
    }
    updateContextBudgetPill();
  } catch (err) {
    if (err instanceof ApiError && err.status === 401) {
      modelEl.textContent = "model: auth required";
      chatAuth.handleUnauthorized(err.message, false);
    } else {
      modelEl.textContent = "model: unavailable";
    }
  }
}

function isAbortError(err: unknown, signal?: AbortSignal): boolean {
  if (signal?.aborted) return true;
  return (
    typeof err === "object" &&
    err !== null &&
    "name" in err &&
    (err as { name?: unknown }).name === "AbortError"
  );
}

async function streamCompletion(
  card: ReturnType<typeof createAssistantCard>,
  messages: ChatMessage[],
  signal: AbortSignal,
  extraMeta: TelemetryMeta = {},
): Promise<string | null> {
  updateThinkingPhase(card.body, "Composing response...");
  const res = await apiChatStream(
    { model, stream: true, max_tokens: 512, repetition_penalty: 1.1, messages },
    signal,
  );
  if (!res.ok) {
    const err = (await res.json().catch(() => ({}))) as { error?: { message?: string } };
    const msg = err.error?.message ?? res.statusText;
    if (res.status === 401) {
      chatAuth.handleUnauthorized(msg, true);
    }
    card.body.innerHTML = renderMarkdown(`Error: ${msg}`);
    return null;
  }

  let telemetry: TelemetryMeta | null = null;
  const smoother = new StreamTextSmoother({
    onRelease: () => scrollToBottom(messagesEl),
    onRender: (visibleText, streaming) => {
      renderStreamingMarkdown(card.body, visibleText, streaming);
      messagesEl.scrollTop = messagesEl.scrollHeight;
    },
  });
  activeSmoother = smoother;

  try {
    await readSse<ChatCompletionStreamEvent>(res, (ev) => {
      if (ev.error) smoother.pushDelta(`\n\nError: ${ev.error.message ?? "stream error"}`);
      const delta = ev.choices?.[0]?.delta?.content;
      if (typeof delta === "string") smoother.pushDelta(delta);
      if (ev.swarm_telemetry) telemetry = ev.swarm_telemetry;
    });
  } catch (err) {
    const partial = smoother.flushAndStop();
    activeSmoother = null;
    if (isAbortError(err, signal) && partial.trim().length > 0) {
      renderTelemetryStrip(card.strip, { ...extraMeta, ...(telemetry ?? {}) }, statusCache);
      return partial;
    }
    throw err;
  }

  const fullText = smoother.finish();
  activeSmoother = null;
  renderTelemetryStrip(card.strip, { ...extraMeta, ...(telemetry ?? {}) }, statusCache);
  return fullText;
}

async function runChatOrRag(
  card: ReturnType<typeof createAssistantCard>,
  prompt: string,
  signal: AbortSignal,
  forceRag: boolean,
): Promise<void> {
  const attachedIds = contextDrawer.getAttachedDocumentIds();
  const useRag = forceRag || attachedIds.length > 0;
  let requestMessages: ChatMessage[];
  let extraMeta: TelemetryMeta = {};

  if (useRag) {
    updateThinkingPhase(card.body, "Retrieving context...");
    const body = await apiRagQuery({ query: prompt, top_k: 5, document_ids: attachedIds }, signal);
    const chunks = Array.isArray(body.chunks) ? body.chunks : [];
    const ragChunksLabel =
      chunks.length === 0
        ? EMPTY_RAG_LABEL
        : `${chunks.length} matching knowledge chunk${chunks.length === 1 ? "" : "s"}`;
    extraMeta = {
      rag_chunks_label: ragChunksLabel,
      ragRoutePeers: Array.isArray(body.rag_route_peers) ? body.rag_route_peers : [],
      ttft_ms: body.latency_ms,
      stage_hops: body.queried_peers,
      kv_quant_mode: body.kv_quant_mode,
      cacheHit: body.cache_hit ?? "none",
      queueTier: body.queue_tier ?? "consumer",
    };
    const compacted = buildCompactedMessages(history, ragMaxContextTokens, compactedSummary);
    compactedSummary = compacted.summary;
    updateCompactionPill(compacted.compactedTurns);
    if (chunks.length > 0) {
      renderRagDisclosure(card.timelineHost, chunks, body.queried_peers, "Attached/RAG");
      const systemContext = formatRagSystemContextMessage(chunks);
      requestMessages = systemContext
        ? [
            { role: "system", content: systemContext },
            ...compacted.messages,
            { role: "user", content: prompt },
          ]
        : [...compacted.messages, { role: "user", content: prompt }];
    } else {
      requestMessages = [...compacted.messages, { role: "user", content: prompt }];
    }
  } else {
    const nextHist: ChatMessage[] = [...history, { role: "user", content: prompt }];
    const compacted = buildCompactedMessages(nextHist, ragMaxContextTokens, compactedSummary);
    compactedSummary = compacted.summary;
    updateCompactionPill(compacted.compactedTurns);
    requestMessages = compacted.messages;
  }

  const fullText = await streamCompletion(card, requestMessages, signal, extraMeta);
  if (fullText !== null) {
    history.push({ role: "user", content: prompt });
    if (fullText) history.push({ role: "assistant", content: fullText });
    persistState();
    updateContextBudgetPill();
  }
}

async function runDeepResearch(
  card: ReturnType<typeof createAssistantCard>,
  prompt: string,
  signal: AbortSignal,
): Promise<void> {
  const listEl = createResearchTimeline(card.timelineHost);
  updateThinkingPhase(card.body, "Retrieving context...");
  const res = await apiDeepResearchStream(
    { query: prompt, max_iterations: 3, document_ids: contextDrawer.getAttachedDocumentIds() },
    signal,
  );
  if (!res.ok) {
    const err = (await res.json().catch(() => ({}))) as { error?: { message?: string } };
    const msg = err.error?.message ?? res.statusText;
    if (res.status === 401) {
      chatAuth.handleUnauthorized(msg, true);
    }
    card.body.innerHTML = renderMarkdown(`Error: ${msg}`);
    return;
  }
  let finalAnswer = "";
  let researchError = "";
  let finalEventMeta: TelemetryMeta | null = null;
  const smoother = new StreamTextSmoother({
    onRelease: () => scrollToBottom(messagesEl),
    onRender: (visibleText, streaming) => {
      renderStreamingMarkdown(card.body, visibleText, streaming);
      messagesEl.scrollTop = messagesEl.scrollHeight;
    },
  });
  activeSmoother = smoother;

  try {
    await readSse<DeepResearchEvent>(res, (ev) => {
      appendResearchEvent(listEl, ev, EMPTY_RAG_LABEL);
      if (ev.type === "progress" || ev.type === "iteration_start" || ev.type === "sub_query_dispatched") {
        updateThinkingPhase(card.body, "Composing response...");
      } else if (ev.type === "final_answer") {
        finalAnswer = ev.answer || "";
        finalEventMeta = {
          ttft_ms: ev.ttft_ms ?? ev.plan_time_ms,
          tokens_per_second: ev.tokens_per_second,
          stage_hops: ev.stage_hops ?? ev.peers_used,
          kv_quant_mode: ev.kv_quant_mode,
          cacheHit: ev.cache_hit,
          earlyExitLayer: ev.early_exit_layer,
          activeAdapter: ev.active_adapter,
          ragRoutePeers: ev.rag_route_peers,
          queueTier: ev.queue_tier,
        };
        smoother.pushDelta(finalAnswer);
      } else if (ev.type === "error") {
        researchError = ev.error?.message ?? "deep research failed";
      }
      scrollToBottom(messagesEl);
    });
  } finally {
    if (researchError) {
      smoother.flushAndStop();
      card.body.innerHTML = renderMarkdown(`Error: ${researchError}`);
    } else if (finalAnswer) {
      smoother.finish();
    } else {
      smoother.flushAndStop();
    }
    activeSmoother = null;
  }

  if (finalEventMeta) renderTelemetryStrip(card.strip, finalEventMeta, statusCache);
  if (finalAnswer) {
    history.push({ role: "user", content: prompt });
    history.push({ role: "assistant", content: finalAnswer });
    persistState();
    updateContextBudgetPill();
  }
}

function renderWelcomeCard(): void {
  const welcome = createAssistantCard(messagesEl);
  welcome.body.innerHTML = renderMarkdown(
    "Ready. Choose **Chat**, **Federated RAG**, or **Deep Research** below to run distributed inference across the swarm.",
  );
}

function restoreState(): void {
  let loaded = false;
  try {
    const raw = localStorage.getItem(STORAGE_KEY);
    if (raw) {
      const parsed = JSON.parse(raw) as {
        version?: number;
        mode?: unknown;
        compactedSummary?: unknown;
        history?: Array<{ role?: unknown; content?: unknown }>;
      };
      if (parsed && parsed.version === 2) {
        if (typeof parsed.mode === "string") setMode(parsed.mode);
        if (typeof parsed.compactedSummary === "string") compactedSummary = parsed.compactedSummary;
        if (Array.isArray(parsed.history)) {
          history = parsed.history.filter(
            (m): m is ChatMessage =>
              Boolean(m) &&
              (m.role === "system" || m.role === "user" || m.role === "assistant") &&
              typeof m.content === "string",
          );
          for (const turn of history) {
            if (turn.role === "user") createUserMessage(messagesEl, turn.content);
            else if (turn.role === "assistant") {
              const card = createAssistantCard(messagesEl);
              card.body.innerHTML = renderMarkdown(turn.content);
            }
          }
          loaded = history.length > 0;
        }
      }
    }
  } catch {
    // Ignore malformed localStorage entries
  }
  if (!loaded) renderWelcomeCard();
  contextDrawer.syncVisibility(mode);
  updateCompactionPill(0);
  updateContextBudgetPill();
}

form.addEventListener("submit", (e) => {
  e.preventDefault();
  const prompt = promptEl.value.trim();
  if (!prompt || activeController) return;
  createUserMessage(messagesEl, prompt);
  promptEl.value = "";
  updateContextBudgetPill();
  const controller = new AbortController();
  activeController = controller;
  setGenerating(true);
  const card = createAssistantCard(messagesEl);
  renderThinkingLoader(card.body, "Routing across swarm...");
  void (async () => {
    try {
      if (mode === "research") await runDeepResearch(card, prompt, controller.signal);
      else await runChatOrRag(card, prompt, controller.signal, mode === "rag");
    } catch (err) {
      const isAbort = isAbortError(err, controller.signal);
      if (err instanceof ApiError && err.status === 401) {
        chatAuth.handleUnauthorized(err.message, true);
        card.body.innerHTML = renderMarkdown(
          `Error: ${err.message}. Enter your API token in the banner above.`,
        );
      } else {
        card.body.innerHTML = isAbort
          ? "<p><em>Generation cancelled (CancelSession sent to swarm).</em></p>"
          : renderMarkdown(`Network error: ${err instanceof Error ? err.message : String(err)}`);
      }
    } finally {
      activeSmoother = null;
      activeController = null;
      setGenerating(false);
      void refreshMeta();
      if (!chatAuth.isVisible()) {
        promptEl.focus();
      }
    }
  })();
});

chatAuth.initOnBoot();
restoreState();
void refreshMeta();
void contextDrawer.refreshDocuments(true);


