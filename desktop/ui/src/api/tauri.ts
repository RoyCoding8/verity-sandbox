import { invoke } from "@tauri-apps/api/core";
import { listen, type UnlistenFn } from "@tauri-apps/api/event";
import {
  parsePiBashResult,
  parsePiUiEventPayload,
  validateExternalSignInUrl,
  validateProviderBaseUrl,
} from "../lib/piEventParser";
import {
  parseDelegationResult,
  type DelegationRequest,
  type DelegationResult,
} from "../types/delegation";
import type {
  ExportHtmlResult,
  ExtensionUiAnswer,
  ForkCandidate,
  HistoryTreeNode,
  ModelOption,
  PendingAttachment,
  PiBashResult,
  PiBootstrapData,
  PiCycleModelPayload,
  PiCycleThinkingPayload,
  PiQueueMode,
  PiSessionStats,
  PiSessionSummary,
  PiUiEvent,
  PiWorkspaceEvent,
  ProviderModelScanInput,
  ProviderProfileInput,
  PublicProviderProfile,
  RedoRevertResult,
  RevertTurnReport,
  RevertTurnResult,
  SessionWithMessages,
  ThinkingLevel,
} from "../types/pi";
import type {
  HandoffView,
  HygieneViolationView,
  MergeResponse,
  VerdictView,
} from "../types/verity";
import { BrowserPreviewRuntime } from "./browserPreview";

export type { HandoffView, HygieneViolationView, MergeResponse, VerdictView };
export * from "../types/pi";
export {
  parsePiBashResult,
  parsePiUiEventPayload,
  validateExternalSignInUrl,
  validateProviderBaseUrl,
};

// ============================================================
// Runtime Detection & IPC Wrappers
// ============================================================

export function isTauriRuntime(): boolean {
  return (
    typeof window !== "undefined" &&
    "__TAURI_INTERNALS__" in window &&
    (window as unknown as { __TAURI_INTERNALS__?: unknown }).__TAURI_INTERNALS__ !== undefined
  );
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
