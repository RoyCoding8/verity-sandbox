import { invoke } from "@tauri-apps/api/core";
import { listen, type UnlistenFn } from "@tauri-apps/api/event";
import {
  isRecord,
  parseDelegationResult,
  type DelegationRequest,
  type DelegationResult,
} from "../types/delegation";
import type {
  HandoffView,
  HygieneViolationView,
  MergeResponse,
  VerdictView,
} from "../types/verity";
import { BrowserPreviewRuntime } from "./browserPreview";

export type { HandoffView, HygieneViolationView, MergeResponse, VerdictView };

// ============================================================
// Domain Types (Boundary-Validated)
// ============================================================

export type ProviderApiKind =
  | "openai-completions"
  | "openai-responses"
  | "anthropic-messages"
  | "google-generative-ai";

export interface PublicProviderProfile {
  readonly id: string;
  readonly name: string;
  readonly api: ProviderApiKind;
  readonly base_url: string;
  readonly sign_in_url: string | null;
  readonly models: readonly string[];
  readonly has_api_key: boolean;
}

export interface ProviderProfileInput {
  readonly id: string;
  readonly name: string;
  readonly api: ProviderApiKind;
  readonly base_url: string;
  readonly sign_in_url?: string | null;
  readonly models: readonly string[];
  /** `undefined` preserves existing key, `""` clears it, non-empty replaces it. */
  readonly api_key?: string;
}

export type ProviderModelScanInput = Pick<ProviderProfileInput, "api" | "base_url" | "api_key"> & {
  readonly provider_id?: string;
};

export type AllowedRasterMime = "image/png" | "image/jpeg" | "image/webp" | "image/gif";

export const ALLOWED_RASTER_MIMES: ReadonlySet<string> = new Set<AllowedRasterMime>([
  "image/png",
  "image/jpeg",
  "image/webp",
  "image/gif",
]);

export function isAllowedRasterMime(mime: string): mime is AllowedRasterMime {
  return ALLOWED_RASTER_MIMES.has(mime.trim().toLowerCase());
}

export interface PendingAttachment {
  readonly filename: string;
  readonly mime_type: AllowedRasterMime;
  readonly base64_data: string;
  readonly size_bytes: number;
}

export type ThinkingLevel = "off" | "minimal" | "low" | "medium" | "high" | "xhigh";

export function isThinkingLevel(raw: string | null): raw is ThinkingLevel {
  return (
    raw === "off" ||
    raw === "minimal" ||
    raw === "low" ||
    raw === "medium" ||
    raw === "high" ||
    raw === "xhigh"
  );
}

export interface ModelOption {
  readonly provider: string;
  readonly modelId: string;
  readonly label: string;
}

export function modelKey(model: Pick<ModelOption, "provider" | "modelId">): string {
  return `${model.provider}::${model.modelId}`;
}

export type PiCommandSource = "skill" | "prompt" | "extension" | "builtin" | string;

export interface SlashOrSkillCommand {
  readonly trigger: "/" | "$";
  readonly name: string;
  readonly description: string;
  readonly insertText: string;
  readonly source?: PiCommandSource;
  readonly location?: string;
}

export type PiCommandInfo = SlashOrSkillCommand;

export type PiQueueMode = "all" | "one-at-a-time";

export interface PiSessionStats {
  readonly sessionFile?: string | null;
  readonly sessionId?: string | null;
  readonly userMessages?: number;
  readonly assistantMessages?: number;
  readonly toolCalls?: number;
  readonly toolResults?: number;
  readonly totalMessages?: number;
  readonly tokens?: {
    readonly input?: number;
    readonly output?: number;
    readonly cacheRead?: number;
    readonly cacheWrite?: number;
    readonly total?: number;
  };
  readonly cost?: number;
  readonly contextTokens?: number | null;
  readonly contextWindow?: number | null;
  readonly contextUsagePercent?: number | null;
}

export interface PiBashResult {
  readonly output: string;
  readonly exitCode: number | null;
  readonly cancelled: boolean;
  readonly truncated: boolean;
  readonly fullOutputPath?: string | null;
}

export interface ExtensionToastItem {
  readonly id: string;
  readonly message: string;
  readonly notifyType: "info" | "warning" | "error";
  readonly timestamp: string;
}

export interface PiProject {
  readonly id: string;
  readonly name: string;
  readonly path: string;
}

export interface PiSessionSummary {
  readonly id: string;
  readonly projectId: string;
  readonly name: string;
  readonly path: string;
  readonly updatedAt: string;
  readonly messageCount: number;
  readonly parentSessionId?: string;
  readonly archived?: boolean;
}

export interface PiToolCallState {
  readonly id: string;
  readonly name: string;
  readonly status: "running" | "done" | "error";
  readonly detail?: string;
  readonly partialOutput?: string;
}

export interface PiChatMessage {
  readonly id: string;
  readonly role: "user" | "assistant" | "system";
  readonly content: string;
  readonly thinking?: string;
  readonly thinkingStartedAtMs?: number;
  readonly thinkingDurationMs?: number;
  readonly thinkingStreaming?: boolean;
  readonly timestamp: string;
  readonly streaming?: boolean;
  readonly attachments?: readonly PendingAttachment[];
  readonly toolCalls?: readonly PiToolCallState[];
  readonly stopReason?: string | null;
  readonly errorMessage?: string | null;
}

