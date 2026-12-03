import {
  DEFAULT_UI_SETTINGS,
  isThinkingDisplayMode,
  isThinkingLevel,
  modelKey,
  type DialogKind,
  type ExtensionToastItem,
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
  type PublicProviderProfile,
  type SessionSettingsTab,
  type SlashOrSkillCommand,
  type ThinkingDisplayMode,
  type ThinkingLevel,
  type UiSettings,
} from "../types/pi";
import type { SubagentStatus } from "../types/verity";
import { detectPreferredTheme, type ThemeMode } from "../theme/md3";
import { isRecord } from "../types/delegation";

declare module "../types/pi" {
  interface PiChatMessage {
    readonly queuedKind?: "steer" | "followUp";
  }
}

// ============================================================
// Pure State Types
// ============================================================

export interface SessionBuffer {
  readonly messages: readonly PiChatMessage[];
  readonly isStreaming: boolean;
  readonly liveTools: readonly PiToolCallState[];
  readonly retryBanner: RetryBannerState | null;
  readonly pendingQueueCount: number;
}

export function displaySessionName(name?: string | null): string {
  const trimmed = (name ?? "").trim();
  if (!trimmed || trimmed === "Current session") return "Untitled";
  return trimmed;
}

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

export type SettingsModalTab = SessionSettingsTab;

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


export type WorkspaceTab =
  | { readonly kind: "main"; readonly sessionId: string; readonly title: string }
  | {
      readonly kind: "subagent";
      readonly taskId: string;
      readonly parentSessionId: string;
      readonly title: string;
      readonly status: SubagentStatus;
    };

export function mainTabId(sessionId: string): string {
  return `main:${sessionId}`;
}

export function subagentTabId(taskId: string): string {
  return `subagent:${taskId}`;
}

export function workspaceTabId(tab: WorkspaceTab): string {
  return tab.kind === "main" ? mainTabId(tab.sessionId) : subagentTabId(tab.taskId);
}

