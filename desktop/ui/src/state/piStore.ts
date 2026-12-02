import { useCallback, useEffect, useMemo, useReducer, useRef, useState } from "react";
import {
  isThinkingLevel,
  modelKey,
  tauriApi,
  type DialogKind,
  type ExtensionToastItem,
  type ExtensionUiAnswer,
  type ForkCandidate,
  type HistoryTreeNode,
  type ModelOption,
  type PendingAttachment,
  type PiBashResult,
  type PiBootstrapData,
  type PiChatMessage,
  type PiProject,
  type PiQueueMode,
  type PiRetryBanner,
  type PiSessionStats,
  type PiSessionSummary,
  type PiToolCallState,
  type PiUiEvent,
  type PiWorkspaceEvent,
  type ProviderProfileInput,
  type PublicProviderProfile,
  type SessionWithMessages,
  type SlashOrSkillCommand,
  type ThinkingLevel,
} from "../api/tauri";
import { parseBashPrefix, parseBuiltinSlashInvocation } from "../lib/slashCommands";
import { applyMd3Theme, detectPreferredTheme, type ThemeMode } from "../theme/md3";
import { isRecord } from "../types/delegation";

// ============================================================
// Pure State Types
// ============================================================

export type ConnectionState = "connecting" | "connected" | "degraded" | "disconnected";

export interface RetryBannerState extends PiRetryBanner {}

export interface QueuedExtensionDialog {
  readonly id: string;
  readonly kind: DialogKind;
  readonly title: string;
  readonly options: readonly string[];
  readonly timeoutMs: number | null;
}

export interface ExtensionSnackbar {
  readonly id: string;
  readonly message: string;
  readonly tone: "info" | "error";
}

export interface ExtensionWidget {
  readonly id: string;
  readonly title: string;
  readonly body: string;
  readonly lines?: readonly string[];
}

export type SettingsModalTab = "behavior" | "stats" | "commands";

export type ActiveModal =
  | { readonly kind: "none" }
  | { readonly kind: "history_tree"; readonly nodes: readonly HistoryTreeNode[] }
  | { readonly kind: "fork"; readonly candidates: readonly ForkCandidate[] }
  | { readonly kind: "providers" };

export interface ComposerRecallState {
  readonly history: readonly string[];
  /** `null` when editing fresh draft; `0..history.length-1` when browsing recalled entries. */
  readonly index: number | null;
  readonly draftSnapshot: string;
}

export interface PiWorkspaceState {
  readonly generation: string;
  readonly theme: ThemeMode;
  readonly connectionState: ConnectionState;
  readonly loading: boolean;
  readonly error: string | null;
  readonly projects: readonly PiProject[];
  readonly sessions: readonly PiSessionSummary[];
  readonly activeProjectId: string;
  readonly activeSessionId: string;
  readonly messages: readonly PiChatMessage[];
  readonly isStreaming: boolean;
  readonly ignoreStaleTurnEvents: boolean;
  readonly liveTools: readonly PiToolCallState[];
  readonly retryBanner: RetryBannerState | null;
  readonly pendingQueueCount: number;
  readonly models: readonly ModelOption[];
  readonly selectedModel: ModelOption;
  readonly thinkingLevels: readonly ThinkingLevel[];
  readonly thinkingLevel: ThinkingLevel;
  readonly commands: readonly SlashOrSkillCommand[];
  readonly providers: readonly PublicProviderProfile[];
  readonly draft: string;
  readonly attachments: readonly PendingAttachment[];
  readonly recall: ComposerRecallState;
  readonly composerEdit: number;
  readonly modal: ActiveModal;
  readonly extensionDialogs: readonly QueuedExtensionDialog[];
  readonly extensionSnackbars: readonly ExtensionSnackbar[];
  readonly extensionWidgets: readonly ExtensionWidget[];
  readonly extensionTitle: string | null;
  readonly extensionToasts: readonly ExtensionToastItem[];
  readonly extensionStatus: Readonly<Record<string, string>>;
  readonly editorPrefillText: string | null;
  readonly autoCompactionEnabled: boolean;
  readonly autoRetryEnabled: boolean;
  readonly steeringMode: PiQueueMode;
  readonly followUpMode: PiQueueMode;
  readonly sessionStats: PiSessionStats | null;
  readonly isCompacting: boolean;
  readonly bashRunning: boolean;
  readonly bashOutput: string;
  readonly settingsModalOpen: boolean;
  readonly settingsModalTab: SettingsModalTab;
  readonly canRedoRevert: boolean;
  readonly lastRevertedFiles: readonly string[];
}

const THEME_STORAGE_KEY = "verity.desktop.theme";

const FALLBACK_MODEL: ModelOption = {
  provider: "anthropic",
  modelId: "claude-sonnet-5-5",
  label: "Claude Sonnet 5.5",
};

const DEFAULT_THINKING_LEVELS: readonly ThinkingLevel[] = [
  "off",
  "minimal",
  "low",
  "medium",
  "high",
  "xhigh",
];

let clientIdCounter = 0;
function nextClientId(prefix: string): string {
  return `${prefix}-${++clientIdCounter}`;
}

function readStoredTheme(): ThemeMode {
  try {
    const stored = typeof window !== "undefined" ? window.localStorage?.getItem(THEME_STORAGE_KEY) : null;
    if (stored === "light" || stored === "dark") return stored;
  } catch {
    // Ignore storage access failures in restricted environments.
  }
  return detectPreferredTheme();
}

function persistTheme(theme: ThemeMode): void {
  try {
    if (typeof window !== "undefined") window.localStorage?.setItem(THEME_STORAGE_KEY, theme);
  } catch {
    // Ignore storage access failures in restricted environments.
  }
}

function providerProfilesToModels(providers: readonly PublicProviderProfile[]): ModelOption[] {
  const result: ModelOption[] = [];
  for (const provider of providers) {
    const providerId = provider.id.trim();
    if (!providerId) continue;
    for (const rawModelId of provider.models) {
      const modelId = rawModelId.trim();
      if (modelId) result.push({ provider: providerId, modelId, label: modelId });
    }
  }
  return result;
}

function collectModels(
  models: readonly ModelOption[],
  providers: readonly PublicProviderProfile[] = []
): ModelOption[] {
  const byKey = new Map<string, ModelOption>();
  for (const model of models) {
    const key = modelKey(model);
    const existing = byKey.get(key);
    if (!existing || (existing.label === existing.modelId && model.label !== model.modelId)) {
      byKey.set(key, model);
    }
  }
  for (const providerModel of providerProfilesToModels(providers)) {
    const key = modelKey(providerModel);
    if (!byKey.has(key)) byKey.set(key, providerModel);
  }
  return Array.from(byKey.values());
}

export function normalizeModels(
  models: readonly ModelOption[],
  selectedModel: ModelOption,
  providers: readonly PublicProviderProfile[] = []
): readonly ModelOption[] {
  const collected = collectModels(models, providers);
  const selectedKey = modelKey(selectedModel);
  if (!collected.some((m) => modelKey(m) === selectedKey)) collected.push(selectedModel);
  return collected.length > 0 ? collected : [selectedModel];
}

export function normalizeThinkingLevels(
  levels: readonly ThinkingLevel[],
  selectedLevel: ThinkingLevel
): readonly ThinkingLevel[] {
  const seen = new Set<ThinkingLevel>();
  const result: ThinkingLevel[] = [];
  for (const level of levels.length > 0 ? levels : DEFAULT_THINKING_LEVELS) {
    if (!seen.has(level)) {
      seen.add(level);
      result.push(level);
    }
  }
  if (!seen.has(selectedLevel)) result.push(selectedLevel);
  return result;
}

function formatErrorMessage(err: unknown): string {
  return err instanceof Error ? err.message : String(err);
}

function readNonEmptyString(obj: Record<string, unknown>, ...keys: string[]): string | null {
  for (const key of keys) {
    const value = obj[key];
    if (typeof value === "string" && value.trim().length > 0) return value.trim();
  }
  return null;
}

export type ResolveCycledModelResult =
  | { readonly kind: "cycled"; readonly model: ModelOption; readonly thinkingLevel?: ThinkingLevel }
  | { readonly kind: "fallback_set_model"; readonly model: ModelOption }
  | { readonly kind: "single_model" };

export function resolveCycledModel(
  models: readonly ModelOption[],
  selectedModel: ModelOption,
  wirePayload: unknown
): ResolveCycledModelResult {
  let parsedProvider: string | null = null;
  let parsedModelId: string | null = null;
  let parsedLabel: string | null = null;
  let parsedThinkingLevel: ThinkingLevel | undefined;

  if (isRecord(wirePayload)) {
    const nested = isRecord(wirePayload["model"]) ? wirePayload["model"] : null;
    parsedProvider = (nested ? readNonEmptyString(nested, "provider") : null) ?? readNonEmptyString(wirePayload, "provider");
    parsedModelId = (nested ? readNonEmptyString(nested, "modelId", "id") : null) ?? readNonEmptyString(wirePayload, "modelId", "id");
    parsedLabel = (nested ? readNonEmptyString(nested, "label", "name") : null) ?? readNonEmptyString(wirePayload, "label", "name");
    const rawThinking =
      readNonEmptyString(wirePayload, "thinkingLevel", "thinking_level") ??
      (nested ? readNonEmptyString(nested, "thinkingLevel", "thinking_level") : null);
    if (isThinkingLevel(rawThinking)) parsedThinkingLevel = rawThinking;
  }

  if (parsedModelId && !parsedProvider) {
    parsedProvider = models.find((m) => m.modelId === parsedModelId)?.provider ?? selectedModel.provider;
  }

  if (!parsedProvider || !parsedModelId || (parsedProvider === selectedModel.provider && parsedModelId === selectedModel.modelId)) {
    if (models.length >= 2) {
      const idx = models.findIndex((m) => modelKey(m) === modelKey(selectedModel));
      return { kind: "fallback_set_model", model: models[(idx + 1) % models.length] };
    }
    return { kind: "single_model" };
  }

  const existing = models.find((m) => m.provider === parsedProvider && m.modelId === parsedModelId);
  const model: ModelOption = existing ?? { provider: parsedProvider, modelId: parsedModelId, label: parsedLabel ?? parsedModelId };
  return parsedThinkingLevel ? { kind: "cycled", model, thinkingLevel: parsedThinkingLevel } : { kind: "cycled", model };
}

export type ResolveCycledThinkingResult =
  | { readonly kind: "cycled"; readonly level: ThinkingLevel }
  | { readonly kind: "fallback_set_thinking"; readonly level: ThinkingLevel }
  | { readonly kind: "single_level" };

export function resolveCycledThinkingLevel(
  thinkingLevels: readonly ThinkingLevel[],
  currentLevel: ThinkingLevel,
  wirePayload: unknown
): ResolveCycledThinkingResult {
  const raw = isRecord(wirePayload) ? readNonEmptyString(wirePayload, "level", "thinkingLevel", "thinking_level") : null;
  const parsedLevel = isThinkingLevel(raw) ? raw : undefined;

  if (!parsedLevel || parsedLevel === currentLevel) {
    if (thinkingLevels.length >= 2) {
      const idx = thinkingLevels.indexOf(currentLevel);
      return { kind: "fallback_set_thinking", level: thinkingLevels[(idx + 1) % thinkingLevels.length] };
    }
    return { kind: "single_level" };
  }
  return { kind: "cycled", level: parsedLevel };
}