export interface PiRetryBanner {
  readonly attempt: number;
  readonly maxAttempts: number;
  readonly delayMs: number;
  readonly errorMessage?: string | null;
}

export interface HistoryTreeNode {
  readonly id: string;
  readonly parentId: string | null;
  readonly role: "user" | "assistant" | "system";
  readonly preview: string;
  readonly timestamp: string;
  readonly depth: number;
  readonly isActiveBranch: boolean;
}

export interface ForkCandidate {
  readonly entryId: string;
  readonly role: "user" | "assistant";
  readonly preview: string;
  readonly timestamp: string;
}

export type DialogKind = "select" | "confirm" | "input" | "editor";

export type ExtensionUiAnswer =
  | { readonly kind: "cancelled" }
  | { readonly kind: "confirmed"; readonly data: boolean }
  | { readonly kind: "value"; readonly data: string };

export type PiUiEvent =
  | { readonly type: "agent_settled"; readonly summary: string | null }
  | { readonly type: "message_start"; readonly message_id: string | null; readonly role: string | null }
  | {
      readonly type: "message_update";
      readonly message_id: string | null;
      readonly delta: string | null;
      readonly thinking_delta?: string | null;
      readonly content?: string | null;
      readonly thinking_content?: string | null;
      readonly thinking_phase?: "start" | "delta" | "end" | null;
    }
  | {
      readonly type: "message_end";
      readonly message_id: string | null;
      readonly stop_reason: string | null;
      readonly role?: string | null;
      readonly text?: string | null;
      readonly thinking?: string | null;
      readonly error_message?: string | null;
    }
  | { readonly type: "agent_start" }
  | { readonly type: "turn_start" }
  | { readonly type: "turn_end"; readonly summary: string | null }
  | { readonly type: "tool_execution_start"; readonly tool_call_id: string | null; readonly tool_name: string | null }
  | { readonly type: "tool_execution_update"; readonly tool_call_id: string | null; readonly tool_name: string | null; readonly partial_output: string | null }
  | { readonly type: "tool_execution_end"; readonly tool_call_id: string | null; readonly tool_name: string | null; readonly is_error: boolean; readonly result?: string | null }
  | { readonly type: "compaction_start"; readonly reason: string | null }
  | { readonly type: "compaction_end"; readonly aborted: boolean; readonly will_retry: boolean; readonly error_message: string | null; readonly summary: string | null }
  | {
      readonly type: "bash_execution_update";
      readonly command?: string | null;
      readonly output?: string | null;
      readonly is_error?: boolean;
      readonly chunk: string | null;
      readonly done: boolean;
      readonly exit_code: number | null;
    }
  | { readonly type: "session_info_changed"; readonly session_id: string | null; readonly name: string | null }
  | { readonly type: "thinking_level_changed"; readonly level: ThinkingLevel }
  | { readonly type: "queue_update"; readonly pending_count: number | null }
  | { readonly type: "auto_retry_start"; readonly attempt: number | null; readonly max_attempts: number | null; readonly delay_ms: number | null; readonly error_message?: string | null }
  | { readonly type: "auto_retry_end"; readonly attempt: number | null; readonly success: boolean | null; readonly final_error?: string | null }
  | { readonly type: "error"; readonly message: string }
  | { readonly type: "process_exited"; readonly exit_code: number | null; readonly stderr_tail: string | null }
  | { readonly type: "extension_ui_request"; readonly id: string; readonly kind: DialogKind; readonly title: string | null; readonly options: readonly string[]; readonly timeout_ms: number | null }
  | { readonly type: "extension_snackbar"; readonly id: string; readonly message: string; readonly tone: "info" | "error" }
  | { readonly type: "extension_widget"; readonly id: string; readonly title: string; readonly body: string; readonly dismissed?: boolean }
  | {
      readonly type: "extension_ui_effect";
      readonly method: string;
      readonly message?: string | null;
      readonly notifyType?: string | null;
      readonly statusKey?: string | null;
      readonly statusText?: string | null;
      readonly widgetKey?: string | null;
      readonly widgetLines?: readonly string[] | null;
      readonly title?: string | null;
      readonly text?: string | null;
    };

export interface PiBootstrapData {
  readonly projects: readonly PiProject[];
  readonly sessions: readonly PiSessionSummary[];
  readonly activeProjectId: string;
  readonly activeProjectPath?: string;
  readonly activeSessionId: string;
  readonly messages: readonly PiChatMessage[];
  readonly models: readonly ModelOption[];
  readonly selectedModel: ModelOption;
  readonly thinkingLevels: readonly ThinkingLevel[];
  readonly thinkingLevel: ThinkingLevel;
  readonly commands: readonly SlashOrSkillCommand[];
  readonly providers: readonly PublicProviderProfile[];
}

export type PiWorkspaceEvent =
  | { readonly kind: "workspace"; readonly generation: string; readonly payload: {
      readonly phase: "connected" | "switching" | "disconnected";
      readonly data: PiBootstrapData | null;
      readonly streaming: boolean;
    } }
  | { readonly kind: "pi"; readonly generation: string; readonly payload: PiUiEvent }
  | { readonly kind: "bash_started"; readonly generation: string; readonly payload: string }
  | { readonly kind: "bash_finished"; readonly generation: string; readonly payload: { readonly command: string; readonly response: PiBashResult } }
  | { readonly kind: "bash_aborted"; readonly generation: string }
  | { readonly kind: "turn_reverted"; readonly generation: string; readonly payload: RevertTurnResult }
  | { readonly kind: "revert_redone"; readonly generation: string };

