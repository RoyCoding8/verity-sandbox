import { parseDelegationResult, type DelegationRequest, type DelegationResult } from "../types/delegation";
import { invoke } from "@tauri-apps/api/core";
import { listen, type UnlistenFn } from "@tauri-apps/api/event";
import { BrowserPreviewRuntime } from "./browserPreview";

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

export interface PendingAttachment {
  readonly filename: string;
  readonly mime_type: "image/png" | "image/jpeg" | "image/webp" | "image/gif";
  readonly base64_data: string;
  readonly size_bytes: number;
}

export type ThinkingLevel = "off" | "minimal" | "low" | "medium" | "high" | "xhigh";

export interface ModelOption {
  readonly provider: string;
  readonly modelId: string;
  readonly label: string;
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
  | {
      readonly type: "tool_execution_start";
      readonly tool_call_id: string | null;
      readonly tool_name: string | null;
    }
  | {
      readonly type: "tool_execution_update";
      readonly tool_call_id: string | null;
      readonly tool_name: string | null;
      readonly partial_output: string | null;
    }
  | {
      readonly type: "tool_execution_end";
      readonly tool_call_id: string | null;
      readonly tool_name: string | null;
      readonly is_error: boolean;
      readonly result?: string | null;
    }
  | {
      readonly type: "compaction_start";
      readonly reason: string | null;
    }
  | {
      readonly type: "compaction_end";
      readonly aborted: boolean;
      readonly will_retry: boolean;
      readonly error_message: string | null;
      readonly summary: string | null;
    }
  | {
      readonly type: "bash_execution_update";
      readonly command?: string | null;
      readonly output?: string | null;
      readonly is_error?: boolean;
      readonly chunk: string | null;
      readonly done: boolean;
      readonly exit_code: number | null;
    }
  | {
      readonly type: "session_info_changed";
      readonly session_id: string | null;
      readonly name: string | null;
    }
  | {
      readonly type: "thinking_level_changed";
      readonly level: ThinkingLevel;
    }
  | { readonly type: "queue_update"; readonly pending_count: number | null }
  | {
      readonly type: "auto_retry_start";
      readonly attempt: number | null;
      readonly max_attempts: number | null;
      readonly delay_ms: number | null;
      readonly error_message?: string | null;
    }
  | {
      readonly type: "auto_retry_end";
      readonly attempt: number | null;
      readonly success: boolean | null;
      readonly final_error?: string | null;
    }
  | { readonly type: "error"; readonly message: string }
  | {
      readonly type: "process_exited";
      readonly exit_code: number | null;
      readonly stderr_tail: string | null;
    }
  | {
      readonly type: "extension_ui_request";
      readonly id: string;
      readonly kind: DialogKind;
      readonly title: string | null;
      readonly options: readonly string[];
      readonly timeout_ms: number | null;
    }
  | {
      readonly type: "extension_snackbar";
      readonly id: string;
      readonly message: string;
      readonly tone: "info" | "error";
    }
  | {
      readonly type: "extension_widget";
      readonly id: string;
      readonly title: string;
      readonly body: string;
      readonly dismissed?: boolean;
    }
  | {
      readonly type: "extension_ui_effect";
      readonly method: string;
      readonly message?: string | null;
      readonly notifyType?: string | null;
      readonly notify_type?: string | null;
      readonly statusKey?: string | null;
      readonly status_key?: string | null;
      readonly statusText?: string | null;
      readonly status_text?: string | null;
      readonly widgetKey?: string | null;
      readonly widget_key?: string | null;
      readonly widgetLines?: readonly string[] | null;
      readonly widget_lines?: readonly string[] | null;
      readonly title?: string | null;
      readonly text?: string | null;
    };

// Verity Orchestration Types (matching desktop/src-tauri/src/verity_bridge.rs)
export interface HygieneViolationView {
  readonly rule: string;
  readonly path: string;
  readonly line: number;
  readonly detail: string;
}

export interface VerdictView {
  readonly status: string;
  readonly reason: string;
  readonly checks_passed: number;
  readonly probes_satisfied: number;
}

export interface HandoffView {
  readonly task_id: string;
  readonly base_commit: string;
  readonly verifier: string;
  readonly candidate_commit: string;
  readonly changed_paths: readonly string[];
  readonly extracted_spec: string;
  readonly back_translation: string | null;
  readonly hygiene_clean: boolean;
  readonly hygiene_violations: readonly HygieneViolationView[];
  readonly verdict: VerdictView;
  readonly spec_digest: string;
}

export interface MergeResponse {
  readonly status: string;
  readonly commit: string | null;
  readonly already_merged: boolean;
  readonly conflicts: readonly string[];
}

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
  | { readonly kind: "bash_finished"; readonly generation: string; readonly payload: {
      readonly command: string; readonly response: PiBashResult;
    } }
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

function isRecord(val: unknown): val is Record<string, unknown> {
  return typeof val === "object" && val !== null && !Array.isArray(val);
}

function readString(obj: Record<string, unknown>, key: string): string | null {
  const v = obj[key];
  return typeof v === "string" ? v : null;
}

/** Preserves whitespace-only strings (e.g. " " and "\n") while treating "" as absent. */
function readNonEmptyRawString(obj: Record<string, unknown>, key: string): string | null {
  const v = obj[key];
  return typeof v === "string" && v.length > 0 ? v : null;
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
  const raw = readString(obj, "thinking_phase") ?? readString(obj, "thinkingPhase");
  return raw === "start" || raw === "delta" || raw === "end" ? raw : null;
}

function extractDeltaFromNestedEvent(
  ev: Record<string, unknown> | null
): ExtractedStreamingDelta {
  if (!ev) return EMPTY_STREAMING_DELTA;
  const evType = readString(ev, "type");
  if (evType === "thinking_start") {
    const initialThinking =
      readNonEmptyRawString(ev, "delta") ??
      readNonEmptyRawString(ev, "thinking") ??
      readNonEmptyRawString(ev, "reasoning") ??
      readNonEmptyRawString(ev, "reasoning_content");
    return {
      delta: null,
      thinkingDelta: initialThinking,
      content: null,
      thinkingContent: null,
      thinkingPhase: "start",
    };
  }
  if (evType === "thinking_end") {
    return {
      delta: null,
      thinkingDelta: null,
      content: null,
      thinkingContent:
        readNonEmptyRawString(ev, "content") ??
        readNonEmptyRawString(ev, "thinking") ??
        readNonEmptyRawString(ev, "reasoning") ??
        readNonEmptyRawString(ev, "reasoning_content") ??
        readNonEmptyRawString(ev, "text"),
      thinkingPhase: "end",
    };
  }
  if (evType === "thinking_delta" || evType === "reasoning_delta") {
    return {
      delta: null,
      thinkingDelta:
        readNonEmptyRawString(ev, "delta") ??
        readNonEmptyRawString(ev, "thinking") ??
        readNonEmptyRawString(ev, "reasoning") ??
        readNonEmptyRawString(ev, "reasoning_content") ??
        readNonEmptyRawString(ev, "text"),
      content: null,
      thinkingContent: null,
      thinkingPhase: "delta",
    };
  }
  if (evType === "text_delta") {
    return {
      delta: readNonEmptyRawString(ev, "delta") ?? readNonEmptyRawString(ev, "text"),
      thinkingDelta: null,
      content: null,
      thinkingContent: null,
      thinkingPhase: null,
    };
  }
  if (evType === "text_end") {
    return {
      delta: null,
      thinkingDelta: null,
      content: readNonEmptyRawString(ev, "content") ?? readNonEmptyRawString(ev, "text"),
      thinkingContent: null,
      thinkingPhase: null,
    };
  }
  if (evType === "content_block_delta") {
    const innerDelta = ev["delta"];
    if (isRecord(innerDelta)) {
      return extractDeltaFromNestedEvent(innerDelta);
    }
    const thinkingDelta =
      readNonEmptyRawString(ev, "thinking_delta") ??
      readNonEmptyRawString(ev, "thinkingDelta") ??
      readNonEmptyRawString(ev, "thinking") ??
      readNonEmptyRawString(ev, "reasoning") ??
      readNonEmptyRawString(ev, "reasoning_content");
    return {
      delta: readNonEmptyRawString(ev, "delta") ?? readNonEmptyRawString(ev, "text"),
      thinkingDelta,
      content: null,
      thinkingContent: null,
      thinkingPhase: thinkingDelta !== null ? "delta" : null,
    };
  }
  // Guard: never let non-prose nested event types (e.g. toolcall_delta, input_json_delta)
  // fall through and leak into prose `delta` or `thinkingDelta`.
  if (evType !== null) {
    return EMPTY_STREAMING_DELTA;
  }
  const nestedDelta = ev["delta"];
  if (isRecord(nestedDelta)) {
    return extractDeltaFromNestedEvent(nestedDelta);
  }
  const thinkingDelta =
    readNonEmptyRawString(ev, "thinking_delta") ??
    readNonEmptyRawString(ev, "thinkingDelta") ??
    readNonEmptyRawString(ev, "thinking") ??
    readNonEmptyRawString(ev, "reasoning") ??
    readNonEmptyRawString(ev, "reasoning_content");
  return {
    delta: readNonEmptyRawString(ev, "delta") ?? readNonEmptyRawString(ev, "text"),
    thinkingDelta,
    content: null,
    thinkingContent: null,
    thinkingPhase: thinkingDelta !== null ? "delta" : null,
  };
}

function readNumber(obj: Record<string, unknown>, key: string): number | null {
  const v = obj[key];
  return typeof v === "number" && Number.isFinite(v) ? v : null;
}

function readBool(obj: Record<string, unknown>, key: string): boolean | null {
  const v = obj[key];
  return typeof v === "boolean" ? v : null;
}

function isDialogKind(raw: string | null): raw is DialogKind {
  return raw === "select" || raw === "confirm" || raw === "input" || raw === "editor";
}

function isThinkingLevel(raw: string | null): raw is ThinkingLevel {
  return (
    raw === "off" ||
    raw === "minimal" ||
    raw === "low" ||
    raw === "medium" ||
    raw === "high" ||
    raw === "xhigh"
  );
}

function readStringArray(obj: Record<string, unknown>, key: string): readonly string[] | null {
  const v = obj[key];
  if (!Array.isArray(v)) return null;
  return v.filter((item): item is string => typeof item === "string");
}

function unwrapToolOutputString(rawStr: string): string {
  const trimmed = rawStr.trim();
  if (trimmed.startsWith("{")) {
    try {
      const parsed: unknown = JSON.parse(trimmed);
      if (isRecord(parsed)) {
        const extracted = extractMessageContentParts(parsed);
        if (extracted.text !== null) return extracted.text;
        const fallback =
          readString(parsed, "output") ?? readString(parsed, "text");
        if (fallback !== null) return fallback;
      }
    } catch {
      // Not valid JSON; preserve the raw string.
    }
  }
  return rawStr;
}

function unwrapToolOutputValue(value: unknown): string | null {
  if (typeof value === "string") {
    return unwrapToolOutputString(value);
  }
  if (isRecord(value)) {
    const extracted = extractMessageContentParts(value);
    if (extracted.text !== null) return extracted.text;
    const resultText =
      readString(value, "output") ?? readString(value, "text");
    if (resultText !== null) return unwrapToolOutputString(resultText);
  }
  return null;
}

function extractPartialToolOutput(raw: Record<string, unknown>): string | null {
  const direct =
    readString(raw, "partial_output") ??
    readString(raw, "partialOutput") ??
    readString(raw, "output") ??
    readString(raw, "delta") ??
    readString(raw, "text") ??
    readString(raw, "result");
  if (direct !== null) return unwrapToolOutputString(direct);

  const partialResult = raw["partialResult"] ?? raw["partial_result"] ?? raw["result"];
  return unwrapToolOutputValue(partialResult);
}

function readMessageId(
  raw: Record<string, unknown>,
  directMsg: Record<string, unknown> | null
): string | null {
  return (
    readString(raw, "message_id") ??
    readString(raw, "messageId") ??
    (directMsg
      ? readString(directMsg, "id") ??
        readString(directMsg, "messageId") ??
        readString(directMsg, "message_id")
      : null)
  );
}

function extractMessageContentParts(
  messageObj: Record<string, unknown> | null
): { readonly text: string | null; readonly thinking: string | null } {
  if (!messageObj) return { text: null, thinking: null };
  const fallbackThinking =
    readString(messageObj, "thinking") ??
    readString(messageObj, "reasoning") ??
    readString(messageObj, "reasoning_content");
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
    const blockType = readString(item, "type");
    if (blockType === "text" || blockType === null) {
      const t = readString(item, "text");
      if (t) textParts.push(t);
    } else if (
      blockType === "thinking" ||
      blockType === "reasoning" ||
      blockType === "reasoning_content"
    ) {
      const th =
        readString(item, "thinking") ??
        readString(item, "reasoning") ??
        readString(item, "reasoning_content") ??
        readString(item, "text");
      if (th) thinkingParts.push(th);
    }
  }
  const combinedThinking =
    thinkingParts.length > 0 ? thinkingParts.join("\n") : fallbackThinking;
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
  const type = readString(raw, "type");
  switch (type) {
    case "agent_start":
      return { type: "agent_start" };
    case "turn_start":
      return { type: "turn_start" };
    case "turn_end":
      return { type: "turn_end", summary: readString(raw, "summary") };
    case "agent_settled":
    case "agent_end":
      return { type: "agent_settled", summary: readString(raw, "summary") };
    case "message_start": {
      const directMsg = isRecord(raw["message"]) ? raw["message"] : null;
      return {
        type,
        message_id: readMessageId(raw, directMsg),
        role: readString(raw, "role") ?? (directMsg ? readString(directMsg, "role") : null),
      };
    }
    case "message_update":
    case "content_block_delta": {
      const directMsg = isRecord(raw["message"]) ? raw["message"] : null;
      const messageId = readMessageId(raw, directMsg);
      let delta = readNonEmptyRawString(raw, "delta");
      let thinkingDelta =
        readNonEmptyRawString(raw, "thinking_delta") ??
        readNonEmptyRawString(raw, "thinkingDelta") ??
        readNonEmptyRawString(raw, "reasoning_delta") ??
        readNonEmptyRawString(raw, "reasoningDelta") ??
        readNonEmptyRawString(raw, "reasoning") ??
        readNonEmptyRawString(raw, "reasoning_content");
      let content: string | null = null;
      let thinkingContent: string | null =
        readNonEmptyRawString(raw, "thinking_content") ??
        readNonEmptyRawString(raw, "thinkingContent");
      let thinkingPhase: ThinkingPhase | null = readThinkingPhase(raw);

      if (!delta && !thinkingDelta && !thinkingContent && !thinkingPhase) {
        const nestedEvent =
          (isRecord(raw["delta"]) ? raw["delta"] : null) ??
          (isRecord(raw["assistantMessageEvent"]) ? raw["assistantMessageEvent"] : null) ??
          (isRecord(raw["assistant_message_event"]) ? raw["assistant_message_event"] : null) ??
          (isRecord(raw["content_block_delta"]) ? raw["content_block_delta"] : null);
        if (nestedEvent) {
          const extracted = extractDeltaFromNestedEvent(nestedEvent);
          delta = extracted.delta;
          thinkingDelta = extracted.thinkingDelta;
          content = extracted.content;
          thinkingContent = extracted.thinkingContent;
          thinkingPhase = extracted.thinkingPhase;
        }
      }
      return {
        type: "message_update",
        message_id: messageId,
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
          readString(raw, "stop_reason") ??
          readString(raw, "stopReason") ??
          (directMsg
            ? readString(directMsg, "stopReason") ?? readString(directMsg, "stop_reason")
            : null),
        role: readString(raw, "role") ?? (directMsg ? readString(directMsg, "role") : null),
        text: readString(raw, "text") ?? directExtracted.text,
        thinking: readString(raw, "thinking") ?? directExtracted.thinking,
        error_message:
          readString(raw, "error_message") ??
          readString(raw, "errorMessage") ??
          (directMsg
            ? readString(directMsg, "errorMessage") ??
              readString(directMsg, "error_message") ??
              readString(directMsg, "error")
            : null),
      };
    }
    case "tool_execution_start":
      return {
        type,
        tool_call_id:
          readString(raw, "tool_call_id") ??
          readString(raw, "toolCallId") ??
          readString(raw, "id"),
        tool_name:
          readString(raw, "tool_name") ??
          readString(raw, "toolName") ??
          readString(raw, "name"),
      };
    case "tool_execution_update":
      return {
        type,
        tool_call_id:
          readString(raw, "tool_call_id") ??
          readString(raw, "toolCallId") ??
          readString(raw, "id"),
        tool_name:
          readString(raw, "tool_name") ??
          readString(raw, "toolName") ??
          readString(raw, "name"),
        partial_output: extractPartialToolOutput(raw),
      };
    case "tool_execution_end": {
      const result = extractPartialToolOutput(raw);
      return {
        type,
        tool_call_id:
          readString(raw, "tool_call_id") ??
          readString(raw, "toolCallId") ??
          readString(raw, "id"),
        tool_name:
          readString(raw, "tool_name") ??
          readString(raw, "toolName") ??
          readString(raw, "name"),
        is_error: readBool(raw, "is_error") ?? readBool(raw, "isError") ?? false,
        ...(result !== null ? { result } : {}),
      };
    }
    case "queue_update":
      return {
        type,
        pending_count:
          readNumber(raw, "pending_count") ??
          readNumber(raw, "pendingCount") ??
          readNumber(raw, "count"),
      };
    case "auto_retry_start":
      return {
        type,
        attempt: readNumber(raw, "attempt"),
        max_attempts: readNumber(raw, "max_attempts") ?? readNumber(raw, "maxAttempts"),
        delay_ms: readNumber(raw, "delay_ms") ?? readNumber(raw, "delayMs"),
        error_message:
          readString(raw, "error_message") ??
          readString(raw, "errorMessage") ??
          readString(raw, "error") ??
          readString(raw, "reason"),
      };
    case "auto_retry_end":
      return {
        type,
        attempt: readNumber(raw, "attempt"),
        success: readBool(raw, "success"),
        final_error:
          readString(raw, "final_error") ??
          readString(raw, "finalError") ??
          readString(raw, "errorMessage") ??
          readString(raw, "error_message") ??
          readString(raw, "error"),
      };
    case "error":
    case "extension_error": {
      const message =
        readString(raw, "message") ??
        readString(raw, "error") ??
        readString(raw, "errorMessage") ??
        readString(raw, "error_message") ??
        readString(raw, "detail") ??
        readString(raw, "reason");
      return {
        type: "error",
        message: message && message.trim().length > 0 ? message : "Unknown error",
      };
    }
    case "process_exited":
      return {
        type,
        exit_code: readNumber(raw, "exit_code") ?? readNumber(raw, "exitCode"),
        stderr_tail: readString(raw, "stderr_tail") ?? readString(raw, "stderrTail"),
      };
    case "extension_ui_request": {
      const id = readString(raw, "id");
      const kind = readString(raw, "kind");
      if (!id || !isDialogKind(kind)) return null;
      const rawOpts = raw["options"];
      const options = Array.isArray(rawOpts)
        ? rawOpts.filter((item): item is string => typeof item === "string")
        : [];
      return {
        type,
        id,
        kind,
        title: readString(raw, "title"),
        options,
        timeout_ms: readNumber(raw, "timeout_ms"),
      };
    }
    case "extension_snackbar": {
      const id = readString(raw, "id");
      const message = readString(raw, "message");
      if (!id || !message) return null;
      const tone = readString(raw, "tone") === "error" ? "error" : "info";
      return { type, id, message, tone };
    }
    case "extension_widget": {
      const id = readString(raw, "id");
      const title = readString(raw, "title");
      const body = readString(raw, "body");
      if (!id || !title || !body) return null;
      return {
        type,
        id,
        title,
        body,
        dismissed: readBool(raw, "dismissed") ?? false,
      };
    }
    case "compaction_start":
      return {
        type,
        reason: readString(raw, "reason"),
      };
    case "compaction_end":
      return {
        type,
        aborted: readBool(raw, "aborted") ?? false,
        will_retry: readBool(raw, "will_retry") ?? readBool(raw, "willRetry") ?? false,
        error_message:
          readString(raw, "error_message") ?? readString(raw, "errorMessage"),
        summary: readString(raw, "result") ?? readString(raw, "summary"),
      };
    case "bash_execution_update": {
      const output =
        readString(raw, "output") ??
        readString(raw, "chunk") ??
        readString(raw, "delta");
      return {
        type,
        command: readString(raw, "command"),
        output,
        is_error: readBool(raw, "is_error") ?? readBool(raw, "isError") ?? false,
        chunk: output,
        done: readBool(raw, "done") ?? false,
        exit_code: readNumber(raw, "exit_code") ?? readNumber(raw, "exitCode"),
      };
    }
    case "session_info_changed":
      return {
        type,
        session_id: readString(raw, "session_id") ?? readString(raw, "sessionId"),
        name:
          readString(raw, "name") ??
          readString(raw, "sessionName") ??
          readString(raw, "session_name"),
      };
    case "thinking_level_changed": {
      const rawLevel =
        readString(raw, "level") ??
        readString(raw, "thinkingLevel") ??
        readString(raw, "thinking_level");
      if (!isThinkingLevel(rawLevel)) return null;
      return {
        type,
        level: rawLevel,
      };
    }
    case "extension_ui_effect": {
      const method = readString(raw, "method");
      if (!method) return null;
      const notifyType =
        readString(raw, "notifyType") ?? readString(raw, "notify_type");
      const statusKey =
        readString(raw, "statusKey") ?? readString(raw, "status_key");
      const statusText =
        readString(raw, "statusText") ?? readString(raw, "status_text");
      const widgetKey =
        readString(raw, "widgetKey") ?? readString(raw, "widget_key");
      const widgetLines =
        readStringArray(raw, "widgetLines") ?? readStringArray(raw, "widget_lines");
      return {
        type,
        method,
        message: readString(raw, "message"),
        notifyType,
        notify_type: notifyType,
        statusKey,
        status_key: statusKey,
        statusText,
        status_text: statusText,
        widgetKey,
        widget_key: widgetKey,
        widgetLines,
        widget_lines: widgetLines,
        title: readString(raw, "title"),
        text: readString(raw, "text"),
      };
    }
    default:
      return null;
  }
}