export function formatChatTranscriptMarkdown(messages: readonly PiChatMessage[]): string {
  const sections: string[] = [];
  for (const msg of messages) {
    const content = msg.content.trim();
    if (!content) continue;
    const heading = msg.role === "user" ? "## You" : msg.role === "assistant" ? "## Verity" : "## System";
    sections.push(`${heading}\n${content}`);
  }
  return sections.join("\n\n");
}

export function createInitialPiState(): PiWorkspaceState {
  return {
    generation: "0",
    theme: readStoredTheme(),
    connectionState: "connecting",
    loading: true,
    error: null,
    projects: [],
    sessions: [],
    activeProjectId: "",
    activeSessionId: "",
    messages: [],
    isStreaming: false,
    ignoreStaleTurnEvents: false,
    liveTools: [],
    retryBanner: null,
    pendingQueueCount: 0,
    models: [FALLBACK_MODEL],
    selectedModel: FALLBACK_MODEL,
    thinkingLevels: DEFAULT_THINKING_LEVELS,
    thinkingLevel: "medium",
    commands: [],
    providers: [],
    draft: "",
    attachments: [],
    recall: { history: [], index: null, draftSnapshot: "" },
    composerEdit: 0,
    modal: { kind: "none" },
    extensionDialogs: [],
    extensionSnackbars: [],
    extensionWidgets: [],
    extensionTitle: null,
    extensionToasts: [],
    extensionStatus: {},
    editorPrefillText: null,
    autoCompactionEnabled: true,
    autoRetryEnabled: true,
    steeringMode: "one-at-a-time",
    followUpMode: "one-at-a-time",
    sessionStats: null,
    isCompacting: false,
    bashRunning: false,
    bashOutput: "",
    settingsModalOpen: false,
    settingsModalTab: "behavior",
    canRedoRevert: false,
    lastRevertedFiles: [],
  };
}

// ============================================================
// Pure ComposerRecall Helpers
// ============================================================

export function recallUp(
  recall: ComposerRecallState,
  currentDraft: string
): { recall: ComposerRecallState; nextDraft: string } {
  if (recall.history.length === 0) return { recall, nextDraft: currentDraft };
  if (recall.index === null) {
    const idx = recall.history.length - 1;
    return { recall: { ...recall, index: idx, draftSnapshot: currentDraft }, nextDraft: recall.history[idx] };
  }
  const nextIdx = Math.max(0, recall.index - 1);
  return { recall: { ...recall, index: nextIdx }, nextDraft: recall.history[nextIdx] };
}

export function recallDown(
  recall: ComposerRecallState,
  currentDraft: string
): { recall: ComposerRecallState; nextDraft: string } {
  if (recall.index === null) return { recall, nextDraft: currentDraft };
  if (recall.index >= recall.history.length - 1) {
    return { recall: { ...recall, index: null }, nextDraft: recall.draftSnapshot };
  }
  const nextIdx = recall.index + 1;
  return { recall: { ...recall, index: nextIdx }, nextDraft: recall.history[nextIdx] };
}

// ============================================================
// Discriminated Reducer Actions
// ============================================================

export type PiAction =
  | { readonly type: "workspace_event"; readonly event: PiWorkspaceEvent }
  | ({ readonly type: "workspace_modal"; readonly generation: string } &
      ({ readonly modal: ActiveModal } | { readonly snackbar: ExtensionSnackbar }))
  | { readonly type: "bootstrap_start" }
  | { readonly type: "bootstrap_loaded"; readonly data: PiBootstrapData }
  | { readonly type: "set_error"; readonly error: string | null }
  | { readonly type: "event_stream_failed"; readonly error: string }
  | { readonly type: "toggle_theme" }
  | { readonly type: "session_switched" | "session_created"; readonly session: PiSessionSummary; readonly messages: readonly PiChatMessage[] }
  | { readonly type: "session_renamed"; readonly session: PiSessionSummary }
  | { readonly type: "set_draft"; readonly draft: string }
  | { readonly type: "clear_composer" }
  | { readonly type: "restore_composer"; readonly generation?: string; readonly composerEdit: number; readonly draft: string; readonly attachments: readonly PendingAttachment[] }
  | { readonly type: "recall_up" }
  | { readonly type: "recall_down" }
  | { readonly type: "add_attachment"; readonly attachment: PendingAttachment }
  | { readonly type: "remove_attachment"; readonly filename: string }
  | { readonly type: "prompt_submitted"; readonly message: PiChatMessage }
  | { readonly type: "prompt_failed"; readonly generation?: string; readonly composerEdit?: number; readonly messageId?: string; readonly draft?: string; readonly attachments?: readonly PendingAttachment[] }
  | { readonly type: "turn_aborted" }
  | { readonly type: "model_selected"; readonly model: ModelOption }
  | { readonly type: "thinking_selected"; readonly level: ThinkingLevel }
  | { readonly type: "set_modal"; readonly modal: ActiveModal }
  | { readonly type: "providers_updated"; readonly providers: readonly PublicProviderProfile[]; readonly refreshedModels?: readonly ModelOption[]; readonly deletedProviderId?: string }
  | { readonly type: "pi_event"; readonly event: PiUiEvent }
  | { readonly type: "shift_extension_dialog"; readonly dialogId: string }
  | { readonly type: "push_snackbar"; readonly snackbar: ExtensionSnackbar }
  | { readonly type: "dismiss_snackbar"; readonly id: string }
  | { readonly type: "push_toast"; readonly toast: ExtensionToastItem }
  | { readonly type: "dismiss_toast"; readonly id: string }
  | { readonly type: "dismiss_widget"; readonly id: string }
  | { readonly type: "set_auto_compaction"; readonly enabled: boolean }
  | { readonly type: "set_auto_retry"; readonly enabled: boolean }
  | { readonly type: "set_steering_mode"; readonly mode: PiQueueMode }
  | { readonly type: "set_follow_up_mode"; readonly mode: PiQueueMode }
  | { readonly type: "set_session_stats"; readonly stats: PiSessionStats | null }
  | { readonly type: "bash_started"; readonly command: string }
  | { readonly type: "bash_finished"; readonly command: string; readonly result: PiBashResult }
  | { readonly type: "bash_aborted" }
  | { readonly type: "open_settings_modal"; readonly tab?: SettingsModalTab }
  | { readonly type: "close_settings_modal" }
  | { readonly type: "consume_editor_prefill" }
  | {
      readonly type: "turn_reverted";
      readonly session: PiSessionSummary;
      readonly messages: readonly PiChatMessage[];
      readonly restoredPrompt: string | null;
      readonly canRedo: boolean;
      readonly revertedFiles: readonly string[];
    }
  | { readonly type: "revert_redone" };

function nowTimeLabel(): string {
  return new Date().toLocaleTimeString([], { hour: "numeric", minute: "2-digit" });
}

const TERMINAL_ASSISTANT_STOP_REASONS = new Set([
  "stop", "end_turn", "length", "max_tokens", "error", "aborted", "cancelled", "canceled",
]);

const NON_ASSISTANT_ROLES = new Set(["user", "system", "developer", "toolResult", "tool_result", "tool"]);

const TURN_SCOPED_EVENTS = new Set<PiUiEvent["type"]>([
  "agent_start", "turn_start", "turn_end", "message_start", "message_update", "message_end",
  "tool_execution_start", "tool_execution_update", "tool_execution_end",
  "queue_update", "auto_retry_start", "auto_retry_end", "agent_settled",
]);

function isNonAssistantMessageRole(role: string | null | undefined): boolean {
  return Boolean(role && NON_ASSISTANT_ROLES.has(role));
}

function hasToolIdInMessages(messages: readonly PiChatMessage[], id: string): boolean {
  return messages.some((m) => Boolean(m.toolCalls?.some((t) => t.id === id)));
}

function filterUniqueIncomingTools(
  messages: readonly PiChatMessage[],
  targetIdx: number,
  incoming: readonly PiToolCallState[]
): readonly PiToolCallState[] {
  if (incoming.length === 0) return incoming;
  const taken = new Set<string>();
  messages.forEach((m, i) => {
    if (i !== targetIdx) m.toolCalls?.forEach((t) => taken.add(t.id));
  });
  return taken.size === 0 ? incoming : incoming.filter((t) => !taken.has(t.id));
}

function updateToolInMessages(
  messages: readonly PiChatMessage[],
  id: string,
  updater: (tool: PiToolCallState) => PiToolCallState
): readonly PiChatMessage[] {
  return messages.map((m) =>
    m.toolCalls?.some((t) => t.id === id)
      ? { ...m, toolCalls: m.toolCalls.map((t) => (t.id === id ? updater(t) : t)) }
      : m
  );
}

function mergeToolCalls(
  existing: readonly PiToolCallState[] | undefined,
  incoming: readonly PiToolCallState[]
): readonly PiToolCallState[] | undefined {
  if (incoming.length === 0) return existing;
  const byId = new Map<string, PiToolCallState>();
  existing?.forEach((t) => byId.set(t.id, t));
  incoming.forEach((t) => byId.set(t.id, t));
  return Array.from(byId.values());
}

function settleRunningTools(tools: readonly PiToolCallState[]): readonly PiToolCallState[] {
  return tools.map((t) => (t.status === "running" ? { ...t, status: "error" } : t));
}

function findLatestAssistantIndexInCurrentTurn(messages: readonly PiChatMessage[]): number {
  for (let i = messages.length - 1; i >= 0; i -= 1) {
    if (messages[i].role === "assistant") return i;
    if (messages[i].role === "user") return -1;
  }
  return -1;
}

function finalizeMessageThinking(m: PiChatMessage, nowMs: number): PiChatMessage {
  const needsDuration = m.thinkingStartedAtMs !== undefined && m.thinkingDurationMs === undefined;
  if (m.streaming !== true && m.thinkingStreaming !== true && !needsDuration) return m;
  return {
    ...m,
    streaming: false,
    ...(m.thinkingStreaming !== undefined ? { thinkingStreaming: false } : {}),
    ...(needsDuration && m.thinkingStartedAtMs !== undefined
      ? { thinkingDurationMs: Math.max(0, nowMs - m.thinkingStartedAtMs) }
      : {}),
  };
}

function attachToolsAndClearStreaming(
  messages: readonly PiChatMessage[],
  toolsToAttach: readonly PiToolCallState[]
): readonly PiChatMessage[] {
  const nowMs = Date.now();
  const latestIdx = toolsToAttach.length > 0 ? findLatestAssistantIndexInCurrentTurn(messages) : -1;
  const uniqueTools = latestIdx >= 0 ? filterUniqueIncomingTools(messages, latestIdx, toolsToAttach) : [];
  return messages.map((m, idx) => {
    const shouldAttach = idx === latestIdx && uniqueTools.length > 0;
    const finalized = finalizeMessageThinking(m, nowMs);
    if (finalized === m && !shouldAttach) return m;
    return {
      ...finalized,
      toolCalls: shouldAttach ? mergeToolCalls(finalized.toolCalls, uniqueTools) : finalized.toolCalls,
    };
  });
}