export function isThinkingExpanded(
  mode: ThinkingDisplayMode,
  overrides: Readonly<Record<string, boolean>>,
  messageId: string
): boolean {
  return overrides[messageId] ?? (mode === "verbose");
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
  readonly thinkingDisplayMode: ThinkingDisplayMode;
  readonly autoBackgroundAfterSecs: number;
  readonly thinkingExpandedOverrides: Readonly<Record<string, boolean>>;
  readonly openTabs: readonly WorkspaceTab[];
  readonly activeTabId: string;
  readonly sessionBuffers: Readonly<Record<string, SessionBuffer>>;
  readonly streamingSessionIds: readonly string[];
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
export function nextClientId(prefix: string): string {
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

export function persistTheme(theme: ThemeMode): void {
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

export function formatErrorMessage(err: unknown): string {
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
    thinkingDisplayMode: DEFAULT_UI_SETTINGS.thinkingDisplayMode,
    autoBackgroundAfterSecs: DEFAULT_UI_SETTINGS.autoBackgroundAfterSecs,
    thinkingExpandedOverrides: {},
    openTabs: [],
    activeTabId: "",
    sessionBuffers: {},
    streamingSessionIds: [],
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
  | { readonly type: "queued_prompt_submitted"; readonly message: PiChatMessage }
  | { readonly type: "queued_prompt_failed"; readonly generation?: string; readonly composerEdit: number; readonly messageId: string; readonly draft: string; readonly attachments: readonly PendingAttachment[] }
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
  | { readonly type: "revert_redone" }
  | { readonly type: "set_ui_settings"; readonly settings: Partial<UiSettings> }
  | { readonly type: "toggle_thinking_expanded"; readonly messageId: string }
  | {
      readonly type: "open_subagent_tab";
      readonly taskId: string;
      readonly parentSessionId: string;
      readonly title: string;
      readonly status: SubagentStatus;
    }
  | { readonly type: "select_tab"; readonly tabId: string }
  | { readonly type: "close_tab"; readonly tabId: string }
  | { readonly type: "close_session_subagent_tabs"; readonly sessionId: string };

export function nowTimeLabel(): string {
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

export function applyPiEvent(state: PiWorkspaceState, event: PiUiEvent): PiWorkspaceState {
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
      if (event.role === "user") {
        const userText = (event.text ?? "").trim();
        if (!userText) return state;
        const incomingId = event.message_id;
        if (incomingId && state.messages.some((m) => m.id === incomingId)) {
          return state;
        }
        // Deduplicate against recent optimistic or queued user messages with identical text.
        for (let i = state.messages.length - 1; i >= 0; i -= 1) {
          const msg = state.messages[i];
          if (msg.role !== "user") continue;
          if (msg.content.trim() === userText) {
            if (msg.queuedKind !== undefined) {
              return {
                ...state,
                messages: state.messages.map((m, idx) =>
                  idx === i ? { ...m, queuedKind: undefined } : m
                ),
              };
            }
            return state;
          }
          // Stop scanning once we pass the most recent non-queued user message.
          if (msg.queuedKind === undefined) break;
        }
        return {
          ...state,
          messages: [
            ...state.messages,
            {
              id: incomingId ?? nextClientId("user"),
              role: "user",
              content: userText,
              timestamp: nowTimeLabel(),
            },
          ],
        };
      }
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
      return {
        ...state,
        sessions: state.sessions.map((s) => (s.id === targetId ? { ...s, name: nextName } : s)),
        openTabs: renameMainTab(state.openTabs, targetId, nextName),
      };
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


function upsertMainTab(
  openTabs: readonly WorkspaceTab[],
  sessionId: string,
  title?: string
): readonly WorkspaceTab[] {
  if (!sessionId) return openTabs;
  const resolvedTitle = displaySessionName(title);
  const existingIdx = openTabs.findIndex(
    (tab) => tab.kind === "main" && tab.sessionId === sessionId
  );
  if (existingIdx >= 0) {
    const existing = openTabs[existingIdx];
    if (existing.title === resolvedTitle) return openTabs;
    return openTabs.map((tab, idx) =>
      idx === existingIdx ? { kind: "main", sessionId, title: resolvedTitle } : tab
    );
  }
  return [{ kind: "main", sessionId, title: resolvedTitle }, ...openTabs];
}

function renameMainTab(
  openTabs: readonly WorkspaceTab[],
  sessionId: string,
  title?: string
): readonly WorkspaceTab[] {
  const resolvedTitle = (title ?? "").trim();
  if (!sessionId || !resolvedTitle) return openTabs;
  return openTabs.map((tab) =>
    tab.kind === "main" && tab.sessionId === sessionId
      ? { ...tab, title: resolvedTitle }
      : tab
  );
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

function syncStreamingSessionIds(
  ids: readonly string[],
  sessionId: string,
  isStreaming: boolean
): readonly string[] {
  if (!sessionId) return ids;
  const has = ids.includes(sessionId);
  if (isStreaming) return has ? ids : [...ids, sessionId];
  return has ? ids.filter((id) => id !== sessionId) : ids;
}

function snapshotActiveSession(state: PiWorkspaceState): {
  readonly sessionBuffers: Readonly<Record<string, SessionBuffer>>;
  readonly streamingSessionIds: readonly string[];
} {
  if (!state.activeSessionId) {
    return {
      sessionBuffers: state.sessionBuffers,
      streamingSessionIds: state.streamingSessionIds,
    };
  }
  return {
    sessionBuffers: {
      ...state.sessionBuffers,
      [state.activeSessionId]: {
        messages: state.messages,
        isStreaming: state.isStreaming,
        liveTools: state.liveTools,
        retryBanner: state.retryBanner,
        pendingQueueCount: state.pendingQueueCount,
      },
    },
    streamingSessionIds: syncStreamingSessionIds(
      state.streamingSessionIds,
      state.activeSessionId,
      state.isStreaming
    ),
  };
}

function piReducerCore(state: PiWorkspaceState, action: PiAction): PiWorkspaceState {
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
      const snapshot = changed
        ? snapshotActiveSession(state)
        : { sessionBuffers: state.sessionBuffers, streamingSessionIds: state.streamingSessionIds };
      const validIds = new Set(action.data.sessions.map((s) => s.id));
      const nextBuffers: Record<string, SessionBuffer> = {};
      for (const [id, buf] of Object.entries(snapshot.sessionBuffers)) {
        if (validIds.size === 0 || validIds.has(id)) nextBuffers[id] = buf;
      }
      const nextStreamingIds = snapshot.streamingSessionIds.filter((id) => validIds.size === 0 || validIds.has(id));
      const targetBuffer = action.data.activeSessionId ? nextBuffers[action.data.activeSessionId] : undefined;
      const restoreBufferedStream = Boolean(
        changed &&
        !listenerAlreadyFailed &&
        targetBuffer?.isStreaming &&
        action.data.messages.length <= targetBuffer.messages.length
      );
      const activeSessionName = displaySessionName(
        action.data.sessions.find((s) => s.id === action.data.activeSessionId)?.name
      );
      const baseTabs = state.activeProjectId !== action.data.activeProjectId ? [] : state.openTabs;
      const nextOpenTabs = upsertMainTab(baseTabs, action.data.activeSessionId, activeSessionName);
      const nextActiveTabId =
        changed || !state.activeTabId
          ? (action.data.activeSessionId ? mainTabId(action.data.activeSessionId) : "")
          : state.activeTabId;
      return {
        ...state,
        ...(changed ? resetWorkspaceEffects() : {}),
        generation: changed ? String(BigInt(state.generation) + 1n) : state.generation,
        loading: false,
        error: listenerAlreadyFailed ? state.error : null,
        connectionState: listenerAlreadyFailed ? "disconnected" : "connected",
        isStreaming: restoreBufferedStream ? true : false,
        ignoreStaleTurnEvents: false,
        liveTools: restoreBufferedStream && targetBuffer ? targetBuffer.liveTools : [],
        retryBanner: restoreBufferedStream && targetBuffer ? targetBuffer.retryBanner : null,
        pendingQueueCount: restoreBufferedStream && targetBuffer ? targetBuffer.pendingQueueCount : 0,
        projects: action.data.projects,
        sessions: action.data.sessions,
        activeProjectId: action.data.activeProjectId,
        activeSessionId: action.data.activeSessionId,
        messages: restoreBufferedStream && targetBuffer ? targetBuffer.messages : action.data.messages,
        models: normalizeModels(action.data.models, action.data.selectedModel, action.data.providers),
        selectedModel: action.data.selectedModel,
        thinkingLevels: normalizeThinkingLevels(action.data.thinkingLevels, action.data.thinkingLevel),
        thinkingLevel: action.data.thinkingLevel,
        commands: action.data.commands,
        providers: action.data.providers,
        canRedoRevert: false,
        lastRevertedFiles: [],
        ...(changed ? { thinkingExpandedOverrides: {} } : {}),
        openTabs: nextOpenTabs,
        activeTabId: nextActiveTabId,
        sessionBuffers: nextBuffers,
        streamingSessionIds: nextStreamingIds,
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
      const snapshot = state.activeSessionId !== session.id
        ? snapshotActiveSession(state)
        : { sessionBuffers: state.sessionBuffers, streamingSessionIds: state.streamingSessionIds };
      const targetBuffer = action.type === "session_switched" ? snapshot.sessionBuffers[session.id] : undefined;
      const restoreBufferedStream = Boolean(targetBuffer?.isStreaming);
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
        messages: restoreBufferedStream && targetBuffer
          ? (action.messages.length > targetBuffer.messages.length ? action.messages : targetBuffer.messages)
          : action.messages,
        isStreaming: restoreBufferedStream,
        ignoreStaleTurnEvents: !restoreBufferedStream,
        liveTools: restoreBufferedStream && targetBuffer ? targetBuffer.liveTools : [],
        retryBanner: restoreBufferedStream && targetBuffer ? targetBuffer.retryBanner : null,
        pendingQueueCount: restoreBufferedStream && targetBuffer ? targetBuffer.pendingQueueCount : 0,
        canRedoRevert: false,
        lastRevertedFiles: [],
        thinkingExpandedOverrides: {},
        openTabs: upsertMainTab(state.openTabs, session.id, displaySessionName(session.name)),
        activeTabId: mainTabId(session.id),
        sessionBuffers: snapshot.sessionBuffers,
        streamingSessionIds: snapshot.streamingSessionIds,
      };
    }

    case "session_renamed":
      return {
        ...state,
        sessions: state.sessions.map((s) => (s.id === action.session.id ? action.session : s)),
        openTabs: renameMainTab(state.openTabs, action.session.id, action.session.name),
      };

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

    case "queued_prompt_submitted": {
      const trimmed = action.message.content.trim();
      const nextHistory =
        trimmed && state.recall.history[state.recall.history.length - 1] !== trimmed
          ? [...state.recall.history.slice(-49), trimmed]
          : state.recall.history;
      return {
        ...state,
        messages: [...state.messages, action.message],
        draft: "",
        attachments: [],
        recall: { history: nextHistory, index: null, draftSnapshot: "" },
      };
    }

    case "queued_prompt_failed": {
      if (action.generation !== undefined && action.generation !== state.generation) return state;
      return {
        ...state,
        messages: state.messages.filter((m) => m.id !== action.messageId),
        ...(action.composerEdit === state.composerEdit
          ? { draft: action.draft, attachments: action.attachments, recall: { ...state.recall, index: null } }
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


    case "set_ui_settings": {
      const nextSecs =
        action.settings.autoBackgroundAfterSecs !== undefined &&
        Number.isFinite(action.settings.autoBackgroundAfterSecs)
          ? Math.max(0, Math.floor(action.settings.autoBackgroundAfterSecs))
          : state.autoBackgroundAfterSecs;
      const nextMode =
        action.settings.thinkingDisplayMode !== undefined &&
        isThinkingDisplayMode(action.settings.thinkingDisplayMode)
          ? action.settings.thinkingDisplayMode
          : state.thinkingDisplayMode;
      return {
        ...state,
        autoBackgroundAfterSecs: nextSecs,
        thinkingDisplayMode: nextMode,
      };
    }

    case "toggle_thinking_expanded": {
      const current = isThinkingExpanded(
        state.thinkingDisplayMode,
        state.thinkingExpandedOverrides,
        action.messageId
      );
      return {
        ...state,
        thinkingExpandedOverrides: {
          ...state.thinkingExpandedOverrides,
          [action.messageId]: !current,
        },
      };
    }

    case "open_subagent_tab": {
      const parentTitle = displaySessionName(
        state.sessions.find((s) => s.id === action.parentSessionId)?.name
      );
      const tabsWithParent = upsertMainTab(state.openTabs, action.parentSessionId, parentTitle);
      const nextSubTab: WorkspaceTab = {
        kind: "subagent",
        taskId: action.taskId,
        parentSessionId: action.parentSessionId,
        title: action.title.trim() || action.taskId,
        status: action.status,
      };
      const existingIdx = tabsWithParent.findIndex(
        (tab) => tab.kind === "subagent" && tab.taskId === action.taskId
      );
      const nextTabs =
        existingIdx >= 0
          ? tabsWithParent.map((tab, idx) => (idx === existingIdx ? nextSubTab : tab))
          : [...tabsWithParent, nextSubTab];
      return {
        ...state,
        openTabs: nextTabs,
        activeTabId: subagentTabId(action.taskId),
      };
    }

    case "select_tab": {
      const matched = state.openTabs.find((tab) => workspaceTabId(tab) === action.tabId);
      if (!matched) return state;
      return {
        ...state,
        activeTabId: action.tabId,
      };
    }

    case "close_session_subagent_tabs": {
      const remaining = state.openTabs.filter(
        (tab) => !(tab.kind === "subagent" && tab.parentSessionId === action.sessionId)
      );
      if (remaining.length === state.openTabs.length) return state;
      const stillActive = remaining.some((tab) => workspaceTabId(tab) === state.activeTabId);
      const fallback = remaining.find((tab) => tab.kind === "main") ?? remaining[0];
      return {
        ...state,
        openTabs: remaining,
        activeTabId: stillActive ? state.activeTabId : (fallback ? workspaceTabId(fallback) : ""),
      };
    }

    case "close_tab": {
      const closingTab = state.openTabs.find((tab) => workspaceTabId(tab) === action.tabId);
      if (!closingTab) return state;
      if (closingTab.kind === "main") {
        const remainingMainTabs = state.openTabs.filter(
          (tab) => tab.kind === "main" && workspaceTabId(tab) !== action.tabId
        );
        if (remainingMainTabs.length === 0) return state;
      }
      const nextTabs = state.openTabs.filter((tab) => workspaceTabId(tab) !== action.tabId);
      if (state.activeTabId !== action.tabId) {
        return { ...state, openTabs: nextTabs };
      }
      let nextActiveTabId = "";
      if (closingTab.kind === "subagent") {
        const parentId = mainTabId(closingTab.parentSessionId);
        if (nextTabs.some((tab) => workspaceTabId(tab) === parentId)) {
          nextActiveTabId = parentId;
        }
      }
      if (!nextActiveTabId) {
        const fallbackMain = nextTabs.find((tab) => tab.kind === "main");
        nextActiveTabId = fallbackMain
          ? workspaceTabId(fallbackMain)
          : nextTabs[0]
            ? workspaceTabId(nextTabs[0])
            : "";
      }
      return {
        ...state,
        openTabs: nextTabs,
        activeTabId: nextActiveTabId,
      };
    }

    default: {
      const _exhaustive: never = action;
      return _exhaustive;
    }
  }
}

export function piReducer(state: PiWorkspaceState, action: PiAction): PiWorkspaceState {
  const next = piReducerCore(state, action);
  if (!next.activeSessionId) return next;
  const syncedIds = syncStreamingSessionIds(
    next.streamingSessionIds,
    next.activeSessionId,
    next.isStreaming
  );
  return syncedIds === next.streamingSessionIds
    ? next
    : { ...next, streamingSessionIds: syncedIds };
}