export interface ExportHtmlResult {
  readonly path: string;
  readonly html: string;
}

export interface PiCycleModelPayload {
  readonly provider?: string;
  readonly id?: string;
  readonly modelId?: string;
  readonly label?: string;
  readonly name?: string;
  readonly model?: unknown;
  readonly thinkingLevel?: string;
  readonly thinking_level?: string;
}

export interface PiCycleThinkingPayload {
  readonly level?: string;
  readonly thinkingLevel?: string;
  readonly thinking_level?: string;
}

export interface SessionWithMessages {
  readonly session: PiSessionSummary;
  readonly messages: readonly PiChatMessage[];
}

export interface RevertTurnResult extends SessionWithMessages {
  readonly restoredPrompt: string | null;
  readonly codeReverted: boolean;
  readonly revertedFiles: readonly string[];
  readonly canRedo: boolean;
  readonly codeRevertNote: string | null;
}

type RevertTurnReport = Pick<RevertTurnResult, "codeReverted" | "revertedFiles" | "codeRevertNote">;

export interface RedoRevertResult {
  readonly restoredFiles: readonly string[];
}

// ============================================================
// Boundary Detection & Validation Helpers
// ============================================================

export function isTauriRuntime(): boolean {
  return (
    typeof window !== "undefined" &&
    "__TAURI_INTERNALS__" in window &&
    (window as unknown as { __TAURI_INTERNALS__?: unknown }).__TAURI_INTERNALS__ !== undefined
  );
}

function readFirstString(obj: Record<string, unknown>, ...keys: string[]): string | null {
  for (const key of keys) {
    const v = obj[key];
    if (typeof v === "string") return v;
  }
  return null;
}

/** Preserves whitespace-only strings (e.g. " " and "\n") while treating "" as absent. */
function readFirstNonEmpty(obj: Record<string, unknown>, ...keys: string[]): string | null {
  for (const key of keys) {
    const v = obj[key];
    if (typeof v === "string" && v.length > 0) return v;
  }
  return null;
}

function readFirstNumber(obj: Record<string, unknown>, ...keys: string[]): number | null {
  for (const key of keys) {
    const v = obj[key];
    if (typeof v === "number" && Number.isFinite(v)) return v;
  }
  return null;
}

function readFirstBool(obj: Record<string, unknown>, ...keys: string[]): boolean | null {
  for (const key of keys) {
    const v = obj[key];
    if (typeof v === "boolean") return v;
  }
  return null;
}

function readStringArray(obj: Record<string, unknown>, ...keys: string[]): readonly string[] | null {
  for (const key of keys) {
    const v = obj[key];
    if (Array.isArray(v)) return v.filter((item): item is string => typeof item === "string");
  }
  return null;
}

function readToolMeta(raw: Record<string, unknown>): {
  readonly tool_call_id: string | null;
  readonly tool_name: string | null;
} {
  return {
    tool_call_id: readFirstString(raw, "tool_call_id", "toolCallId", "id"),
    tool_name: readFirstString(raw, "tool_name", "toolName", "name"),
  };
}

type ThinkingPhase = "start" | "delta" | "end";

interface ExtractedStreamingDelta {
  readonly delta: string | null;
  readonly thinkingDelta: string | null;
  readonly content: string | null;
  readonly thinkingContent: string | null;
  readonly thinkingPhase: ThinkingPhase | null;
}

const EMPTY_STREAMING_DELTA: ExtractedStreamingDelta = {
  delta: null,
  thinkingDelta: null,
  content: null,
  thinkingContent: null,
  thinkingPhase: null,
};

function readThinkingPhase(obj: Record<string, unknown>): ThinkingPhase | null {
  const raw = readFirstString(obj, "thinking_phase", "thinkingPhase");
  return raw === "start" || raw === "delta" || raw === "end" ? raw : null;
}

function extractDeltaFromNestedEvent(ev: Record<string, unknown> | null): ExtractedStreamingDelta {
  if (!ev) return EMPTY_STREAMING_DELTA;
  const evType = readFirstString(ev, "type");
  if (evType === "thinking_start") {
    return {
      ...EMPTY_STREAMING_DELTA,
      thinkingDelta: readFirstNonEmpty(ev, "delta", "thinking", "reasoning", "reasoning_content"),
      thinkingPhase: "start",
    };
  }
  if (evType === "thinking_end") {
    return {
      ...EMPTY_STREAMING_DELTA,
      thinkingContent: readFirstNonEmpty(ev, "content", "thinking", "reasoning", "reasoning_content", "text"),
      thinkingPhase: "end",
    };
  }
  if (evType === "thinking_delta" || evType === "reasoning_delta") {
    return {
      ...EMPTY_STREAMING_DELTA,
      thinkingDelta: readFirstNonEmpty(ev, "delta", "thinking", "reasoning", "reasoning_content", "text"),
      thinkingPhase: "delta",
    };
  }
  if (evType === "text_delta") {
    return { ...EMPTY_STREAMING_DELTA, delta: readFirstNonEmpty(ev, "delta", "text") };
  }
  if (evType === "text_end") {
    return { ...EMPTY_STREAMING_DELTA, content: readFirstNonEmpty(ev, "content", "text") };
  }
  // Guard: never let non-prose nested event types (e.g. toolcall_delta, input_json_delta) leak into prose.
  if (evType !== null && evType !== "content_block_delta") {
    return EMPTY_STREAMING_DELTA;
  }
  const innerDelta = ev["delta"];
  if (isRecord(innerDelta)) {
    return extractDeltaFromNestedEvent(innerDelta);
  }
  const thinkingDelta = readFirstNonEmpty(ev, "thinking_delta", "thinkingDelta", "thinking", "reasoning", "reasoning_content");
  return {
    ...EMPTY_STREAMING_DELTA,
    delta: readFirstNonEmpty(ev, "delta", "text"),
    thinkingDelta,
    thinkingPhase: thinkingDelta !== null ? "delta" : null,
  };
}