function attachErrorToActiveTurn(
  messages: readonly PiChatMessage[],
  liveTools: readonly PiToolCallState[],
  isStreaming: boolean,
  errorMessage: string
): readonly PiChatMessage[] {
  const nowMs = Date.now();
  const settledTools = settleRunningTools(liveTools);
  const latestIdx = findLatestAssistantIndexInCurrentTurn(messages);
  if (latestIdx >= 0 && (messages[latestIdx].streaming || isStreaming)) {
    const uniqueTools = filterUniqueIncomingTools(messages, latestIdx, settledTools);
    return messages.map((m, idx) => {
      const finalized = finalizeMessageThinking(m, nowMs);
      return idx === latestIdx
        ? { ...finalized, streaming: false, stopReason: "error", errorMessage, toolCalls: mergeToolCalls(finalized.toolCalls, uniqueTools) }
        : finalized;
    });
  }
  if (!isStreaming) return messages.map((m) => finalizeMessageThinking(m, nowMs));
  const uniqueTools = filterUniqueIncomingTools(messages, -1, settledTools);
  return [
    ...messages.map((m) => finalizeMessageThinking(m, nowMs)),
    {
      id: nextClientId("stream"),
      role: "assistant",
      content: "",
      timestamp: nowTimeLabel(),
      streaming: false,
      stopReason: "error",
      errorMessage,
      toolCalls: uniqueTools.length > 0 ? uniqueTools : undefined,
    },
  ];
}

function isNonEmptyAssistantMessage(m: PiChatMessage): boolean {
  if (m.role === "system") return m.content.trim().length > 0 || Boolean(m.attachments?.length);
  if (m.role !== "assistant") return true;
  return Boolean(
    m.content.trim() ||
    m.thinking?.trim() ||
    m.toolCalls?.length ||
    m.stopReason === "error" ||
    m.errorMessage?.trim()
  );
}

type AssistantTarget =
  | { readonly kind: "found"; readonly index: number }
  | { readonly kind: "user_message" }
  | { readonly kind: "none" };

function resolveAssistantTarget(messages: readonly PiChatMessage[], targetId: string | null): AssistantTarget {
  if (targetId) {
    const exactIdx = messages.findIndex((m) => m.id === targetId);
    if (exactIdx >= 0) {
      return messages[exactIdx].role === "user" ? { kind: "user_message" } : { kind: "found", index: exactIdx };
    }
  }
  for (let i = messages.length - 1; i >= 0; i -= 1) {
    if (messages[i].role === "assistant" && messages[i].streaming) return { kind: "found", index: i };
    if (messages[i].role === "user") break;
  }
  return { kind: "none" };
}

function updateToolCall(
  state: PiWorkspaceState,
  id: string | null,
  matchFallback: (t: PiToolCallState) => boolean,
  updater: (t: PiToolCallState) => PiToolCallState,
  options?: { readonly createIfMissing?: PiToolCallState; readonly markStreaming?: boolean }
): PiWorkspaceState {
  const streamingPatch = options?.markStreaming ? { isStreaming: true } : {};
  if (id) {
    if (state.liveTools.some((t) => t.id === id)) {
      return { ...state, ...streamingPatch, liveTools: state.liveTools.map((t) => (t.id === id ? updater(t) : t)) };
    }
    if (hasToolIdInMessages(state.messages, id)) {
      return { ...state, ...streamingPatch, messages: updateToolInMessages(state.messages, id, updater) };
    }
    return options?.createIfMissing
      ? { ...state, ...streamingPatch, liveTools: [...state.liveTools, options.createIfMissing] }
      : state;
  }
  const matchIdx = state.liveTools.findIndex(matchFallback);
  if (matchIdx < 0) return state;
  return {
    ...state,
    ...streamingPatch,
    liveTools: state.liveTools.map((t, idx) => (idx === matchIdx ? updater(t) : t)),
  };
}

function pushSnackbarState(state: PiWorkspaceState, snackbar: ExtensionSnackbar): readonly ExtensionSnackbar[] {
  return [...state.extensionSnackbars.slice(-3), snackbar];
}

function pushToastState(state: PiWorkspaceState, toast: ExtensionToastItem): readonly ExtensionToastItem[] {
  return [...state.extensionToasts.slice(-5), toast];
}

function upsertWidgetState(state: PiWorkspaceState, widget: ExtensionWidget): readonly ExtensionWidget[] {
  return state.extensionWidgets.some((w) => w.id === widget.id)
    ? state.extensionWidgets.map((w) => (w.id === widget.id ? widget : w))
    : [...state.extensionWidgets, widget];
}