export function parsePiBashResult(raw: unknown): PiBashResult {
  const data = isRecord(raw) ? raw : {};
  return {
    output: readString(data, "output") ?? "",
    exitCode: readNumber(data, "exitCode"),
    cancelled: data.cancelled === true,
    truncated: data.truncated === true,
    fullOutputPath: readString(data, "fullOutputPath"),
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
    if (parsed.username || parsed.password) {
      return "Base URL must not embed credentials.";
    }
    if (parsed.search || parsed.hash) {
      return "Base URL must not contain query parameters or fragments.";
    }
    return null;
  } catch {
    return "Base URL is not a valid URL.";
  }
}

export function validateExternalSignInUrl(url: string): string | null {
  const trimmed = url.trim();
  if (!trimmed) return null;
  try {
    const parsed = new URL(trimmed);
    if (parsed.protocol !== "https:") {
      return "External sign-in URL must use https://.";
    }
    return null;
  } catch {
    return "External sign-in URL is not a valid URL.";
  }
}

const previewRuntime = new BrowserPreviewRuntime();

// ============================================================
// Typed Tauri IPC Client (with Seamless Browser Preview Mode)
// ============================================================

export const tauriApi = {
  isDesktop: isTauriRuntime,

  async listenPiEvents(handler: (event: PiUiEvent) => void): Promise<UnlistenFn> {
    if (!isTauriRuntime()) {
      return previewRuntime.subscribe(handler);
    }
    return tauriApi.listenWorkspaceEvents(event => {
      if (event.kind === "pi") handler(event.payload);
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

  async bootstrapPiWorkspace(expectedGeneration = "0"): Promise<PiBootstrapData | null> {
    if (!isTauriRuntime()) {
      return previewRuntime.bootstrap();
    }
    await invoke<void>("pi_bootstrap", { expectedGeneration });
    return null;
  },

  async switchSession(session: PiSessionSummary, expectedGeneration = "0"): Promise<SessionWithMessages | null> {
    if (!isTauriRuntime()) {
      return previewRuntime.switchSession(session.id);
    }
    await invoke<void>("pi_switch_session", { expectedGeneration,
      sessionId: session.id,
      projectId: session.projectId,
    });
    return null;
  },

  async newSession(projectId: string, parentSession?: string, expectedGeneration = "0"): Promise<SessionWithMessages | null> {
    if (!isTauriRuntime()) {
      return { session: previewRuntime.newSession(projectId, parentSession), messages: [] };
    }
    await invoke<void>("pi_new_session", { expectedGeneration,
      projectId,
      parentSession: parentSession ?? null,
    });
    return null;
  },

  async renameSession(
    session: PiSessionSummary,
    name: string, expectedGeneration = "0"): Promise<PiSessionSummary | null> {
    if (!isTauriRuntime()) {
      return previewRuntime.renameSession(session.id, name);
    }
    await invoke<void>("pi_set_session_name", { expectedGeneration,
      projectId: session.projectId,
      sessionId: session.id,
      name,
    });
    return null;
  },

  async piArchiveSession(sessionId: string, archived: boolean, expectedGeneration = "0"): Promise<PiBootstrapData | null> {
    if (!isTauriRuntime()) {
      return previewRuntime.archiveSession(sessionId, archived);
    }
    await invoke<void>("pi_archive_session", { expectedGeneration, sessionId, archived });
    return null;
  },

  async piDeleteSession(sessionId: string, expectedGeneration = "0"): Promise<PiBootstrapData | null> {
    if (!isTauriRuntime()) {
      return previewRuntime.deleteSession(sessionId);
    }
    await invoke<void>("pi_delete_session", { expectedGeneration, sessionId });
    return null;
  },

  async getHistoryTree(expectedGeneration = "0"): Promise<readonly HistoryTreeNode[]> {
    if (!isTauriRuntime()) {
      return previewRuntime.getHistoryTree();
    }
    return invoke<HistoryTreeNode[]>("pi_get_tree", { expectedGeneration });
  },

  async getForkCandidates(expectedGeneration = "0"): Promise<readonly ForkCandidate[]> {
    if (!isTauriRuntime()) {
      return previewRuntime.getForkCandidates();
    }
    return invoke<ForkCandidate[]>("pi_get_fork_messages", { expectedGeneration });
  },

  async forkSession(
    entryId: string, expectedGeneration = "0"): Promise<SessionWithMessages | null> {
    if (!isTauriRuntime()) {
      return previewRuntime.forkAt(entryId);
    }
    await invoke<void>("pi_fork", { expectedGeneration,
      entryId,
    });
    return null;
  },

  async cloneSession(
    entryId?: string, expectedGeneration = "0"): Promise<SessionWithMessages | null> {
    if (!isTauriRuntime()) {
      return previewRuntime.cloneSession();
    }
    await invoke<void>("pi_clone", { expectedGeneration,
      entryId: entryId ?? null,
    });
    return null;
  },

  async exportSessionHtml(outputPath?: string, expectedGeneration = "0"): Promise<ExportHtmlResult> {
    if (!isTauriRuntime()) {
      return previewRuntime.exportHtml();
    }
    return invoke<ExportHtmlResult>("pi_export_html", { expectedGeneration,
      outputPath: outputPath ?? null,
    });
  },

  async setModel(provider: string, modelId: string, expectedGeneration = "0"): Promise<ModelOption> {
    if (!isTauriRuntime()) {
      return previewRuntime.setModel(provider, modelId);
    }
    return invoke<ModelOption>("pi_set_model", { expectedGeneration, provider, modelId });
  },

  async setThinkingLevel(level: ThinkingLevel, expectedGeneration = "0"): Promise<ThinkingLevel> {
    if (!isTauriRuntime()) {
      return previewRuntime.setThinkingLevel(level);
    }
    return invoke<ThinkingLevel>("pi_set_thinking_level", { expectedGeneration, level });
  },

  async sendPrompt(
    message: string,
    images: readonly PendingAttachment[],
    target: { readonly projectId: string; readonly sessionId: string }, expectedGeneration = "0"): Promise<void> {
    if (!isTauriRuntime()) {
      previewRuntime.sendPrompt(message, images);
      return;
    }
    await invoke<void>("pi_prompt", { expectedGeneration, message, images, ...target });
  },

  async steer(message: string, images: readonly PendingAttachment[], expectedGeneration = "0"): Promise<void> {
    if (!isTauriRuntime()) {
      previewRuntime.steer(message);
      return;
    }
    await invoke<void>("pi_steer", { expectedGeneration, message, images });
  },

  async followUp(message: string, images: readonly PendingAttachment[], expectedGeneration = "0"): Promise<void> {
    if (!isTauriRuntime()) {
      previewRuntime.followUp(message);
      return;
    }
    await invoke<void>("pi_follow_up", { expectedGeneration, message, images });
  },

  async clearQueue(expectedGeneration = "0"): Promise<void> {
    if (!isTauriRuntime()) {
      previewRuntime.clearQueue();
      return;
    }
    await invoke<void>("pi_clear_queue", { expectedGeneration });
  },

  async abort(expectedGeneration = "0"): Promise<void> {
    if (!isTauriRuntime()) {
      previewRuntime.abort();
      return;
    }
    await invoke<void>("pi_abort", { expectedGeneration });
  },

  async abortRetry(expectedGeneration = "0"): Promise<void> {
    if (!isTauriRuntime()) {
      previewRuntime.abortRetry();
      return;
    }
    await invoke<void>("pi_abort_retry", { expectedGeneration });
  },

  async compactSession(customInstructions?: string, expectedGeneration = "0"): Promise<void> {
    if (!isTauriRuntime()) {
      previewRuntime.compactSession(customInstructions);
      return;
    }
    await invoke<void>("pi_compact", { expectedGeneration,
      customInstructions: customInstructions ?? null,
    });
  },

  async piPickProjectFolder(): Promise<string | null> {
    if (!isTauriRuntime()) {
      return previewRuntime.pickProjectFolder();
    }
    return invoke<string | null>("pi_pick_project_folder");
  },

  async piAddProject(path: string, expectedGeneration = "0"): Promise<PiBootstrapData | null> {
    if (!isTauriRuntime()) {
      return previewRuntime.addProject(path);
    }
    await invoke<void>("pi_add_project", { expectedGeneration, path });
    return null;
  },

  async piRemoveProject(path: string, expectedGeneration = "0"): Promise<PiBootstrapData | null> {
    if (!isTauriRuntime()) {
      return previewRuntime.removeProject(path);
    }
    await invoke<void>("pi_remove_project", { expectedGeneration, path });
    return null;
  },

  async piSwitchProject(path: string, expectedGeneration = "0"): Promise<PiBootstrapData | null> {
    if (!isTauriRuntime()) {
      return previewRuntime.switchProject(path);
    }
    await invoke<void>("pi_switch_project", { expectedGeneration, path });
    return null;
  },

  async piBash(command: string, excludeFromContext = false, expectedGeneration = "0"): Promise<PiBashResult | null> {
    if (!isTauriRuntime()) {
      return previewRuntime.runBash(command);
    }
    await invoke<void>("pi_bash", { command, excludeFromContext, expectedGeneration });
    return null;
  },

  async piAbortBash(expectedGeneration = "0"): Promise<void> {
    if (!isTauriRuntime()) {
      previewRuntime.abortBash();
      return;
    }
    await invoke<void>("pi_abort_bash", { expectedGeneration });
  },

  async piGetSessionStats(expectedGeneration = "0"): Promise<PiSessionStats> {
    if (!isTauriRuntime()) {
      return previewRuntime.getSessionStats();
    }
    return invoke<PiSessionStats>("pi_get_session_stats", { expectedGeneration });
  },

  async piGetLastAssistantText(expectedGeneration = "0"): Promise<string | null> {
    if (!isTauriRuntime()) {
      return previewRuntime.getLastAssistantText();
    }
    return invoke<string | null>("pi_get_last_assistant_text", { expectedGeneration });
  },

  async piSetAutoCompaction(enabled: boolean, expectedGeneration = "0"): Promise<void> {
    if (!isTauriRuntime()) {
      return;
    }
    await invoke<void>("pi_set_auto_compaction", { expectedGeneration, enabled });
  },

  async piSetAutoRetry(enabled: boolean, expectedGeneration = "0"): Promise<void> {
    if (!isTauriRuntime()) {
      return;
    }
    await invoke<void>("pi_set_auto_retry", { expectedGeneration, enabled });
  },

  async piSetSteeringMode(mode: PiQueueMode, expectedGeneration = "0"): Promise<void> {
    if (!isTauriRuntime()) {
      return;
    }
    await invoke<void>("pi_set_steering_mode", { expectedGeneration, mode });
  },

  async piSetFollowUpMode(mode: PiQueueMode, expectedGeneration = "0"): Promise<void> {
    if (!isTauriRuntime()) {
      return;
    }
    await invoke<void>("pi_set_follow_up_mode", { expectedGeneration, mode });
  },

  async piCycleModel(expectedGeneration = "0"): Promise<PiCycleModelPayload | null> {
    if (!isTauriRuntime()) {
      return previewRuntime.cycleModel();
    }
    return invoke<PiCycleModelPayload | null>("pi_cycle_model", { expectedGeneration });
  },

  async piCycleThinkingLevel(expectedGeneration = "0"): Promise<PiCycleThinkingPayload | null> {
    if (!isTauriRuntime()) {
      return previewRuntime.cycleThinkingLevel();
    }
    return invoke<PiCycleThinkingPayload | null>("pi_cycle_thinking_level", { expectedGeneration });
  },

  async piRevertTurn(
    entryId: string,
    revertCode: boolean,
    userTurnIndex?: number,
    promptText?: string, expectedGeneration = "0"): Promise<RevertTurnResult | RevertTurnReport> {
    if (!isTauriRuntime()) {
      return previewRuntime.revertTurn(entryId, revertCode, userTurnIndex, promptText);
    }
    return invoke<RevertTurnReport>("pi_revert_turn", { expectedGeneration,
      entryId,
      revertCode,
      userTurnIndex: userTurnIndex ?? null,
      promptText: promptText ?? null,
    });
  },

  async piRedoRevert(expectedGeneration = "0"): Promise<RedoRevertResult> {
    if (!isTauriRuntime()) {
      return previewRuntime.redoRevert();
    }
    return invoke<RedoRevertResult>("pi_redo_revert", { expectedGeneration });
  },

  async openExternalUrl(url: string): Promise<void> {
    if (!isTauriRuntime()) {
      if (typeof window !== "undefined") {
        window.open(url, "_blank", "noopener,noreferrer");
      }
      return;
    }
    await invoke<void>("pi_open_external_url", { url });
  },

  async respondExtensionUi(dialogId: string, answer: ExtensionUiAnswer, expectedGeneration = "0"): Promise<void> {
    if (!isTauriRuntime()) {
      previewRuntime.respondExtensionUi(dialogId, answer);
      return;
    }
    await invoke<void>("pi_extension_ui_response", { expectedGeneration, dialogId, answer });
  },

  // --- Provider CRUD (exact Rust commands in desktop/src-tauri/src/providers.rs) ---
  async scanProviderModels(input: ProviderModelScanInput): Promise<readonly string[]> {
    if (!isTauriRuntime()) {
      throw new Error("Model scanning requires the desktop app. Add model IDs manually in browser preview.");
    }
    return invoke<string[]>("scan_provider_models", { input });
  },

  async listProviders(): Promise<readonly PublicProviderProfile[]> {
    if (!isTauriRuntime()) {
      return previewRuntime.listProviders();
    }
    return invoke<PublicProviderProfile[]>("list_providers");
  },

  async upsertProvider(input: ProviderProfileInput): Promise<PublicProviderProfile> {
    if (!isTauriRuntime()) {
      return previewRuntime.upsertProvider(input);
    }
    return invoke<PublicProviderProfile>("upsert_provider", { input });
  },

  async deleteProvider(id: string): Promise<boolean> {
    if (!isTauriRuntime()) {
      return previewRuntime.deleteProvider(id);
    }
    return invoke<boolean>("delete_provider", { id });
  },

  // --- Verity Orchestration Commands (exact Rust commands in verity_bridge.rs) ---
  async listRunLog(repoPath: string): Promise<readonly string[]> {
    if (!isTauriRuntime()) {
      return [];
    }
    return invoke<string[]>("list_run_log", { repoPath });
  },

  async delegate(input: DelegationRequest): Promise<DelegationResult> {
    if (!isTauriRuntime()) throw new Error("Native delegation is unavailable in browser preview. No worker or checker ran.");
    return parseDelegationResult(await invoke<unknown>("delegate_subagent", { input }));
  },

  async listDelegationResults(repoPath: string): Promise<DelegationResult[]> {
    if (!isTauriRuntime()) return [];
    const results = await invoke<unknown>("list_delegation_results", { repoPath });
    if (!Array.isArray(results)) throw new Error("Invalid delegation result list");
    return results.map(parseDelegationResult);
  },

  async cancelDelegation(repoPath: string, taskId: string): Promise<void> {
    if (!isTauriRuntime()) throw new Error("Cancellation requires the native runtime");
    await invoke<void>("cancel_delegation", { repoPath, taskId });
  },

  async cleanupDelegation(repoPath: string, taskId: string, expectedCandidate: string): Promise<DelegationResult> {
    if (!isTauriRuntime()) throw new Error("Cleanup requires the native runtime");
    const result = parseDelegationResult(await invoke<unknown>("cleanup_delegation", { repoPath, taskId, expectedCandidate }));
    if (!result.cleaned_up || result.task_id !== taskId || result.candidate_commit !== expectedCandidate) throw new Error("Runtime did not confirm cleanup of the expected candidate");
    return result;
  },

  async listHandoffs(repoPath: string): Promise<readonly HandoffView[]> {
    if (!isTauriRuntime()) {
      return [];
    }
    return invoke<HandoffView[]>("list_handoffs", { repoPath });
  },

  async approveAndMergeHandoff(args: {
    repoPath: string;
    taskId: string;
    targetRef: string;
    approvedDigest: string;
  }): Promise<MergeResponse> {
    if (!isTauriRuntime()) throw new Error("Merge approval requires the native runtime");
    return invoke<MergeResponse>("approve_and_merge_handoff", {
      repoPath: args.repoPath,
      taskId: args.taskId,
      targetRef: args.targetRef,
      approvedDigest: args.approvedDigest,
    });
  },
};