function isDialogKind(raw: string | null): raw is DialogKind {
  return raw === "select" || raw === "confirm" || raw === "input" || raw === "editor";
}

function unwrapToolOutputString(rawStr: string): string {
  const trimmed = rawStr.trim();
  if (trimmed.startsWith("{")) {
    try {
      const parsed: unknown = JSON.parse(trimmed);
      if (isRecord(parsed)) {
        const extracted = extractMessageContentParts(parsed);
        if (extracted.text !== null) return extracted.text;
        const fallback = readFirstString(parsed, "output", "text");
        if (fallback !== null) return fallback;
      }
    } catch {
      // Not valid JSON; preserve the raw string.
    }
  }
  return rawStr;
}

function extractPartialToolOutput(raw: Record<string, unknown>): string | null {
  const direct = readFirstString(raw, "partial_output", "partialOutput", "output", "delta", "text", "result");
  if (direct !== null) return unwrapToolOutputString(direct);

  const partialResult = raw["partialResult"] ?? raw["partial_result"] ?? raw["result"];
  if (typeof partialResult === "string") return unwrapToolOutputString(partialResult);
  if (isRecord(partialResult)) {
    const extracted = extractMessageContentParts(partialResult);
    if (extracted.text !== null) return extracted.text;
    const resultText = readFirstString(partialResult, "output", "text");
    if (resultText !== null) return unwrapToolOutputString(resultText);
  }
  return null;
}

function readMessageId(raw: Record<string, unknown>, directMsg: Record<string, unknown> | null): string | null {
  return (
    readFirstString(raw, "message_id", "messageId") ??
    (directMsg ? readFirstString(directMsg, "id", "messageId", "message_id") : null)
  );
}

function extractMessageContentParts(
  messageObj: Record<string, unknown> | null
): { readonly text: string | null; readonly thinking: string | null } {
  if (!messageObj) return { text: null, thinking: null };
  const fallbackThinking = readFirstString(messageObj, "thinking", "reasoning", "reasoning_content");
  const rawContent = messageObj["content"];
  if (typeof rawContent === "string") {
    return { text: rawContent || null, thinking: fallbackThinking || null };
  }
  if (!Array.isArray(rawContent)) {
    return { text: null, thinking: fallbackThinking || null };
  }
  const textParts: string[] = [];
  const thinkingParts: string[] = [];
  for (const item of rawContent) {
    if (!isRecord(item)) continue;
    const blockType = readFirstString(item, "type");
    if (blockType === "text" || blockType === null) {
      const t = readFirstString(item, "text");
      if (t) textParts.push(t);
    } else if (blockType === "thinking" || blockType === "reasoning" || blockType === "reasoning_content") {
      const th = readFirstString(item, "thinking", "reasoning", "reasoning_content", "text");
      if (th) thinkingParts.push(th);
    }
  }
  const combinedThinking = thinkingParts.length > 0 ? thinkingParts.join("\n") : fallbackThinking;
  return {
    text: textParts.length > 0 ? textParts.join("\n") : null,
    thinking: combinedThinking || null,
  };
}

/**
 * Boundary parser for incoming `pi:event` payloads from Tauri.
 */