function applyPiEvent(state: PiWorkspaceState, event: PiUiEvent): PiWorkspaceState {
  if (state.ignoreStaleTurnEvents && TURN_SCOPED_EVENTS.has(event.type)) return state;

  switch (event.type) {
    case "agent_start":
    case "turn_start":
      return state.isStreaming ? state : { ...state, isStreaming: true };

    case "message_start": {
      if (isNonAssistantMessageRole(event.role)) {
        return state.isStreaming ? state : { ...state, isStreaming: true };
      }
      const id = event.message_id ?? nextClientId("stream");
      const existingIdx = state.messages.findIndex((m) => m.id === id);
      if (existingIdx >= 0) {
        if (state.messages[existingIdx].role === "user") {
          return state.isStreaming ? state : { ...state, isStreaming: true };
        }
        return {
          ...state,
          isStreaming: true,
          messages: state.messages.map((m, idx) => (idx === existingIdx ? { ...m, streaming: true } : m)),
        };
      }
      return {
        ...state,
        isStreaming: true,
        messages: [...state.messages, { id, role: "assistant", content: "", timestamp: nowTimeLabel(), streaming: true, toolCalls: [] }],
      };
    }

    case "message_update": {
      const delta = event.delta ?? "";
      const thinkingDelta = event.thinking_delta ?? "";
      const textEndContent = event.content ?? "";
      const thinkingEndContent = event.thinking_content ?? "";
      const thinkingPhase = event.thinking_phase ?? null;
      if (!delta && !thinkingDelta && !textEndContent && !thinkingEndContent && !thinkingPhase) {
        return state.isStreaming ? state : { ...state, isStreaming: true };
      }
      const nowMs = Date.now();
      const target = resolveAssistantTarget(state.messages, event.message_id);
      if (target.kind === "user_message") return state;
      if (target.kind === "found") {
        const messages = state.messages.map((m, idx) => {
          if (idx !== target.index) return m;
          const nextContent = delta ? m.content + delta : !m.content && textEndContent ? textEndContent : m.content;
          const nextThinking = thinkingDelta
            ? (m.thinking ?? "") + thinkingDelta
            : !m.thinking && thinkingEndContent
              ? thinkingEndContent
              : m.thinking;
          let nextThinkingStreaming = m.thinkingStreaming;
          let nextThinkingStartedAtMs = m.thinkingStartedAtMs;
          let nextThinkingDurationMs = m.thinkingDurationMs;
          if (thinkingPhase === "start" || thinkingDelta.length > 0) {
            nextThinkingStreaming = true;
            nextThinkingStartedAtMs = m.thinkingStartedAtMs ?? nowMs;
          }
          if (thinkingPhase === "end" || (delta.length > 0 && (nextThinkingStreaming === true || m.thinkingStreaming === true))) {
            nextThinkingStreaming = false;
            if (nextThinkingStartedAtMs !== undefined) {
              nextThinkingDurationMs = Math.max(0, nowMs - nextThinkingStartedAtMs);
            }
          }
          return {
            ...m,
            content: nextContent,
            thinking: nextThinking,
            thinkingStreaming: nextThinkingStreaming,
            thinkingStartedAtMs: nextThinkingStartedAtMs,
            thinkingDurationMs: nextThinkingDurationMs,
            streaming: true,
          };
        });
        return { ...state, isStreaming: true, messages };
      }
      const startsThinking = thinkingPhase === "start" || thinkingDelta.length > 0;
      const endsThinking = thinkingPhase === "end" || (delta.length > 0 && startsThinking);
      const thinkingStartedAtMs = startsThinking ? nowMs : undefined;
      return {
        ...state,
        isStreaming: true,
        messages: [
          ...state.messages,
          {
            id: event.message_id ?? nextClientId("stream"),
            role: "assistant",
            content: delta || textEndContent,
            thinking: thinkingDelta || thinkingEndContent || undefined,
            thinkingStartedAtMs,
            thinkingDurationMs: endsThinking && thinkingStartedAtMs !== undefined ? Math.max(0, nowMs - thinkingStartedAtMs) : undefined,
            thinkingStreaming: endsThinking ? false : startsThinking ? true : undefined,
            timestamp: nowTimeLabel(),
            streaming: true,
            toolCalls: [],
          },
        ],
      };
    }

    case "message_end": {
      if (isNonAssistantMessageRole(event.role)) return state;
      const nowMs = Date.now();
      const finalText = event.text ?? null;
      const finalThinking = event.thinking ?? null;
      const stopReason = event.stop_reason ?? null;
      const errorMessage = event.error_message ?? null;
      const isTerminalStop = stopReason !== null && TERMINAL_ASSISTANT_STOP_REASONS.has(stopReason);
      const toolsToAttach = isTerminalStop ? settleRunningTools(state.liveTools) : state.liveTools;
      const target = resolveAssistantTarget(state.messages, event.message_id);
      if (target.kind === "user_message") return state;
      if (target.kind === "found") {
        const uniqueTools = filterUniqueIncomingTools(state.messages, target.index, toolsToAttach);
        const messages = state.messages.map((m, idx) => {
          if (idx !== target.index) return isTerminalStop ? finalizeMessageThinking(m, nowMs) : m;
          const finalized = finalizeMessageThinking(m, nowMs);
          return {
            ...finalized,
            content: !m.content && finalText ? finalText : m.content,
            thinking: !m.thinking && finalThinking ? finalThinking : m.thinking,
            streaming: false,
            thinkingStreaming: false,
            stopReason: stopReason ?? m.stopReason,
            errorMessage: errorMessage ?? m.errorMessage,
            toolCalls: mergeToolCalls(m.toolCalls, uniqueTools),
          };
        });
        return { ...state, messages, liveTools: [] };
      }
      const hasError = stopReason === "error" || Boolean(errorMessage?.trim());
      const uniqueTools = filterUniqueIncomingTools(state.messages, -1, toolsToAttach);
      if (!finalText && !finalThinking && !hasError && uniqueTools.length === 0) {
        return isTerminalStop
          ? { ...state, liveTools: [], messages: state.messages.map((m) => finalizeMessageThinking(m, nowMs)) }
          : state;
      }
      const baseMessages = isTerminalStop ? state.messages.map((m) => finalizeMessageThinking(m, nowMs)) : state.messages;
      return {
        ...state,
        liveTools: [],
        messages: [
          ...baseMessages,
          {
            id: event.message_id ?? nextClientId("stream"),
            role: "assistant",
            content: finalText ?? "",
            thinking: finalThinking ?? undefined,
            thinkingStreaming: false,
            timestamp: nowTimeLabel(),
            streaming: false,
            stopReason,
            errorMessage,
            toolCalls: uniqueTools.length > 0 ? uniqueTools : undefined,
          },
        ],
      };
    }

    case "tool_execution_start": {
      const id = event.tool_call_id ?? nextClientId("tool");
      const nextTool: PiToolCallState = { id, name: event.tool_name ?? "tool", status: "running" };
      return updateToolCall(state, id, () => false, () => nextTool, { createIfMissing: nextTool, markStreaming: true });
    }

    case "tool_execution_update": {
      const partial = event.partial_output;
      if (partial === null) return state;
      const detail = partial.trim().split(/\r?\n/)[0]?.slice(0, 120) || undefined;
      return updateToolCall(
        state,
        event.tool_call_id,
        (t) => (event.tool_name ? t.name === event.tool_name : true) && t.status === "running",
        (t) => ({ ...t, partialOutput: partial, detail: detail ?? t.detail }),
        {
          createIfMissing: event.tool_call_id
            ? { id: event.tool_call_id, name: event.tool_name ?? "tool", status: "running", detail, partialOutput: partial }
            : undefined,
          markStreaming: true,
        }
      );
    }

    case "tool_execution_end": {
      const nextStatus: PiToolCallState["status"] = event.is_error ? "error" : "done";
      const endResult = event.result ?? null;
      const endDetail = endResult !== null ? endResult.trim().split(/\r?\n/)[0]?.slice(0, 120) || undefined : undefined;
      return updateToolCall(
        state,
        event.tool_call_id,
        (t) => t.name === event.tool_name && t.status === "running",
        (t) => ({
          ...t,
          status: nextStatus,
          partialOutput: !t.partialOutput?.trim() && endResult !== null ? endResult : t.partialOutput,
          detail: !t.detail?.trim() && endDetail !== undefined ? endDetail : t.detail,
        })
      );
    }

    case "queue_update":
      return { ...state, pendingQueueCount: state.isStreaming ? Math.max(0, event.pending_count ?? 0) : 0 };

    case "auto_retry_start":
      return {
        ...state,
        isStreaming: true,
        retryBanner: {
          attempt: event.attempt ?? 1,
          maxAttempts: event.max_attempts ?? 3,
          delayMs: event.delay_ms ?? 2000,
          errorMessage: event.error_message ?? null,
        },
      };

    case "auto_retry_end": {
      if (event.success !== false) return { ...state, retryBanner: null };
      const finalError = event.final_error?.trim() || "Auto-retry failed.";
      return {
        ...state,
        retryBanner: null,
        liveTools: [],
        messages: attachErrorToActiveTurn(state.messages, state.liveTools, state.isStreaming, finalError),
        extensionSnackbars: pushSnackbarState(state, { id: nextClientId("sb"), message: finalError, tone: "error" }),
      };
    }

    case "error": {
      const errMessage = event.message.trim() || "Unknown runtime error.";
      return {
        ...state,
        isStreaming: false,
        pendingQueueCount: 0,
        retryBanner: null,
        liveTools: [],
        messages: attachErrorToActiveTurn(state.messages, state.liveTools, state.isStreaming, errMessage),
        extensionSnackbars: pushSnackbarState(state, { id: nextClientId("sb"), message: errMessage, tone: "error" }),
      };
    }

    case "process_exited": {
      const tail = event.stderr_tail?.trim();
      const exitLabel = event.exit_code !== null ? `code ${event.exit_code}` : "unknown code";
      const errMessage = tail
        ? `Pi process exited (${exitLabel}): ${tail}`
        : `Pi process exited unexpectedly (${exitLabel}).`;
      return {
        ...state,
        connectionState: "disconnected",
        isStreaming: false,
        retryBanner: null,
        pendingQueueCount: 0,
        liveTools: [],
        messages: attachErrorToActiveTurn(state.messages, state.liveTools, state.isStreaming, errMessage),
        extensionDialogs: [],
        extensionSnackbars: pushSnackbarState(state, { id: nextClientId("sb"), message: errMessage, tone: "error" }),
      };
    }

    case "turn_end":
      return state;

    case "agent_settled":
      return {
        ...state,
        isStreaming: false,
        liveTools: [],
        retryBanner: null,
        pendingQueueCount: 0,
        messages: attachToolsAndClearStreaming(state.messages, settleRunningTools(state.liveTools)).filter(isNonEmptyAssistantMessage),
      };

    case "extension_ui_request":
      if (state.extensionDialogs.some((d) => d.id === event.id)) return state;
      return {
        ...state,
        extensionDialogs: [
          ...state.extensionDialogs,
          { id: event.id, kind: event.kind, title: event.title ?? "Extension prompt", options: event.options, timeoutMs: event.timeout_ms },
        ],
      };

    case "extension_snackbar":
      return {
        ...state,
        extensionSnackbars: pushSnackbarState(state, { id: event.id, message: event.message, tone: event.tone }),
      };

    case "extension_widget": {
      if (event.dismissed) {
        return { ...state, extensionWidgets: state.extensionWidgets.filter((w) => w.id !== event.id) };
      }
      const widget: ExtensionWidget = { id: event.id, title: event.title, body: event.body, lines: event.body.split(/\r?\n/) };
      return { ...state, extensionWidgets: upsertWidgetState(state, widget) };
    }

    case "compaction_start":
      return { ...state, isCompacting: true };

    case "compaction_end": {
      const errText = event.error_message?.trim();
      if (!errText) return { ...state, isCompacting: false };
      return {
        ...state,
        isCompacting: false,
        extensionToasts: pushToastState(state, { id: nextClientId("toast"), message: errText, notifyType: "error", timestamp: nowTimeLabel() }),
      };
    }

    case "bash_execution_update":
      return { ...state, bashRunning: !event.done, bashOutput: event.chunk ? state.bashOutput + event.chunk : state.bashOutput };

    case "session_info_changed": {
      const nextName = event.name?.trim();
      const targetId = event.session_id ?? state.activeSessionId;
      if (!nextName || !targetId) return state;
      return { ...state, sessions: state.sessions.map((s) => (s.id === targetId ? { ...s, name: nextName } : s)) };
    }

    case "thinking_level_changed":
      return { ...state, thinkingLevel: event.level, thinkingLevels: normalizeThinkingLevels(state.thinkingLevels, event.level) };

    case "extension_ui_effect": {
      const { method } = event;
      if (method === "notify") {
        const message = (event.message ?? event.text ?? "").trim();
        if (!message) return state;
        const rawType = (event.notifyType ?? "info").toLowerCase();
        const notifyType: ExtensionToastItem["notifyType"] =
          rawType === "error" ? "error" : rawType === "warning" || rawType === "warn" ? "warning" : "info";
        return {
          ...state,
          extensionToasts: pushToastState(state, { id: nextClientId("toast"), message, notifyType, timestamp: nowTimeLabel() }),
        };
      }
      if (method === "setStatus" || method === "set_status") {
        const key = (event.statusKey ?? "").trim();
        if (!key) return state;
        const nextStatus = { ...state.extensionStatus };
        if (!event.statusText?.trim()) delete nextStatus[key];
        else nextStatus[key] = event.statusText;
        return { ...state, extensionStatus: nextStatus };
      }
      if (method === "setWidget" || method === "set_widget") {
        const key = (event.widgetKey ?? "").trim();
        if (!key) return state;
        const lines = event.widgetLines;
        if (!lines || lines.length === 0) {
          return { ...state, extensionWidgets: state.extensionWidgets.filter((w) => w.id !== key) };
        }
        const copiedLines = [...lines];
        const widget: ExtensionWidget = { id: key, title: event.title?.trim() || key, body: copiedLines.join("\n"), lines: copiedLines };
        return { ...state, extensionWidgets: upsertWidgetState(state, widget) };
      }
      if (method === "set_title" || method === "setTitle") {
        return { ...state, extensionTitle: event.title?.trim() || null };
      }
      if (method === "set_editor_text" || method === "setEditorText") {
        return { ...state, editorPrefillText: event.text ?? event.message ?? "" };
      }
      return state;
    }

    default: {
      const _exhaustive: never = event;
      return _exhaustive;
    }
  }
}

function resetWorkspaceEffects() {
  return {
    extensionDialogs: [],
    extensionTitle: null,
    extensionWidgets: [],
    extensionStatus: {},
    sessionStats: null,
    bashRunning: false,
    bashOutput: "",
    modal: { kind: "none" } satisfies ActiveModal,
  };
}

export function piReducer(state: PiWorkspaceState, action: PiAction): PiWorkspaceState {
  switch (action.type) {
    case "workspace_event": {
      const { event } = action;
      if (event.kind === "workspace") {
        if (BigInt(event.generation) < BigInt(state.generation)) return state;
        const { data, phase, streaming } = event.payload;
        const changed = event.generation !== state.generation;
        const confirmed = data && (changed || state.projects.length === 0)
          ? piReducer(state, { type: "bootstrap_loaded", data })
          : state;
        return {
          ...confirmed,
          ...(changed ? resetWorkspaceEffects() : {}),
          generation: event.generation,
          loading: false,
          connectionState: phase === "switching" ? "connecting" : phase,
          isStreaming: streaming,
          pendingQueueCount: streaming ? confirmed.pendingQueueCount : 0,
          extensionDialogs: changed || phase === "disconnected" || (state.connectionState === "connecting" && phase !== "switching") ? [] : confirmed.extensionDialogs,
        };
      }
      if (event.generation !== state.generation) return state;
      switch (event.kind) {
        case "pi":
          return applyPiEvent(state, event.payload);
        case "bash_started":
          return piReducer(state, { type: "bash_started", command: event.payload });
        case "bash_finished":
          return piReducer(state, { type: "bash_finished", command: event.payload.command, result: event.payload.response });
        case "bash_aborted":
          return piReducer(state, { type: "bash_aborted" });
        case "turn_reverted":
          return piReducer(state, { type: "turn_reverted", ...event.payload });
        case "revert_redone":
          return piReducer(state, { type: "revert_redone" });
      }
    }

    case "workspace_modal":
      if (action.generation !== state.generation || state.connectionState === "connecting") return state;
      return "modal" in action
        ? { ...state, modal: action.modal }
        : piReducer(state, { type: "push_snackbar", snackbar: action.snackbar });

    case "bootstrap_start":
      return { ...state, loading: true, error: null, connectionState: "connecting" };

    case "bootstrap_loaded": {
      const listenerAlreadyFailed = state.connectionState === "disconnected" && state.error !== null;
      const changed = state.activeSessionId !== action.data.activeSessionId || state.activeProjectId !== action.data.activeProjectId;
      return {
        ...state,
        ...(changed ? resetWorkspaceEffects() : {}),
        generation: changed ? String(BigInt(state.generation) + 1n) : state.generation,
        loading: false,
        error: listenerAlreadyFailed ? state.error : null,
        connectionState: listenerAlreadyFailed ? "disconnected" : "connected",
        isStreaming: false,
        ignoreStaleTurnEvents: false,
        liveTools: [],
        retryBanner: null,
        pendingQueueCount: 0,
        projects: action.data.projects,
        sessions: action.data.sessions,
        activeProjectId: action.data.activeProjectId,
        activeSessionId: action.data.activeSessionId,
        messages: action.data.messages,
        models: normalizeModels(action.data.models, action.data.selectedModel, action.data.providers),
        selectedModel: action.data.selectedModel,
        thinkingLevels: normalizeThinkingLevels(action.data.thinkingLevels, action.data.thinkingLevel),
        thinkingLevel: action.data.thinkingLevel,
        commands: action.data.commands,
        providers: action.data.providers,
        canRedoRevert: false,
        lastRevertedFiles: [],
      };
    }

    case "set_error":
      if (!action.error) return { ...state, error: null, loading: false };
      return {
        ...state,
        error: action.error,
        loading: false,
        connectionState: "disconnected",
        isStreaming: false,
        liveTools: [],
        retryBanner: null,
        pendingQueueCount: 0,
        messages: attachToolsAndClearStreaming(state.messages, settleRunningTools(state.liveTools)),
      };

    case "event_stream_failed": {
      const detail = action.error.trim() || "Unknown event stream error";
      const message = detail.startsWith("Event stream unavailable:") ? detail : `Event stream unavailable: ${detail}`;
      return {
        ...state,
        error: message,
        loading: false,
        connectionState: "disconnected",
        isStreaming: false,
        liveTools: [],
        retryBanner: null,
        pendingQueueCount: 0,
        messages: attachToolsAndClearStreaming(state.messages, settleRunningTools(state.liveTools)),
        extensionSnackbars: pushSnackbarState(state, { id: nextClientId("sb"), message, tone: "error" }),
      };
    }

    case "toggle_theme":
      return { ...state, theme: state.theme === "dark" ? "light" : "dark" };

    case "session_switched":
    case "session_created": {
      const { session } = action;
      const updateExisting = action.type === "session_switched" && state.sessions.some((s) => s.id === session.id);
      const sessions = updateExisting
        ? state.sessions.map((s) => (s.id === session.id ? session : s))
        : [session, ...state.sessions.filter((s) => s.id !== session.id)];
      return {
        ...state,
        ...resetWorkspaceEffects(),
        generation: String(BigInt(state.generation) + 1n),
        sessions,
        activeProjectId: session.projectId,
        activeSessionId: session.id,
        messages: action.messages,
        isStreaming: false,
        ignoreStaleTurnEvents: true,
        liveTools: [],
        retryBanner: null,
        pendingQueueCount: 0,
        canRedoRevert: false,
        lastRevertedFiles: [],
      };
    }

    case "session_renamed":
      return { ...state, sessions: state.sessions.map((s) => (s.id === action.session.id ? action.session : s)) };

    case "set_draft":
      return { ...state, draft: action.draft, composerEdit: state.composerEdit + 1, recall: { ...state.recall, index: null } };

    case "clear_composer":
      return { ...state, draft: "", attachments: [], recall: { ...state.recall, index: null } };

    case "restore_composer":
      if (action.generation !== undefined && action.generation !== state.generation) return state;
      return action.composerEdit !== state.composerEdit
        ? state
        : { ...state, draft: action.draft, attachments: action.attachments, recall: { ...state.recall, index: null } };

    case "recall_up": {
      const res = recallUp(state.recall, state.draft);
      return { ...state, draft: res.nextDraft, recall: res.recall, composerEdit: state.composerEdit + 1 };
    }

    case "recall_down": {
      const res = recallDown(state.recall, state.draft);
      return { ...state, draft: res.nextDraft, recall: res.recall, composerEdit: state.composerEdit + 1 };
    }

    case "add_attachment":
      return state.attachments.some((a) => a.filename === action.attachment.filename)
        ? state
        : { ...state, attachments: [...state.attachments, action.attachment], composerEdit: state.composerEdit + 1 };

    case "remove_attachment":
      return { ...state, attachments: state.attachments.filter((a) => a.filename !== action.filename), composerEdit: state.composerEdit + 1 };

    case "prompt_submitted": {
      const trimmed = action.message.content.trim();
      const nextHistory =
        trimmed && state.recall.history[state.recall.history.length - 1] !== trimmed
          ? [...state.recall.history.slice(-49), trimmed]
          : state.recall.history;
      return {
        ...state,
        messages: [...state.messages, action.message],
        isStreaming: true,
        ignoreStaleTurnEvents: false,
        draft: "",
        attachments: [],
        recall: { history: nextHistory, index: null, draftSnapshot: "" },
        canRedoRevert: false,
        lastRevertedFiles: [],
      };
    }

    case "prompt_failed": {
      if (action.generation !== undefined && action.generation !== state.generation) return state;
      const nowMs = Date.now();
      const filteredMessages = action.messageId ? state.messages.filter((m) => m.id !== action.messageId) : state.messages;
      return {
        ...state,
        isStreaming: false,
        liveTools: [],
        retryBanner: null,
        pendingQueueCount: 0,
        messages: filteredMessages.map((m) => finalizeMessageThinking(m, nowMs)),
        ...(action.composerEdit === state.composerEdit
          ? { draft: action.draft ?? state.draft, attachments: action.attachments ?? state.attachments }
          : {}),
      };
    }

    case "turn_aborted":
      return {
        ...state,
        isStreaming: false,
        retryBanner: null,
        pendingQueueCount: 0,
        liveTools: [],
        messages: attachToolsAndClearStreaming(state.messages, settleRunningTools(state.liveTools)),
      };

    case "model_selected":
      return { ...state, selectedModel: action.model, models: normalizeModels(state.models, action.model) };

    case "thinking_selected":
      return { ...state, thinkingLevel: action.level, thinkingLevels: normalizeThinkingLevels(state.thinkingLevels, action.level) };

    case "set_modal":
      return { ...state, modal: action.modal };

    case "providers_updated": {
      const baseModels = action.refreshedModels ?? state.models;
      const deletedId = action.deletedProviderId;
      const providerWasDeleted = Boolean(deletedId && !action.providers.some((p) => p.id === deletedId));
      const filteredBase = providerWasDeleted ? baseModels.filter((m) => m.provider !== deletedId) : baseModels;
      const remainingModels = collectModels(filteredBase, action.providers);
      const nextSelectedModel =
        providerWasDeleted && state.selectedModel.provider === deletedId
          ? (remainingModels[0] ?? FALLBACK_MODEL)
          : state.selectedModel;
      return {
        ...state,
        providers: action.providers,
        selectedModel: nextSelectedModel,
        models: normalizeModels(filteredBase, nextSelectedModel, action.providers),
      };
    }

    case "pi_event":
      return applyPiEvent(state, action.event);

    case "shift_extension_dialog":
      return { ...state, extensionDialogs: state.extensionDialogs.filter((d) => d.id !== action.dialogId) };

    case "push_snackbar":
      return { ...state, extensionSnackbars: pushSnackbarState(state, action.snackbar) };

    case "dismiss_snackbar":
      return { ...state, extensionSnackbars: state.extensionSnackbars.filter((s) => s.id !== action.id) };

    case "push_toast":
      return { ...state, extensionToasts: pushToastState(state, action.toast) };

    case "dismiss_toast":
      return { ...state, extensionToasts: state.extensionToasts.filter((t) => t.id !== action.id) };

    case "dismiss_widget":
      return { ...state, extensionWidgets: state.extensionWidgets.filter((w) => w.id !== action.id) };

    case "set_auto_compaction":
      return { ...state, autoCompactionEnabled: action.enabled };

    case "set_auto_retry":
      return { ...state, autoRetryEnabled: action.enabled };

    case "set_steering_mode":
      return { ...state, steeringMode: action.mode };

    case "set_follow_up_mode":
      return { ...state, followUpMode: action.mode };

    case "set_session_stats":
      return { ...state, sessionStats: action.stats };

    case "bash_started":
      return { ...state, bashRunning: true, bashOutput: `$ ${action.command}\n` };

    case "bash_finished": {
      const exitLabel = action.result.exitCode !== null ? `exit ${action.result.exitCode}` : "finished";
      const statusSuffix = action.result.cancelled ? " (cancelled)" : "";
      const bodyText = action.result.output.trim().length > 0 ? action.result.output : "(no output)";
      return {
        ...state,
        bashRunning: false,
        bashOutput: action.result.output,
        messages: [
          ...state.messages,
          {
            id: nextClientId("bash"),
            role: "system",
            content: `\`$ ${action.command}\` — ${exitLabel}${statusSuffix}\n\n\`\`\`\n${bodyText}\n\`\`\``,
            timestamp: nowTimeLabel(),
          },
        ],
      };
    }

    case "bash_aborted":
      return { ...state, bashRunning: false };

    case "open_settings_modal":
      return { ...state, settingsModalOpen: true, settingsModalTab: action.tab ?? state.settingsModalTab };

    case "close_settings_modal":
      return { ...state, settingsModalOpen: false };

    case "consume_editor_prefill":
      return { ...state, editorPrefillText: null };

    case "turn_reverted": {
      const hasSession = state.sessions.some((s) => s.id === action.session.id);
      const nextSessions = hasSession
        ? state.sessions.map((s) => (s.id === action.session.id ? action.session : s))
        : [action.session, ...state.sessions];
      return {
        ...state,
        sessions: nextSessions,
        activeProjectId: action.session.projectId || state.activeProjectId,
        activeSessionId: action.session.id,
        messages: action.messages,
        isStreaming: false,
        ignoreStaleTurnEvents: true,
        liveTools: [],
        retryBanner: null,
        pendingQueueCount: 0,
        canRedoRevert: action.canRedo,
        lastRevertedFiles: action.revertedFiles,
        editorPrefillText: action.restoredPrompt !== null ? action.restoredPrompt : state.editorPrefillText,
      };
    }

    case "revert_redone":
      return { ...state, canRedoRevert: false, lastRevertedFiles: [] };

    default: {
      const _exhaustive: never = action;
      return _exhaustive;
    }
  }
}

// ============================================================
// Unified Workspace Hook
// ============================================================