export function parsePiUiEventPayload(raw: unknown): PiUiEvent | null {
  if (!isRecord(raw)) return null;
  const type = readFirstString(raw, "type");
  switch (type) {
    case "agent_start":
      return { type: "agent_start" };
    case "turn_start":
      return { type: "turn_start" };
    case "turn_end":
      return { type: "turn_end", summary: readFirstString(raw, "summary") };
    case "agent_settled":
    case "agent_end":
      return { type: "agent_settled", summary: readFirstString(raw, "summary") };
    case "message_start": {
      const directMsg = isRecord(raw["message"]) ? raw["message"] : null;
      return {
        type,
        message_id: readMessageId(raw, directMsg),
        role: readFirstString(raw, "role") ?? (directMsg ? readFirstString(directMsg, "role") : null),
      };
    }
    case "message_update":
    case "content_block_delta": {
      const directMsg = isRecord(raw["message"]) ? raw["message"] : null;
      let delta = readFirstNonEmpty(raw, "delta");
      let thinkingDelta = readFirstNonEmpty(raw, "thinking_delta", "thinkingDelta", "reasoning_delta", "reasoningDelta", "reasoning", "reasoning_content");
      let content: string | null = null;
      let thinkingContent = readFirstNonEmpty(raw, "thinking_content", "thinkingContent");
      let thinkingPhase = readThinkingPhase(raw);

      if (!delta && !thinkingDelta && !thinkingContent && !thinkingPhase) {
        const nested = ["delta", "assistantMessageEvent", "assistant_message_event", "content_block_delta"]
          .map((k) => raw[k])
          .find(isRecord) ?? null;
        if (nested) {
          ({ delta, thinkingDelta, content, thinkingContent, thinkingPhase } = extractDeltaFromNestedEvent(nested));
        }
      }
      return {
        type: "message_update",
        message_id: readMessageId(raw, directMsg),
        delta,
        thinking_delta: thinkingDelta,
        ...(content !== null ? { content } : {}),
        ...(thinkingContent !== null ? { thinking_content: thinkingContent } : {}),
        ...(thinkingPhase !== null ? { thinking_phase: thinkingPhase } : {}),
      };
    }
    case "message_end": {
      const directMsg = isRecord(raw["message"]) ? raw["message"] : null;
      const directExtracted = extractMessageContentParts(directMsg);
      return {
        type,
        message_id: readMessageId(raw, directMsg),
        stop_reason:
          readFirstString(raw, "stop_reason", "stopReason") ??
          (directMsg ? readFirstString(directMsg, "stopReason", "stop_reason") : null),
        role: readFirstString(raw, "role") ?? (directMsg ? readFirstString(directMsg, "role") : null),
        text: readFirstString(raw, "text") ?? directExtracted.text,
        thinking: readFirstString(raw, "thinking") ?? directExtracted.thinking,
        error_message:
          readFirstString(raw, "error_message", "errorMessage") ??
          (directMsg ? readFirstString(directMsg, "errorMessage", "error_message", "error") : null),
      };
    }
    case "tool_execution_start":
      return { type, ...readToolMeta(raw) };
    case "tool_execution_update":
      return { type, ...readToolMeta(raw), partial_output: extractPartialToolOutput(raw) };
    case "tool_execution_end": {
      const result = extractPartialToolOutput(raw);
      return {
        type,
        ...readToolMeta(raw),
        is_error: readFirstBool(raw, "is_error", "isError") ?? false,
        ...(result !== null ? { result } : {}),
      };
    }
    case "queue_update":
      return { type, pending_count: readFirstNumber(raw, "pending_count", "pendingCount", "count") };
    case "auto_retry_start":
      return {
        type,
        attempt: readFirstNumber(raw, "attempt"),
        max_attempts: readFirstNumber(raw, "max_attempts", "maxAttempts"),
        delay_ms: readFirstNumber(raw, "delay_ms", "delayMs"),
        error_message: readFirstString(raw, "error_message", "errorMessage", "error", "reason"),
      };
    case "auto_retry_end":
      return {
        type,
        attempt: readFirstNumber(raw, "attempt"),
        success: readFirstBool(raw, "success"),
        final_error: readFirstString(raw, "final_error", "finalError", "errorMessage", "error_message", "error"),
      };
    case "error":
    case "extension_error": {
      const message = readFirstString(raw, "message", "error", "errorMessage", "error_message", "detail", "reason");
      return { type: "error", message: message && message.trim().length > 0 ? message : "Unknown error" };
    }
    case "process_exited":
      return {
        type,
        exit_code: readFirstNumber(raw, "exit_code", "exitCode"),
        stderr_tail: readFirstString(raw, "stderr_tail", "stderrTail"),
      };
    case "extension_ui_request": {
      const id = readFirstString(raw, "id");
      const kind = readFirstString(raw, "kind");
      if (!id || !isDialogKind(kind)) return null;
      return {
        type,
        id,
        kind,
        title: readFirstString(raw, "title"),
        options: readStringArray(raw, "options") ?? [],
        timeout_ms: readFirstNumber(raw, "timeout_ms"),
      };
    }
    case "extension_snackbar": {
      const id = readFirstString(raw, "id");
      const message = readFirstString(raw, "message");
      if (!id || !message) return null;
      return { type, id, message, tone: readFirstString(raw, "tone") === "error" ? "error" : "info" };
    }
    case "extension_widget": {
      const id = readFirstString(raw, "id");
      const title = readFirstString(raw, "title");
      const body = readFirstString(raw, "body");
      if (!id || !title || !body) return null;
      return { type, id, title, body, dismissed: readFirstBool(raw, "dismissed") ?? false };
    }
    case "compaction_start":
      return { type, reason: readFirstString(raw, "reason") };
    case "compaction_end":
      return {
        type,
        aborted: readFirstBool(raw, "aborted") ?? false,
        will_retry: readFirstBool(raw, "will_retry", "willRetry") ?? false,
        error_message: readFirstString(raw, "error_message", "errorMessage"),
        summary: readFirstString(raw, "result", "summary"),
      };
    case "bash_execution_update": {
      const output = readFirstString(raw, "output", "chunk", "delta");
      return {
        type,
        command: readFirstString(raw, "command"),
        output,
        is_error: readFirstBool(raw, "is_error", "isError") ?? false,
        chunk: output,
        done: readFirstBool(raw, "done") ?? false,
        exit_code: readFirstNumber(raw, "exit_code", "exitCode"),
      };
    }
    case "session_info_changed":
      return {
        type,
        session_id: readFirstString(raw, "session_id", "sessionId"),
        name: readFirstString(raw, "name", "sessionName", "session_name"),
      };
    case "thinking_level_changed": {
      const rawLevel = readFirstString(raw, "level", "thinkingLevel", "thinking_level");
      return isThinkingLevel(rawLevel) ? { type, level: rawLevel } : null;
    }
    case "extension_ui_effect": {
      const method = readFirstString(raw, "method");
      if (!method) return null;
      return {
        type,
        method,
        message: readFirstString(raw, "message"),
        notifyType: readFirstString(raw, "notifyType", "notify_type"),
        statusKey: readFirstString(raw, "statusKey", "status_key"),
        statusText: readFirstString(raw, "statusText", "status_text"),
        widgetKey: readFirstString(raw, "widgetKey", "widget_key"),
        widgetLines: readStringArray(raw, "widgetLines", "widget_lines"),
        title: readFirstString(raw, "title"),
        text: readFirstString(raw, "text"),
      };
    }
    default:
      return null;
  }
}