export function usePiWorkspace() {
  const [state, dispatch] = useReducer(piReducer, undefined, createInitialPiState);
  const [bootstrapNonce, setBootstrapNonce] = useState(0);

  const stateRef = useRef(state);
  stateRef.current = state;

  const providerRequestIdRef = useRef(0);
  const settingRequestIdsRef = useRef<Record<string, number>>({});
  const lastConfirmedSettingsRef = useRef<Record<string, unknown>>({});
  const submittingRef = useRef(false);
  const slashExecutingRef = useRef(false);
  const changingWorkspaceRef = useRef(false);

  // Sync dynamic MD3 tokens and persist theme preference whenever theme changes
  useEffect(() => {
    applyMd3Theme(state.theme);
    persistTheme(state.theme);
  }, [state.theme]);

  // Clear optimistic setting rollback cache on every workspace/session generation change
  useEffect(() => {
    lastConfirmedSettingsRef.current = {};
  }, [state.generation]);

  // Bootstrap workspace data + subscribe to Pi JSONL stdout events
  useEffect(() => {
    let active = true;
    let unlisten: (() => void) | null = null;
    dispatch({ type: "bootstrap_start" });

    void (async () => {
      try {
        const fn = tauriApi.isDesktop()
          ? await tauriApi.listenWorkspaceEvents((event) => {
              if (!active) return;
              if (event.kind === "workspace" && event.generation !== stateRef.current.generation) {
                lastConfirmedSettingsRef.current = {};
              }
              dispatch({ type: "workspace_event", event });
            })
          : await tauriApi.listenPiEvents((event) => {
              if (active) dispatch({ type: "pi_event", event });
            });
        if (active) unlisten = fn;
        else { fn(); return; }
      } catch (err: unknown) {
        if (active) dispatch({ type: "event_stream_failed", error: formatErrorMessage(err) });
        return;
      }

      try {
        const data = await tauriApi.bootstrapPiWorkspace("0");
        if (!active || !data) return;
        lastConfirmedSettingsRef.current = {};
        dispatch({ type: "bootstrap_loaded", data });
      } catch (err: unknown) {
        if (active) dispatch({ type: "set_error", error: formatErrorMessage(err) });
      }
    })();

    return () => {
      active = false;
      unlisten?.();
    };
  }, [bootstrapNonce]);

  const notify = useCallback((message: string, tone: "info" | "error" = "info") => {
    dispatch({ type: "push_snackbar", snackbar: { id: nextClientId("sb"), message, tone } });
  }, []);

  const pushToast = useCallback((message: string, notifyType: ExtensionToastItem["notifyType"] = "info") => {
    dispatch({
      type: "push_toast",
      toast: { id: nextClientId("toast"), message, notifyType, timestamp: nowTimeLabel() },
    });
  }, []);

  const retryBootstrap = useCallback(() => setBootstrapNonce((n) => n + 1), []);

  const hydrateBootstrap = useCallback((data: PiBootstrapData) => {
    lastConfirmedSettingsRef.current = {};
    dispatch({ type: "bootstrap_loaded", data });
  }, []);

  const runGuardedOp = useCallback(async (errorPrefix: string, op: (gen: string) => Promise<void>) => {
    try {
      await op(stateRef.current.generation);
    } catch (err: unknown) {
      notify(`${errorPrefix}: ${formatErrorMessage(err)}`, "error");
    }
  }, [notify]);

  const runWorkspaceOp = useCallback(async (errorPrefix: string, op: (gen: string) => Promise<void>) => {
    if (changingWorkspaceRef.current || (submittingRef.current && !slashExecutingRef.current) || stateRef.current.isStreaming) {
      notify("Wait for the current chat operation to finish.", "error");
      return;
    }
    changingWorkspaceRef.current = true;
    try {
      await op(stateRef.current.generation);
    } catch (err: unknown) {
      notify(`${errorPrefix}: ${formatErrorMessage(err)}`, "error");
    } finally {
      changingWorkspaceRef.current = false;
    }
  }, [notify]);

  const selectProject = useCallback(
    (pathOrId: string) => runWorkspaceOp("Failed to switch project", async (gen) => {
      const targetPath = stateRef.current.projects.find((p) => p.path === pathOrId || p.id === pathOrId)?.path ?? pathOrId;
      const data = await tauriApi.piSwitchProject(targetPath, gen);
      if (data) hydrateBootstrap(data);
    }),
    [hydrateBootstrap, runWorkspaceOp]
  );

  const addProject = useCallback(
    (path: string) => runWorkspaceOp("Failed to add project", async (gen) => {
      const trimmed = path.trim();
      if (!trimmed) return;
      const data = await tauriApi.piAddProject(trimmed, gen);
      if (data) hydrateBootstrap(data);
      notify(`Added project "${trimmed}"`);
    }),
    [hydrateBootstrap, notify, runWorkspaceOp]
  );

  const pickAndAddProject = useCallback(
    () => runGuardedOp("Failed to pick project folder", async () => {
      const picked = await tauriApi.piPickProjectFolder();
      if (picked) await addProject(picked);
    }),
    [addProject, runGuardedOp]
  );

  const removeProject = useCallback(
    (path: string) => runWorkspaceOp("Failed to remove project", async (gen) => {
      const trimmed = path.trim();
      if (!trimmed) return;
      const data = await tauriApi.piRemoveProject(trimmed, gen);
      if (data) hydrateBootstrap(data);
      notify(`Removed project "${trimmed}"`);
    }),
    [hydrateBootstrap, notify, runWorkspaceOp]
  );

  const activateSession = useCallback(async (
    type: "session_switched" | "session_created",
    result: SessionWithMessages
  ) => {
    lastConfirmedSettingsRef.current = {};
    if (result.session.projectId !== stateRef.current.activeProjectId) {
      const data = await tauriApi.bootstrapPiWorkspace().catch(() => null);
      if (data?.activeProjectId === result.session.projectId && data.activeSessionId === result.session.id) {
        hydrateBootstrap(data);
      }
    }
    dispatch({ type, ...result });
  }, [hydrateBootstrap]);

  const switchSession = useCallback(
    (session: PiSessionSummary) => runWorkspaceOp("Failed to switch session", async (gen) => {
      const result = await tauriApi.switchSession(session, gen);
      if (result && !tauriApi.isDesktop()) await activateSession("session_switched", result);
    }),
    [activateSession, runWorkspaceOp]
  );

  const createSession = useCallback(
    (projectPathOrId?: string) => runWorkspaceOp("Failed to create session", async (gen) => {
      const current = stateRef.current;
      const project = current.projects.find((p) => p.path === projectPathOrId || p.id === (projectPathOrId ?? current.activeProjectId));
      if (!project) throw new Error("Select a project first.");
      const result = await tauriApi.newSession(project.id, undefined, gen);
      if (result && !tauriApi.isDesktop()) await activateSession("session_created", result);
    }),
    [activateSession, runWorkspaceOp]
  );

  const renameSession = useCallback(
    (sessionId: string, name: string) => runWorkspaceOp("Failed to rename session", async (gen) => {
      const session = stateRef.current.sessions.find((entry) => entry.id === sessionId);
      if (!session) throw new Error("The selected chat is unavailable.");
      const updated = await tauriApi.renameSession(session, name, gen);
      if (updated) dispatch({ type: "session_renamed", session: updated });
    }),
    [runWorkspaceOp]
  );

  const archiveSession = useCallback(
    (sessionId: string, archived: boolean) => runWorkspaceOp(`Failed to ${archived ? "archive" : "restore"} chat`, async (gen) => {
      const data = await tauriApi.piArchiveSession(sessionId, archived, gen);
      if (data) hydrateBootstrap(data);
      pushToast(archived ? "Chat archived." : "Chat restored.");
    }),
    [hydrateBootstrap, pushToast, runWorkspaceOp]
  );

  const deleteSession = useCallback(
    (sessionId: string) => runWorkspaceOp("Failed to delete chat", async (gen) => {
      const data = await tauriApi.piDeleteSession(sessionId, gen);
      if (data) hydrateBootstrap(data);
      pushToast("Chat deleted.");
    }),
    [hydrateBootstrap, pushToast, runWorkspaceOp]
  );

  const loadWorkspaceModal = useCallback(
    async (name: string, load: (generation: string) => Promise<ActiveModal>) => {
      const generation = stateRef.current.generation;
      try {
        dispatch({ type: "workspace_modal", generation, modal: await load(generation) });
      } catch (err: unknown) {
        dispatch({
          type: "workspace_modal",
          generation,
          snackbar: { id: nextClientId("sb"), message: `Failed to load ${name}: ${formatErrorMessage(err)}`, tone: "error" },
        });
      }
    },
    []
  );

  const openHistoryTree = useCallback(() => loadWorkspaceModal("history tree", async (gen) => ({
    kind: "history_tree", nodes: await tauriApi.getHistoryTree(gen),
  })), [loadWorkspaceModal]);

  const openForkModal = useCallback(() => loadWorkspaceModal("fork points", async (gen) => ({
    kind: "fork", candidates: await tauriApi.getForkCandidates(gen),
  })), [loadWorkspaceModal]);

  const openProvidersModal = useCallback(() => dispatch({ type: "set_modal", modal: { kind: "providers" } }), []);
  const closeModal = useCallback(() => dispatch({ type: "set_modal", modal: { kind: "none" } }), []);

  const forkAtEntry = useCallback(
    (entryId: string) => runWorkspaceOp("Failed to fork session", async (gen) => {
      const result = await tauriApi.forkSession(entryId, gen);
      if (result) dispatch({ type: "session_created", ...result });
      notify(result ? `Forked session "${result.session.name}"` : "Forked session.");
    }),
    [notify, runWorkspaceOp]
  );

  const cloneCurrentSession = useCallback(
    () => runWorkspaceOp("Failed to clone session", async (gen) => {
      const result = await tauriApi.cloneSession(undefined, gen);
      if (result) dispatch({ type: "session_created", ...result });
      notify(result ? `Cloned session "${result.session.name}"` : "Cloned session.");
    }),
    [notify, runWorkspaceOp]
  );

  const exportSessionHtml = useCallback(
    () => runGuardedOp("Failed to export HTML", async (gen) => {
      const exported = await tauriApi.exportSessionHtml(undefined, gen);
      if (!tauriApi.isDesktop() && typeof document !== "undefined") {
        const url = URL.createObjectURL(new Blob([exported.html], { type: "text/html;charset=utf-8" }));
        const link = document.createElement("a");
        link.href = url;
        link.download = `${stateRef.current.activeSessionId || "pi-session"}.html`;
        link.click();
        URL.revokeObjectURL(url);
      }
      notify(`Exported HTML to ${exported.path}`);
    }),
    [notify, runGuardedOp]
  );

  const compactSession = useCallback(
    (customInstructions?: string) => runGuardedOp("Failed to compact session", async (gen) => {
      await tauriApi.compactSession(customInstructions, gen);
      notify("Compacted session context.");
    }),
    [notify, runGuardedOp]
  );

  const runBash = useCallback(async (command: string, excludeFromContext = false) => {
    const trimmed = command.trim();
    if (!trimmed) return;
    const generation = stateRef.current.generation;
    const preview = !tauriApi.isDesktop();
    if (preview) dispatch({ type: "workspace_event", event: { kind: "bash_started", generation, payload: trimmed } });
    try {
      const response = await tauriApi.piBash(trimmed, excludeFromContext, generation);
      if (preview && response) {
        dispatch({ type: "workspace_event", event: { kind: "bash_finished", generation, payload: { command: trimmed, response } } });
      }
    } catch (err: unknown) {
      if (preview) dispatch({ type: "workspace_event", event: { kind: "bash_aborted", generation } });
      notify(`Bash execution failed: ${formatErrorMessage(err)}`, "error");
    }
  }, [notify]);

  const abortBash = useCallback(async () => {
    const gen = stateRef.current.generation;
    try {
      await tauriApi.piAbortBash(gen);
    } catch (err: unknown) {
      if (stateRef.current.generation !== gen) return;
      notify(`Failed to abort bash: ${formatErrorMessage(err)}`, "error");
    } finally {
      if (stateRef.current.generation === gen) dispatch({ type: "bash_aborted" });
    }
  }, [notify]);

  const refreshSessionStats = useCallback(async () => {
    const gen = stateRef.current.generation;
    try {
      const stats = await tauriApi.piGetSessionStats(gen);
      if (stateRef.current.generation !== gen) return;
      dispatch({ type: "set_session_stats", stats });
    } catch (err: unknown) {
      if (stateRef.current.generation !== gen) return;
      notify(`Failed to load session stats: ${formatErrorMessage(err)}`, "error");
    }
  }, [notify]);

  const updateOptimisticSetting = useCallback(
    async <T,>(
      key: string,
      value: T,
      readCurrent: () => T,
      apply: (next: T) => void,
      persist: (next: T, gen: string) => Promise<T | void>,
      label: string
    ): Promise<boolean> => {
      const gen = stateRef.current.generation;
      if (!(key in lastConfirmedSettingsRef.current)) {
        lastConfirmedSettingsRef.current[key] = readCurrent();
      }
      const reqId = (settingRequestIdsRef.current[key] ?? 0) + 1;
      settingRequestIdsRef.current[key] = reqId;
      apply(value);
      try {
        const confirmed = await persist(value, gen);
        if (stateRef.current.generation !== gen || reqId !== settingRequestIdsRef.current[key]) return false;
        const resolved = confirmed !== undefined ? confirmed : value;
        lastConfirmedSettingsRef.current[key] = resolved;
        if (confirmed !== undefined) apply(confirmed);
        return true;
      } catch (err: unknown) {
        if (stateRef.current.generation !== gen || reqId !== settingRequestIdsRef.current[key]) return false;
        apply(lastConfirmedSettingsRef.current[key] as T);
        notify(`Failed to update ${label}: ${formatErrorMessage(err)}`, "error");
        return false;
      }
    },
    [notify]
  );

  const setAutoCompaction = useCallback(
    (enabled: boolean) => updateOptimisticSetting("autoCompaction", enabled, () => stateRef.current.autoCompactionEnabled, (v) => dispatch({ type: "set_auto_compaction", enabled: v }), tauriApi.piSetAutoCompaction, "auto-compaction"),
    [updateOptimisticSetting]
  );

  const setAutoRetry = useCallback(
    (enabled: boolean) => updateOptimisticSetting("autoRetry", enabled, () => stateRef.current.autoRetryEnabled, (v) => dispatch({ type: "set_auto_retry", enabled: v }), tauriApi.piSetAutoRetry, "auto-retry"),
    [updateOptimisticSetting]
  );

  const setSteeringMode = useCallback(
    (mode: PiQueueMode) => updateOptimisticSetting("steeringMode", mode, () => stateRef.current.steeringMode, (v) => dispatch({ type: "set_steering_mode", mode: v }), tauriApi.piSetSteeringMode, "steering mode"),
    [updateOptimisticSetting]
  );

  const setFollowUpMode = useCallback(
    (mode: PiQueueMode) => updateOptimisticSetting("followUpMode", mode, () => stateRef.current.followUpMode, (v) => dispatch({ type: "set_follow_up_mode", mode: v }), tauriApi.piSetFollowUpMode, "follow-up mode"),
    [updateOptimisticSetting]
  );

  const selectModel = useCallback(
    (provider: string, modelId: string) => {
      const optimistic = stateRef.current.models.find((m) => m.provider === provider && m.modelId === modelId) ?? { provider, modelId, label: modelId };
      return updateOptimisticSetting(
        "model",
        optimistic,
        () => stateRef.current.selectedModel,
        (model) => dispatch({ type: "model_selected", model }),
        (m, gen) => tauriApi.setModel(m.provider, m.modelId, gen),
        "model"
      );
    },
    [updateOptimisticSetting]
  );

  const selectThinkingLevel = useCallback(
    (level: ThinkingLevel) =>
      updateOptimisticSetting(
        "thinkingLevel",
        level,
        () => stateRef.current.thinkingLevel,
        (next) => dispatch({ type: "thinking_selected", level: next }),
        tauriApi.setThinkingLevel,
        "thinking level"
      ),
    [updateOptimisticSetting]
  );

  const cycleModel = useCallback(async () => {
    const gen = stateRef.current.generation;
    const reqId = (settingRequestIdsRef.current["model"] ?? 0) + 1;
    settingRequestIdsRef.current["model"] = reqId;
    try {
      const cycled = await tauriApi.piCycleModel(gen);
      if (stateRef.current.generation !== gen || reqId !== settingRequestIdsRef.current["model"]) return;
      const current = stateRef.current;
      const resolution = resolveCycledModel(current.models, current.selectedModel, cycled);
      if (resolution.kind === "cycled") {
        lastConfirmedSettingsRef.current["model"] = resolution.model;
        dispatch({ type: "model_selected", model: resolution.model });
        if (resolution.thinkingLevel) {
          settingRequestIdsRef.current["thinkingLevel"] = (settingRequestIdsRef.current["thinkingLevel"] ?? 0) + 1;
          lastConfirmedSettingsRef.current["thinkingLevel"] = resolution.thinkingLevel;
          dispatch({ type: "thinking_selected", level: resolution.thinkingLevel });
        }
        pushToast(`Switched model to ${resolution.model.label}`);
      } else if (resolution.kind === "fallback_set_model") {
        if (await selectModel(resolution.model.provider, resolution.model.modelId)) {
          pushToast(`Switched model to ${resolution.model.label}`);
        }
      } else {
        pushToast("Only one model is configured. Add more models in Provider Settings.", "warning");
      }
    } catch (err: unknown) {
      if (stateRef.current.generation === gen && reqId === settingRequestIdsRef.current["model"]) {
        notify(`Failed to cycle model: ${formatErrorMessage(err)}`, "error");
      }
    }
  }, [notify, pushToast, selectModel]);

  const cycleThinkingLevel = useCallback(async () => {
    const gen = stateRef.current.generation;
    const reqId = (settingRequestIdsRef.current["thinkingLevel"] ?? 0) + 1;
    settingRequestIdsRef.current["thinkingLevel"] = reqId;
    try {
      const cycled = await tauriApi.piCycleThinkingLevel(gen);
      if (stateRef.current.generation !== gen || reqId !== settingRequestIdsRef.current["thinkingLevel"]) return;
      const current = stateRef.current;
      const resolution = resolveCycledThinkingLevel(current.thinkingLevels, current.thinkingLevel, cycled);
      if (resolution.kind === "cycled") {
        lastConfirmedSettingsRef.current["thinkingLevel"] = resolution.level;
        dispatch({ type: "thinking_selected", level: resolution.level });
        pushToast(`Thinking level set to ${resolution.level}`);
      } else if (resolution.kind === "fallback_set_thinking") {
        if (await selectThinkingLevel(resolution.level)) {
          pushToast(`Thinking level set to ${resolution.level}`);
        }
      }
    } catch (err: unknown) {
      if (stateRef.current.generation === gen && reqId === settingRequestIdsRef.current["thinkingLevel"]) {
        notify(`Failed to cycle thinking level: ${formatErrorMessage(err)}`, "error");
      }
    }
  }, [notify, pushToast, selectThinkingLevel]);

  const revertTurn = useCallback(
    (entryId: string, revertCode: boolean, fallbackPromptText?: string, userTurnIndex?: number) =>
      runWorkspaceOp("Failed to revert turn", async (gen) => {
        const resolvedIdx =
          userTurnIndex !== undefined
            ? userTurnIndex
            : (() => {
                const idx = stateRef.current.messages.filter((m) => m.role === "user").findIndex((m) => m.id === entryId);
                return idx >= 0 ? idx : undefined;
              })();
        const result = await tauriApi.piRevertTurn(entryId, revertCode, resolvedIdx, fallbackPromptText, gen);
        if ("session" in result) {
          dispatch({ ...result, type: "turn_reverted", restoredPrompt: result.restoredPrompt ?? fallbackPromptText ?? null });
        }
        if (result.codeRevertNote) {
          pushToast(result.codeRevertNote, "warning");
        } else if (result.codeReverted) {
          const count = result.revertedFiles.length;
          pushToast(count === 1 ? "Reverted chat and 1 file." : `Reverted chat and ${count} files.`);
        } else {
          pushToast("Reverted chat only.");
        }
      }),
    [pushToast, runWorkspaceOp]
  );

  const redoRevert = useCallback(
    () => runWorkspaceOp("Failed to restore reverted files", async (gen) => {
      const result = await tauriApi.piRedoRevert(gen);
      if (!tauriApi.isDesktop()) dispatch({ type: "revert_redone" });
      const count = result.restoredFiles.length;
      pushToast(count === 1 ? "Restored 1 reverted file." : `Restored ${count} reverted files.`);
    }),
    [pushToast, runWorkspaceOp]
  );

  const copyToClipboard = useCallback(
    (loadText: (gen: string) => Promise<string | null> | string | null, emptyMsg: string, successMsg: string, errorPrefix: string) =>
      runGuardedOp(errorPrefix, async (gen) => {
        const text = await loadText(gen);
        if (!text?.trim()) { pushToast(emptyMsg, "warning"); return; }
        if (typeof navigator !== "undefined" && navigator.clipboard?.writeText) {
          await navigator.clipboard.writeText(text);
          pushToast(successMsg);
        } else {
          pushToast("Clipboard API unavailable in this environment.", "warning");
        }
      }),
    [pushToast, runGuardedOp]
  );

  const copyFullChat = useCallback(
    () => copyToClipboard(() => formatChatTranscriptMarkdown(stateRef.current.messages), "No messages available to copy.", "Copied full chat to clipboard.", "Failed to copy chat"),
    [copyToClipboard]
  );

  const copyLastAssistantText = useCallback(
    () => copyToClipboard((gen) => tauriApi.piGetLastAssistantText(gen), "No assistant response available to copy.", "Copied last assistant response to clipboard.", "Failed to copy response"),
    [copyToClipboard]
  );

  const openSettingsModal = useCallback((tab?: SettingsModalTab) => {
    dispatch({ type: "open_settings_modal", tab });
    if (tab === "stats") void refreshSessionStats();
  }, [refreshSessionStats]);

  const closeSettingsModal = useCallback(() => dispatch({ type: "close_settings_modal" }), []);
  const dismissToast = useCallback((id: string) => dispatch({ type: "dismiss_toast", id }), []);

  const consumeEditorPrefill = useCallback((): string | null => {
    const current = stateRef.current.editorPrefillText;
    if (current !== null) dispatch({ type: "consume_editor_prefill" });
    return current;
  }, []);

  const submitQueuedPrompt = useCallback(
    async (send: (text: string, attachments: readonly PendingAttachment[], gen: string) => Promise<void>, errorPrefix: string) => {
      if (submittingRef.current || changingWorkspaceRef.current) return;
      const { draft: prevDraft, attachments: prevAttachments, composerEdit, generation: gen } = stateRef.current;
      const text = prevDraft.trim();
      if (!text) return;
      submittingRef.current = true;
      dispatch({ type: "clear_composer" });
      try {
        await send(text, prevAttachments, gen);
      } catch (err: unknown) {
        dispatch({ type: "restore_composer", generation: gen, composerEdit, draft: prevDraft, attachments: prevAttachments });
        if (stateRef.current.generation === gen) {
          notify(`${errorPrefix}: ${formatErrorMessage(err)}`, "error");
        }
      } finally {
        submittingRef.current = false;
      }
    },
    [notify]
  );

  const steerPrompt = useCallback(() => submitQueuedPrompt(tauriApi.steer, "Failed to send steering instruction"), [submitQueuedPrompt]);
  const followUpPrompt = useCallback(() => submitQueuedPrompt(tauriApi.followUp, "Failed to queue follow-up"), [submitQueuedPrompt]);
  const clearQueue = useCallback(() => runGuardedOp("Failed to clear queue", tauriApi.clearQueue), [runGuardedOp]);

  const abortTurn = useCallback(async () => {
    const gen = stateRef.current.generation;
    try {
      if (stateRef.current.retryBanner) {
        const results = await Promise.allSettled([tauriApi.abort(gen), tauriApi.abortRetry(gen)]);
        const rejected = results.find((r): r is PromiseRejectedResult => r.status === "rejected");
        if (rejected && stateRef.current.generation === gen) {
          notify(`Failed to abort turn: ${formatErrorMessage(rejected.reason)}`, "error");
        }
      } else {
        await tauriApi.abort(gen);
      }
    } catch (err: unknown) {
      if (stateRef.current.generation === gen) {
        notify(`Failed to abort turn: ${formatErrorMessage(err)}`, "error");
      }
    } finally {
      if (!tauriApi.isDesktop() && stateRef.current.generation === gen) {
        dispatch({ type: "turn_aborted" });
      }
    }
  }, [notify]);

  const abortRetry = useCallback(async () => {
    const gen = stateRef.current.generation;
    try {
      await tauriApi.abortRetry(gen);
    } catch (err: unknown) {
      if (stateRef.current.generation === gen) {
        notify(`Failed to cancel retry: ${formatErrorMessage(err)}`, "error");
      }
    } finally {
      if (!tauriApi.isDesktop() && stateRef.current.generation === gen) {
        dispatch({ type: "turn_aborted" });
      }
    }
  }, [notify]);

  const sendPrompt = useCallback(async () => {
    if (submittingRef.current || stateRef.current.isStreaming) return;
    if (changingWorkspaceRef.current) {
      notify("Wait for the current chat operation to finish.", "error");
      return;
    }
    const { draft: prevDraft, attachments, composerEdit, generation: gen } = stateRef.current;
    const text = prevDraft.trim();
    if (!text && attachments.length === 0) return;

    const bashInvocation = parseBashPrefix(text);
    if (bashInvocation) {
      submittingRef.current = true;
      dispatch({ type: "set_draft", draft: "" });
      try {
        await runBash(bashInvocation.command, bashInvocation.excludeFromContext);
      } finally {
        submittingRef.current = false;
      }
      return;
    }

    const slashInvocation = parseBuiltinSlashInvocation(text);
    if (slashInvocation) {
      submittingRef.current = true;
      slashExecutingRef.current = true;
      dispatch({ type: "set_draft", draft: "" });
      try {
        switch (slashInvocation.command) {
          case "new": await createSession(); return;
          case "name": {
            const title = slashInvocation.args.trim();
            if (!title) { pushToast("Usage: /name <title>", "warning"); return; }
            if (stateRef.current.activeSessionId) await renameSession(stateRef.current.activeSessionId, title);
            return;
          }
          case "compact": await compactSession(slashInvocation.args || undefined); return;
          case "fork": await openForkModal(); return;
          case "tree": await openHistoryTree(); return;
          case "export": await exportSessionHtml(); return;
          case "session": openSettingsModal("stats"); return;
          case "copy": await copyLastAssistantText(); return;
          case "model": {
            const arg = slashInvocation.args.trim().toLowerCase();
            if (!arg) { await cycleModel(); return; }
            const matched = stateRef.current.models.find(
              (m) =>
                m.modelId.toLowerCase() === arg ||
                m.label.toLowerCase() === arg ||
                `${m.provider}/${m.modelId}`.toLowerCase() === arg ||
                m.modelId.toLowerCase().includes(arg) ||
                m.label.toLowerCase().includes(arg)
            );
            if (matched) await selectModel(matched.provider, matched.modelId);
            else pushToast(`No model matching "${slashInvocation.args.trim()}".`, "warning");
            return;
          }
          case "thinking": {
            const arg = slashInvocation.args.trim().toLowerCase();
            if (!arg) { await cycleThinkingLevel(); return; }
            if (isThinkingLevel(arg)) await selectThinkingLevel(arg);
            else pushToast(`Invalid thinking level "${slashInvocation.args.trim()}". Use off, minimal, low, medium, high, or xhigh.`, "warning");
            return;
          }
          case "settings": openSettingsModal("behavior"); return;
          default: {
            const _exhaustive: never = slashInvocation.command;
            return _exhaustive;
          }
        }
      } finally {
        slashExecutingRef.current = false;
        submittingRef.current = false;
      }
    }

    submittingRef.current = true;
    const optimisticMsg: PiChatMessage = {
      id: nextClientId("local"),
      role: "user",
      content: text,
      timestamp: nowTimeLabel(),
      attachments: attachments.length > 0 ? attachments : undefined,
    };
    dispatch({ type: "prompt_submitted", message: optimisticMsg });
    try {
      await tauriApi.sendPrompt(
        text,
        attachments,
        { projectId: stateRef.current.activeProjectId, sessionId: stateRef.current.activeSessionId },
        gen
      );
    } catch (err: unknown) {
      dispatch({ type: "prompt_failed", generation: gen, messageId: optimisticMsg.id, composerEdit, draft: prevDraft, attachments });
      if (stateRef.current.generation === gen) {
        notify(`Failed to send prompt: ${formatErrorMessage(err)}`, "error");
      }
    } finally {
      submittingRef.current = false;
    }
  }, [
    runBash, createSession, renameSession, compactSession, openForkModal, openHistoryTree,
    exportSessionHtml, openSettingsModal, copyLastAssistantText, cycleModel, selectModel,
    cycleThinkingLevel, selectThinkingLevel, pushToast, notify,
  ]);

  const mutateProvider = useCallback(
    async (mutate: () => Promise<unknown>, successMsg: string, errorPrefix: string, deletedProviderId?: string) => {
      const reqId = ++providerRequestIdRef.current;
      try {
        await mutate();
        const [list, refreshed] = await Promise.all([
          tauriApi.listProviders(),
          tauriApi.isDesktop() ? null : tauriApi.bootstrapPiWorkspace().catch(() => null),
        ]);
        if (reqId === providerRequestIdRef.current) {
          if (deletedProviderId && !list.some((p) => p.id === deletedProviderId)) {
            const cached = lastConfirmedSettingsRef.current["model"] as ModelOption | undefined;
            if (cached?.provider === deletedProviderId) delete lastConfirmedSettingsRef.current["model"];
          }
          dispatch({ type: "providers_updated", providers: list, refreshedModels: refreshed?.models, deletedProviderId });
          notify(successMsg);
        }
      } catch (err: unknown) {
        if (reqId === providerRequestIdRef.current) notify(`${errorPrefix}: ${formatErrorMessage(err)}`, "error");
        throw err;
      }
    },
    [notify]
  );

  const upsertProvider = useCallback(
    (input: ProviderProfileInput) => mutateProvider(() => tauriApi.upsertProvider(input), `Saved provider "${input.name}"`, "Failed to save provider"),
    [mutateProvider]
  );

  const deleteProvider = useCallback(
    (id: string) => mutateProvider(() => tauriApi.deleteProvider(id), `Deleted provider "${id}"`, "Failed to delete provider", id),
    [mutateProvider]
  );

  const respondExtensionDialog = useCallback(
    async (dialogId: string, answer: ExtensionUiAnswer) => {
      const gen = stateRef.current.generation;
      try {
        await tauriApi.respondExtensionUi(dialogId, answer, gen);
      } catch (err: unknown) {
        notify(`Failed to send dialog response: ${formatErrorMessage(err)}`, "error");
      } finally {
        dispatch({ type: "shift_extension_dialog", dialogId });
      }
    },
    [notify]
  );

  const projectSessions = useMemo(
    () => (state.activeProjectId ? state.sessions.filter((s) => s.projectId === state.activeProjectId) : state.sessions),
    [state.sessions, state.activeProjectId]
  );

  const activeSession = useMemo(
    () => state.sessions.find((s) => s.id === state.activeSessionId) ?? null,
    [state.sessions, state.activeSessionId]
  );

  return {
    state,
    projectSessions,
    activeSession,
    actions: {
      toggleTheme: () => dispatch({ type: "toggle_theme" }),
      retryBootstrap,
      selectProject,
      pickAndAddProject,
      addProject,
      removeProject,
      switchSession,
      createSession,
      renameSession,
      archiveSession,
      deleteSession,
      openHistoryTree,
      openForkModal,
      openProvidersModal,
      closeModal,
      forkAtEntry,
      cloneCurrentSession,
      exportSessionHtml,
      compactSession,
      setDraft: (draft: string) => dispatch({ type: "set_draft", draft }),
      recallUp: () => dispatch({ type: "recall_up" }),
      recallDown: () => dispatch({ type: "recall_down" }),
      addAttachment: (attachment: PendingAttachment) => dispatch({ type: "add_attachment", attachment }),
      removeAttachment: (filename: string) => dispatch({ type: "remove_attachment", filename }),
      sendPrompt,
      steerPrompt,
      followUpPrompt,
      clearQueue,
      abortTurn,
      abortRetry,
      selectModel,
      selectThinkingLevel,
      upsertProvider,
      deleteProvider,
      respondExtensionDialog,
      runBash,
      abortBash,
      refreshSessionStats,
      setAutoCompaction,
      setAutoRetry,
      setSteeringMode,
      setFollowUpMode,
      cycleModel,
      cycleThinkingLevel,
      revertTurn,
      redoRevert,
      copyFullChat,
      copyLastAssistantText,
      notify,
      dismissToast,
      openSettingsModal,
      closeSettingsModal,
      consumeEditorPrefill,
      dismissSnackbar: (id: string) => dispatch({ type: "dismiss_snackbar", id }),
      dismissWidget: (id: string) => dispatch({ type: "dismiss_widget", id }),
    },
  };
}