export function parsePiBashResult(raw: unknown): PiBashResult {
  const data = isRecord(raw) ? raw : {};
  return {
    output: readFirstString(data, "output") ?? "",
    exitCode: readFirstNumber(data, "exitCode"),
    cancelled: data.cancelled === true,
    truncated: data.truncated === true,
    fullOutputPath: readFirstString(data, "fullOutputPath"),
  };
}

export function validateProviderBaseUrl(url: string): string | null {
  const trimmed = url.trim();
  if (!trimmed) return "Base URL is required.";
  if (/\s/.test(trimmed)) return "Base URL must not contain whitespace.";
  try {
    const parsed = new URL(trimmed);
    if (parsed.protocol !== "https:" && parsed.protocol !== "http:") {
      return "Base URL must start with https:// or http://.";
    }
    if (parsed.username || parsed.password) return "Base URL must not embed credentials.";
    if (parsed.search || parsed.hash) return "Base URL must not contain query parameters or fragments.";
    return null;
  } catch {
    return "Base URL is not a valid URL.";
  }
}

export function validateExternalSignInUrl(url: string): string | null {
  const trimmed = url.trim();
  if (!trimmed) return null;
  try {
    return new URL(trimmed).protocol === "https:" ? null : "External sign-in URL must use https://.";
  } catch {
    return "External sign-in URL is not a valid URL.";
  }
}

const previewRuntime = new BrowserPreviewRuntime();

function ipc<T>(cmd: string, args: Record<string, unknown> | undefined, previewFallback: () => T): Promise<T> {
  if (!isTauriRuntime()) return Promise.resolve().then(previewFallback);
  return args === undefined ? invoke<T>(cmd) : invoke<T>(cmd, args);
}

async function ipcAsyncNull<T>(
  cmd: string,
  args: Record<string, unknown>,
  previewFallback: () => T
): Promise<T | null> {
  if (!isTauriRuntime()) return previewFallback();
  await invoke<void>(cmd, args);
  return null;
}

const noop = () => undefined;

// ============================================================
// Typed Tauri IPC Client (with Seamless Browser Preview Mode)
// ============================================================

export const tauriApi = {
  isDesktop: isTauriRuntime,

  async listenPiEvents(handler: (event: PiUiEvent, generation?: string) => void): Promise<UnlistenFn> {
    if (!isTauriRuntime()) return previewRuntime.subscribe((event) => handler(event, undefined));
    return tauriApi.listenWorkspaceEvents((event) => {
      if (event.kind === "pi") handler(event.payload, event.generation);
    });
  },

  async listenWorkspaceEvents(handler: (event: PiWorkspaceEvent) => void): Promise<UnlistenFn> {
    return listen<PiWorkspaceEvent>("pi:event", ({ payload: event }) => {
      if (event.kind === "pi") {
        const parsed = parsePiUiEventPayload(event.payload);
        if (parsed) handler({ ...event, payload: parsed });
      } else if (event.kind === "bash_finished") {
        const { command, response } = event.payload;
        handler({ ...event, payload: { command, response: parsePiBashResult(response) } });
      } else {
        handler(event);
      }
    });
  },

  bootstrapPiWorkspace: (expectedGeneration = "0"): Promise<PiBootstrapData | null> =>
    ipcAsyncNull("pi_bootstrap", { expectedGeneration }, () => previewRuntime.bootstrap()),

  switchSession: (session: PiSessionSummary, expectedGeneration = "0"): Promise<SessionWithMessages | null> =>
    ipcAsyncNull("pi_switch_session", { expectedGeneration, sessionId: session.id, projectId: session.projectId }, () => previewRuntime.switchSession(session.id)),

  newSession: (projectId: string, parentSession?: string, expectedGeneration = "0"): Promise<SessionWithMessages | null> =>
    ipcAsyncNull("pi_new_session", { expectedGeneration, projectId, parentSession: parentSession ?? null }, () => ({ session: previewRuntime.newSession(projectId, parentSession), messages: [] })),

  renameSession: (session: PiSessionSummary, name: string, expectedGeneration = "0"): Promise<PiSessionSummary | null> =>
    ipcAsyncNull("pi_set_session_name", { expectedGeneration, projectId: session.projectId, sessionId: session.id, name }, () => previewRuntime.renameSession(session.id, name)),

  piArchiveSession: (sessionId: string, archived: boolean, expectedGeneration = "0"): Promise<PiBootstrapData | null> =>
    ipcAsyncNull("pi_archive_session", { expectedGeneration, sessionId, archived }, () => previewRuntime.archiveSession(sessionId, archived)),

  piDeleteSession: (sessionId: string, expectedGeneration = "0"): Promise<PiBootstrapData | null> =>
    ipcAsyncNull("pi_delete_session", { expectedGeneration, sessionId }, () => previewRuntime.deleteSession(sessionId)),

  getHistoryTree: (expectedGeneration = "0"): Promise<readonly HistoryTreeNode[]> =>
    ipc("pi_get_tree", { expectedGeneration }, () => previewRuntime.getHistoryTree()),

  getForkCandidates: (expectedGeneration = "0"): Promise<readonly ForkCandidate[]> =>
    ipc("pi_get_fork_messages", { expectedGeneration }, () => previewRuntime.getForkCandidates()),

  forkSession: (entryId: string, expectedGeneration = "0"): Promise<SessionWithMessages | null> =>
    ipcAsyncNull("pi_fork", { expectedGeneration, entryId }, () => previewRuntime.forkAt(entryId)),

  cloneSession: (entryId?: string, expectedGeneration = "0"): Promise<SessionWithMessages | null> =>
    ipcAsyncNull("pi_clone", { expectedGeneration, entryId: entryId ?? null }, () => previewRuntime.cloneSession()),

  exportSessionHtml: (outputPath?: string, expectedGeneration = "0"): Promise<ExportHtmlResult> =>
    ipc("pi_export_html", { expectedGeneration, outputPath: outputPath ?? null }, () => previewRuntime.exportHtml()),

  setModel: (provider: string, modelId: string, expectedGeneration = "0"): Promise<ModelOption> =>
    ipc("pi_set_model", { expectedGeneration, provider, modelId }, () => previewRuntime.setModel(provider, modelId)),

  setThinkingLevel: (level: ThinkingLevel, expectedGeneration = "0"): Promise<ThinkingLevel> =>
    ipc("pi_set_thinking_level", { expectedGeneration, level }, () => previewRuntime.setThinkingLevel(level)),

  sendPrompt: (message: string, images: readonly PendingAttachment[], target: { readonly projectId: string; readonly sessionId: string }, expectedGeneration = "0"): Promise<void> =>
    ipc("pi_prompt", { expectedGeneration, message, images, ...target }, () => previewRuntime.sendPrompt(message, images)),

  steer: (message: string, images: readonly PendingAttachment[], expectedGeneration = "0"): Promise<void> =>
    ipc("pi_steer", { expectedGeneration, message, images }, () => previewRuntime.steer(message)),

  followUp: (message: string, images: readonly PendingAttachment[], expectedGeneration = "0"): Promise<void> =>
    ipc("pi_follow_up", { expectedGeneration, message, images }, () => previewRuntime.followUp(message)),

  clearQueue: (expectedGeneration = "0"): Promise<void> =>
    ipc("pi_clear_queue", { expectedGeneration }, () => previewRuntime.clearQueue()),

  abort: (expectedGeneration = "0"): Promise<void> =>
    ipc("pi_abort", { expectedGeneration }, () => previewRuntime.abort()),

  abortRetry: (expectedGeneration = "0"): Promise<void> =>
    ipc("pi_abort_retry", { expectedGeneration }, () => previewRuntime.abortRetry()),

  compactSession: (customInstructions?: string, expectedGeneration = "0"): Promise<void> =>
    ipc("pi_compact", { expectedGeneration, customInstructions: customInstructions ?? null }, () => previewRuntime.compactSession(customInstructions)),

  piPickProjectFolder: (): Promise<string | null> =>
    ipc("pi_pick_project_folder", undefined, () => previewRuntime.pickProjectFolder()),

  piAddProject: (path: string, expectedGeneration = "0"): Promise<PiBootstrapData | null> =>
    ipcAsyncNull("pi_add_project", { expectedGeneration, path }, () => previewRuntime.addProject(path)),

  piRemoveProject: (path: string, expectedGeneration = "0"): Promise<PiBootstrapData | null> =>
    ipcAsyncNull("pi_remove_project", { expectedGeneration, path }, () => previewRuntime.removeProject(path)),

  piSwitchProject: (path: string, expectedGeneration = "0"): Promise<PiBootstrapData | null> =>
    ipcAsyncNull("pi_switch_project", { expectedGeneration, path }, () => previewRuntime.switchProject(path)),

  piBash: (command: string, excludeFromContext = false, expectedGeneration = "0"): Promise<PiBashResult | null> =>
    ipcAsyncNull("pi_bash", { command, excludeFromContext, expectedGeneration }, () => previewRuntime.runBash(command)),

  piAbortBash: (expectedGeneration = "0"): Promise<void> =>
    ipc("pi_abort_bash", { expectedGeneration }, () => previewRuntime.abortBash()),

  piGetSessionStats: (expectedGeneration = "0"): Promise<PiSessionStats> =>
    ipc("pi_get_session_stats", { expectedGeneration }, () => previewRuntime.getSessionStats()),

  piGetLastAssistantText: (expectedGeneration = "0"): Promise<string | null> =>
    ipc("pi_get_last_assistant_text", { expectedGeneration }, () => previewRuntime.getLastAssistantText()),

  piSetAutoCompaction: (enabled: boolean, expectedGeneration = "0"): Promise<void> =>
    ipc("pi_set_auto_compaction", { expectedGeneration, enabled }, noop),

  piSetAutoRetry: (enabled: boolean, expectedGeneration = "0"): Promise<void> =>
    ipc("pi_set_auto_retry", { expectedGeneration, enabled }, noop),

  piSetSteeringMode: (mode: PiQueueMode, expectedGeneration = "0"): Promise<void> =>
    ipc("pi_set_steering_mode", { expectedGeneration, mode }, noop),

  piSetFollowUpMode: (mode: PiQueueMode, expectedGeneration = "0"): Promise<void> =>
    ipc("pi_set_follow_up_mode", { expectedGeneration, mode }, noop),

  piCycleModel: (expectedGeneration = "0"): Promise<PiCycleModelPayload | null> =>
    ipc("pi_cycle_model", { expectedGeneration }, () => previewRuntime.cycleModel()),

  piCycleThinkingLevel: (expectedGeneration = "0"): Promise<PiCycleThinkingPayload | null> =>
    ipc("pi_cycle_thinking_level", { expectedGeneration }, () => previewRuntime.cycleThinkingLevel()),

  piRevertTurn: (
    entryId: string,
    revertCode: boolean,
    userTurnIndex?: number,
    promptText?: string,
    expectedGeneration = "0"
  ): Promise<RevertTurnResult | RevertTurnReport> =>
    ipc<RevertTurnResult | RevertTurnReport>(
      "pi_revert_turn",
      { expectedGeneration, entryId, revertCode, userTurnIndex: userTurnIndex ?? null, promptText: promptText ?? null },
      () => previewRuntime.revertTurn(entryId, revertCode, userTurnIndex, promptText)
    ),

  piRedoRevert: (expectedGeneration = "0"): Promise<RedoRevertResult> =>
    ipc("pi_redo_revert", { expectedGeneration }, () => previewRuntime.redoRevert()),

  piDiscardInterruptedRestore: (projectDir: string, expectedGeneration = "0"): Promise<boolean> =>
    ipc("pi_discard_interrupted_restore", { expectedGeneration, projectDir }, () => false),

  openExternalUrl: (url: string): Promise<void> =>
    ipc("pi_open_external_url", { url }, () => {
      if (typeof window !== "undefined") window.open(url, "_blank", "noopener,noreferrer");
    }),

  respondExtensionUi: (dialogId: string, answer: ExtensionUiAnswer, expectedGeneration = "0"): Promise<void> =>
    ipc("pi_extension_ui_response", { expectedGeneration, dialogId, answer }, () => previewRuntime.respondExtensionUi(dialogId, answer)),

  // --- Provider CRUD (exact Rust commands in desktop/src-tauri/src/providers.rs) ---
  scanProviderModels: (input: ProviderModelScanInput): Promise<readonly string[]> =>
    ipc("scan_provider_models", { input }, () => {
      throw new Error("Model scanning requires the desktop app. Add model IDs manually in browser preview.");
    }),

  listProviders: (): Promise<readonly PublicProviderProfile[]> =>
    ipc("list_providers", undefined, () => previewRuntime.listProviders()),

  upsertProvider: (input: ProviderProfileInput): Promise<PublicProviderProfile> =>
    ipc("upsert_provider", { input }, () => previewRuntime.upsertProvider(input)),

  deleteProvider: (id: string): Promise<boolean> =>
    ipc("delete_provider", { id }, () => previewRuntime.deleteProvider(id)),

  // --- Verity Orchestration Commands (exact Rust commands in verity_bridge.rs) ---
  listRunLog: (repoPath: string): Promise<readonly string[]> =>
    ipc("list_run_log", { repoPath }, () => []),

  async delegate(input: DelegationRequest): Promise<DelegationResult> {
    return parseDelegationResult(await ipc<unknown>("delegate_subagent", { input }, () => {
      throw new Error("Native delegation is unavailable in browser preview. No worker or checker ran.");
    }));
  },

  async listDelegationResults(repoPath: string): Promise<DelegationResult[]> {
    const results = await ipc<unknown>("list_delegation_results", { repoPath }, () => []);
    if (!Array.isArray(results)) throw new Error("Invalid delegation result list");
    return results.map(parseDelegationResult);
  },

  cancelDelegation: (repoPath: string, taskId: string): Promise<void> =>
    ipc("cancel_delegation", { repoPath, taskId }, () => {
      throw new Error("Cancellation requires the native runtime");
    }),

  async cleanupDelegation(repoPath: string, taskId: string, expectedCandidate: string): Promise<DelegationResult> {
    const result = parseDelegationResult(await ipc<unknown>("cleanup_delegation", { repoPath, taskId, expectedCandidate }, () => {
      throw new Error("Cleanup requires the native runtime");
    }));
    if (!result.cleaned_up || result.task_id !== taskId || result.candidate_commit !== expectedCandidate) {
      throw new Error("Runtime did not confirm cleanup of the expected candidate");
    }
    return result;
  },

  listHandoffs: (repoPath: string): Promise<readonly HandoffView[]> =>
    ipc("list_handoffs", { repoPath }, () => []),

  approveAndMergeHandoff: (args: {
    repoPath: string;
    taskId: string;
    targetRef: string;
    approvedDigest: string;
  }): Promise<MergeResponse> =>
    ipc("approve_and_merge_handoff", { ...args }, () => {
      throw new Error("Merge approval requires the native runtime");
    }),
};
