import type { UnlistenFn } from "@tauri-apps/api/event";
import {
  validateExternalSignInUrl,
  validateProviderBaseUrl,
  type ExportHtmlResult,
  type ExtensionUiAnswer,
  type ForkCandidate,
  type HistoryTreeNode,
  type ModelOption,
  type PendingAttachment,
  type PiBashResult,
  type PiBootstrapData,
  type PiChatMessage,
  type PiCommandInfo,
  type PiCycleModelPayload,
  type PiCycleThinkingPayload,
  type PiProject,
  type PiQueueMode,
  type PiSessionStats,
  type PiSessionSummary,
  type PiUiEvent,
  type ProviderProfileInput,
  type PublicProviderProfile,
  type RedoRevertResult,
  type RevertTurnResult,
  type SessionWithMessages,
  type SlashOrSkillCommand,
  type ThinkingLevel,
  type TurnCheckpointView,
} from "./tauri";

// ============================================================
// Interactive In-Memory Browser Preview Engine
// ============================================================

type EventListener = (event: PiUiEvent) => void;

export class BrowserPreviewRuntime {
  private listeners = new Set<EventListener>();
  private timers: ReturnType<typeof setTimeout>[] = [];
  private seq = 100;
  private streamGeneration = 0;
  private streaming = false;
  private retrying = false;
  private pendingQueue: string[] = [];

  private projects: PiProject[] = [
    { id: "proj-verity", name: "verity", path: "/workspace/verity" },
    { id: "proj-pi-ext", name: "pi-extensions", path: "/workspace/pi-extensions" },
  ];

  private sessions: PiSessionSummary[] = [
    {
      id: "sess-1",
      projectId: "proj-verity",
      name: "Kani scope verification",
      path: "/workspace/verity/.pi/sessions/sess-1.jsonl",
      updatedAt: "2m ago",
      messageCount: 2,
    },
    {
      id: "sess-2",
      projectId: "proj-verity",
      name: "MD3 desktop workspace",
      path: "/workspace/verity/.pi/sessions/sess-2.jsonl",
      updatedAt: "18m ago",
      messageCount: 1,
    },
    {
      id: "sess-3",
      projectId: "proj-pi-ext",
      name: "Extension UI bridge",
      path: "/workspace/pi-extensions/.pi/sessions/sess-3.jsonl",
      updatedAt: "1h ago",
      messageCount: 1,
    },
  ];

  private activeProjectId = "proj-verity";
  private activeSessionId = "sess-1";

  private messagesBySession = new Map<string, PiChatMessage[]>([
    [
      "sess-1",
      [
        {
          id: "msg-1",
          role: "user",
          content: "Verify that `check_scope` rejects path traversal outside the write scope.",
          timestamp: "10:12 AM",
        },
        {
          id: "msg-2",
          role: "assistant",
          content: [
            "Checked `crates/verity-core/src/scope.rs` and ran the Kani harness.",
            "",
            "- **Segment boundary check**: `within(path, prefix)` compares path segments rather than raw prefixes.",
            "- **Reachability**: `kani::cover!` probes for both accept and reject paths passed with 0 hygiene violations.",
            "",
            "```rust",
            "pub fn check_scope(changed: &[RelPath], write_scope: &[RelPath], forbidden: &[RelPath]) -> Result<(), ScopeError>",
            "```",
          ].join("\n"),
          timestamp: "10:12 AM",
          toolCalls: [
            { id: "tc-init-1", name: "read", status: "done", detail: "scope.rs" },
            { id: "tc-init-2", name: "bash", status: "done", detail: "cargo kani" },
          ],
        },
      ],
    ],
    [
      "sess-2",
      [
        {
          id: "msg-20",
          role: "user",
          content: "Wire up dynamic Material Design 3 tokens from `#1A5FB4`.",
          timestamp: "9:55 AM",
        },
      ],
    ],
    [
      "sess-3",
      [
        {
          id: "msg-30",
          role: "assistant",
          content: "Ready to test FIFO `select`, `confirm`, `input`, and `editor` extension dialogs.",
          timestamp: "9:10 AM",
        },
      ],
    ],
  ]);

  private models: ModelOption[] = [
    { provider: "anthropic", modelId: "claude-sonnet-5-5", label: "Claude Sonnet 5.5" },
    { provider: "openai", modelId: "gpt-6.1-sol", label: "GPT-6.1 Sol" },
    { provider: "google", modelId: "gemini-2.5-pro", label: "Gemini 2.5 Pro" },
    { provider: "local-vllm", modelId: "qwen-2.5-coder-32b", label: "Qwen 2.5 Coder 32B" },
  ];

  private selectedModel: ModelOption = this.models[0];
  private thinkingLevels: readonly ThinkingLevel[] = ["off", "minimal", "low", "medium", "high", "xhigh"];
  private thinkingLevel: ThinkingLevel = "medium";
  private autoCompactionEnabled = true;
  private autoRetryEnabled = true;
  private steeringMode: PiQueueMode = "one-at-a-time";
  private followUpMode: PiQueueMode = "one-at-a-time";
  private bashRunning = false;
  private lastRevertedFiles: string[] = [];

  private commands: readonly SlashOrSkillCommand[] = [
    { trigger: "/", name: "/compact", description: "Compact conversation history into a summary", insertText: "/compact ", source: "builtin" },
    { trigger: "/", name: "/fork", description: "Fork the current session from a message", insertText: "/fork", source: "builtin" },
    { trigger: "/", name: "/tree", description: "Open searchable session History Tree", insertText: "/tree", source: "builtin" },
    { trigger: "/", name: "/export", description: "Export current session as standalone HTML", insertText: "/export", source: "builtin" },
    { trigger: "/", name: "/retry-demo", description: "Preview auto-retry countdown banner", insertText: "/retry-demo", source: "extension" },
    { trigger: "/", name: "/ext-demo", description: "Trigger FIFO Extension UI dialog + widget", insertText: "/ext-demo", source: "extension" },
    { trigger: "/", name: "skill:kani-verify", description: "Run Kani formal verification skill", insertText: "/skill:kani-verify ", source: "skill", location: ".pi/skills/kani-verify/SKILL.md" },
    { trigger: "/", name: "prompt:scope-audit", description: "Audit git write-scope and hygiene rules", insertText: "/prompt:scope-audit ", source: "prompt", location: ".pi/prompts/scope-audit.md" },
    { trigger: "$", name: "$kani-verify", description: "Run Kani formal verification skill", insertText: "$kani-verify ", source: "skill" },
    { trigger: "$", name: "$scope-audit", description: "Audit git write-scope and hygiene rules", insertText: "$scope-audit ", source: "skill" },
    { trigger: "$", name: "$spec-review", description: "Generate blind back-translation spec summary", insertText: "$spec-review ", source: "skill" },
  ];

  private providers: PublicProviderProfile[] = [
    {
      id: "anthropic",
      name: "Anthropic",
      api: "anthropic-messages",
      base_url: "https://api.anthropic.com/v1",
      sign_in_url: "https://console.anthropic.com",
      models: ["claude-sonnet-5-5", "claude-opus-5"],
      has_api_key: true,
    },
    {
      id: "local-vllm",
      name: "Local vLLM",
      api: "openai-completions",
      base_url: "http://127.0.0.1:8000/v1",
      sign_in_url: null,
      models: ["qwen-2.5-coder-32b"],
      has_api_key: false,
    },
  ];

  subscribe(listener: EventListener): UnlistenFn {
    this.listeners.add(listener);
    return () => {
      this.listeners.delete(listener);
    };
  }

  private emit(event: PiUiEvent): void {
    for (const listener of this.listeners) {
      listener(event);
    }
  }

  private schedule(fn: () => void, ms: number): void {
    const id = globalThis.setTimeout(() => {
      this.timers = this.timers.filter((t) => t !== id);
      fn();
    }, ms);
    this.timers.push(id);
  }

  private clearTimers(): void {
    for (const id of this.timers) {
      globalThis.clearTimeout(id);
    }
    this.timers = [];
  }

  private cancelInFlightWork(): void {
    this.streamGeneration += 1;
    this.clearTimers();
    this.streaming = false;
    this.retrying = false;
    this.pendingQueue = [];
  }

  private nowLabel(): string {
    return new Date().toLocaleTimeString([], { hour: "numeric", minute: "2-digit" });
  }

  bootstrap(): PiBootstrapData {
    const activeProject = this.projects.find((p) => p.id === this.activeProjectId);
    return {
      projects: [...this.projects],
      sessions: [...this.sessions],
      activeProjectId: this.activeProjectId,
      activeProjectPath: activeProject?.path,
      activeSessionId: this.activeSessionId,
      messages: [...(this.messagesBySession.get(this.activeSessionId) ?? [])],
      models: [...this.models],
      selectedModel: this.selectedModel,
      thinkingLevels: this.thinkingLevels,
      thinkingLevel: this.thinkingLevel,
      commands: this.commands,
      providers: [...this.providers],
    };
  }

  switchSession(sessionId: string): SessionWithMessages | null {
    const session = this.sessions.find((entry) => entry.id === sessionId);
    if (!session) return null;
    this.cancelInFlightWork();
    this.activeSessionId = session.id;
    this.activeProjectId = session.projectId;
    return { session, messages: [...(this.messagesBySession.get(session.id) ?? [])] };
  }

  newSession(projectId: string, parentSessionId?: string): PiSessionSummary {
    this.cancelInFlightWork();
    const id = `sess-${++this.seq}`;
    const created: PiSessionSummary = {
      id,
      projectId,
      name: parentSessionId ? `Fork ${this.seq}` : `New session ${this.seq}`,
      path: `/workspace/${projectId}/.pi/sessions/${id}.jsonl`,
      updatedAt: "Just now",
      messageCount: 0,
      parentSessionId,
    };
    this.sessions = [created, ...this.sessions];
    this.messagesBySession.set(id, []);
    this.activeProjectId = projectId;
    this.activeSessionId = id;
    return created;
  }

  renameSession(sessionId: string, name: string): PiSessionSummary | null {
    const trimmed = name.trim();
    if (!trimmed) return null;
    let updated: PiSessionSummary | null = null;
    this.sessions = this.sessions.map((s) => {
      if (s.id === sessionId) {
        updated = { ...s, name: trimmed };
        return updated;
      }
      return s;
    });
    return updated;
  }

  archiveSession(sessionId: string, archived: boolean): PiBootstrapData {
    this.sessions = this.sessions.map((s) =>
      s.id === sessionId ? { ...s, archived } : s
    );
    if (archived && this.activeSessionId === sessionId) {
      this.cancelInFlightWork();
      const nextActive =
        this.sessions.find((s) => s.projectId === this.activeProjectId && !s.archived) ??
        this.sessions.find((s) => !s.archived);
      this.activeSessionId = nextActive?.id ?? "";
      if (nextActive) {
        this.activeProjectId = nextActive.projectId;
      }
    }
    return this.bootstrap();
  }

  deleteSession(sessionId: string): PiBootstrapData {
    if (this.activeSessionId === sessionId) {
      this.cancelInFlightWork();
    }
    this.sessions = this.sessions.filter((s) => s.id !== sessionId);
    this.messagesBySession.delete(sessionId);
    if (this.activeSessionId === sessionId) {
      const nextActive =
        this.sessions.find((s) => s.projectId === this.activeProjectId && !s.archived) ??
        this.newSession(this.activeProjectId);
      this.activeSessionId = nextActive.id;
    }
    return this.bootstrap();
  }

  getHistoryTree(): readonly HistoryTreeNode[] {
    const msgs = this.messagesBySession.get(this.activeSessionId) ?? [];
    return msgs.map((m, idx) => ({
      id: m.id,
      parentId: idx === 0 ? null : msgs[idx - 1].id,
      role: m.role,
      preview: m.content.replace(/\s+/g, " ").slice(0, 120),
      timestamp: m.timestamp,
      depth: idx,
      isActiveBranch: true,
    }));
  }

  getForkCandidates(): readonly ForkCandidate[] {
    const msgs = this.messagesBySession.get(this.activeSessionId) ?? [];
    return msgs
      .filter((m): m is PiChatMessage & { role: "user" | "assistant" } => m.role !== "system")
      .map((m) => ({
        entryId: m.id,
        role: m.role,
        preview: m.content.replace(/\s+/g, " ").slice(0, 140),
        timestamp: m.timestamp,
      }));
  }

  forkAt(entryId: string): { session: PiSessionSummary; messages: readonly PiChatMessage[] } {
    const source = this.messagesBySession.get(this.activeSessionId) ?? [];
    const idx = source.findIndex((m) => m.id === entryId);
    const sliced = idx >= 0 ? source.slice(0, idx + 1) : [...source];
    const forked = this.newSession(this.activeProjectId, this.activeSessionId);
    const renamed = this.renameSession(forked.id, `Fork @ ${entryId}`) ?? forked;
    this.messagesBySession.set(renamed.id, sliced);
    this.sessions = this.sessions.map((s) =>
      s.id === renamed.id ? { ...s, messageCount: sliced.length } : s
    );
    return { session: { ...renamed, messageCount: sliced.length }, messages: sliced };
  }

  cloneSession(): { session: PiSessionSummary; messages: readonly PiChatMessage[] } {
    const source = this.messagesBySession.get(this.activeSessionId) ?? [];
    const current = this.sessions.find((s) => s.id === this.activeSessionId);
    const cloned = this.newSession(this.activeProjectId, this.activeSessionId);
    const renamed =
      this.renameSession(cloned.id, `${current?.name ?? "Session"} (clone)`) ?? cloned;
    this.messagesBySession.set(renamed.id, [...source]);
    this.sessions = this.sessions.map((s) =>
      s.id === renamed.id ? { ...s, messageCount: source.length } : s
    );
    return { session: { ...renamed, messageCount: source.length }, messages: [...source] };
  }

  exportHtml(): ExportHtmlResult {
    const current = this.sessions.find((s) => s.id === this.activeSessionId);
    const msgs = this.messagesBySession.get(this.activeSessionId) ?? [];
    const escaped = (s: string) =>
      s.replace(/&/g, "&amp;").replace(/</g, "&lt;").replace(/>/g, "&gt;");
    const body = msgs
      .map(
        (m) =>
          `<article style="margin:16px 0;padding:14px 18px;border-radius:16px;background:${
            m.role === "user" ? "#d6e3ff" : "#f3f3fa"
          }"><strong>${escaped(m.role)}</strong> <small>${escaped(
            m.timestamp
          )}</small><pre style="white-space:pre-wrap;font-family:inherit">${escaped(
            m.content
          )}</pre></article>`
      )
      .join("\n");
    const html = `<!doctype html><html><head><meta charset="utf-8"><title>${escaped(
      current?.name ?? "Pi Session"
    )}</title></head><body style="font-family:system-ui,sans-serif;max-width:820px;margin:32px auto;padding:0 16px"><h1>${escaped(
      current?.name ?? "Pi Session"
    )}</h1>${body}</body></html>`;
    return {
      path: `/tmp/${this.activeSessionId}.html`,
      html,
    };
  }

  setModel(provider: string, modelId: string): ModelOption {
    const found = this.models.find((m) => m.provider === provider && m.modelId === modelId);
    if (found) {
      this.selectedModel = found;
    } else {
      this.selectedModel = { provider, modelId, label: modelId };
    }
    return this.selectedModel;
  }

  setThinkingLevel(level: ThinkingLevel): ThinkingLevel {
    this.thinkingLevel = level;
    return level;
  }

  sendPrompt(message: string, images: readonly PendingAttachment[]): void {
    const trimmed = message.trim();
    const list = this.messagesBySession.get(this.activeSessionId) ?? [];
    const userMsg: PiChatMessage = {
      id: `msg-${++this.seq}`,
      role: "user",
      content: trimmed,
      timestamp: this.nowLabel(),
      attachments: images.length > 0 ? [...images] : undefined,
    };
    this.messagesBySession.set(this.activeSessionId, [...list, userMsg]);
    this.updateSessionCount(this.activeSessionId);

    if (trimmed.startsWith("/ext-demo")) {
      this.emit({
        type: "extension_widget",
        id: "w-verity-status",
        title: "Verity preview",
        body: "Extension widget demo · no worker is running",
      });
      this.emit({
        type: "extension_ui_request",
        id: `dlg-${++this.seq}`,
        kind: "confirm",
        title: "Run Kani verification harness on scope.rs?",
        options: [],
        timeout_ms: 30000,
      });
      this.emit({
        type: "extension_ui_request",
        id: `dlg-${++this.seq}`,
        kind: "select",
        title: "Choose target branch for candidate merge",
        options: ["master", "release/v0.2", "staging"],
        timeout_ms: null,
      });
      this.emit({ type: "agent_settled", summary: null });
      return;
    }

    if (trimmed.startsWith("/retry-demo")) {
      const generation = ++this.streamGeneration;
      this.retrying = true;
      this.emit({
        type: "auto_retry_start",
        attempt: 1,
        max_attempts: 3,
        delay_ms: 4000,
        error_message: "Transient rate limit (preview)",
      });
      this.schedule(() => {
        if (!this.retrying || generation !== this.streamGeneration) return;
        this.retrying = false;
        this.emit({ type: "auto_retry_end", attempt: 1, success: true });
        this.streamAssistantReply(trimmed, images.length);
      }, 3500);
      return;
    }

    this.streamAssistantReply(trimmed, images.length);
  }

  private streamAssistantReply(promptText: string, imageCount: number): void {
    const generation = ++this.streamGeneration;
    const targetSessionId = this.activeSessionId;
    this.streaming = true;
    const msgId = `msg-${++this.seq}`;
    const toolId = `tc-${++this.seq}`;

    const attachmentNote =
      imageCount > 0 ? ` Received **${imageCount}** image attachment${imageCount > 1 ? "s" : ""}.` : "";
    const thinkingChunks =
      this.thinkingLevel === "off"
        ? []
        : [
            `Inspecting request with ${this.selectedModel.label} (thinking: ${this.thinkingLevel}).\n`,
            `Checking active session context and workspace files before drafting a response.`,
          ];
    const chunks = [
      `Working with **${this.selectedModel.label}** (thinking: \`${this.thinkingLevel}\`).${attachmentNote}\n\n`,
      `I inspected the active workspace for:\n> ${promptText.slice(0, 140)}\n\n`,
      `- Verified session state and active branch\n- Prepared concise changes with strict TypeScript boundaries\n\n`,
      "```ts\nexport const status = \"verified\" as const;\n```",
    ];

    this.emit({ type: "message_start", message_id: msgId, role: "assistant" });
    this.emit({ type: "tool_execution_start", tool_call_id: toolId, tool_name: "read" });

    let fullThinking = "";
    thinkingChunks.forEach((chunk, index) => {
      this.schedule(() => {
        if (!this.streaming || generation !== this.streamGeneration) return;
        fullThinking += chunk;
        this.emit({
          type: "message_update",
          message_id: msgId,
          delta: null,
          thinking_delta: chunk,
        });
      }, 140 + index * 180);
    });

    this.schedule(() => {
      if (!this.streaming || generation !== this.streamGeneration) return;
      this.emit({
        type: "tool_execution_end",
        tool_call_id: toolId,
        tool_name: "read",
        is_error: false,
      });
    }, 280);

    const textStartMs = 140 + thinkingChunks.length * 180 + 180;
    let fullText = "";
    chunks.forEach((chunk, index) => {
      this.schedule(() => {
        if (!this.streaming || generation !== this.streamGeneration) return;
        fullText += chunk;
        this.emit({ type: "message_update", message_id: msgId, delta: chunk });
      }, textStartMs + index * 220);
    });

    this.schedule(() => {
      if (!this.streaming || generation !== this.streamGeneration) return;
      this.streaming = false;
      const list = this.messagesBySession.get(targetSessionId) ?? [];
      this.messagesBySession.set(targetSessionId, [
        ...list,
        {
          id: msgId,
          role: "assistant",
          content: fullText,
          thinking: fullThinking || undefined,
          timestamp: this.nowLabel(),
          toolCalls: [{ id: toolId, name: "read", status: "done" }],
        },
      ]);
      this.updateSessionCount(targetSessionId);
      this.emit({
        type: "message_end",
        message_id: msgId,
        stop_reason: "end_turn",
        text: fullText,
        thinking: fullThinking || null,
      });
      this.emit({ type: "agent_settled", summary: "Turn complete" });

      if (this.pendingQueue.length > 0) {
        const next = this.pendingQueue.shift();
        this.emit({ type: "queue_update", pending_count: this.pendingQueue.length });
        if (next) {
          this.streamAssistantReply(next, 0);
        }
      }
    }, textStartMs + chunks.length * 220 + 180);
  }

  steer(message: string): void {
    this.pendingQueue.unshift(message.trim());
    this.emit({ type: "queue_update", pending_count: this.pendingQueue.length });
    this.emit({
      type: "extension_snackbar",
      id: `sb-${++this.seq}`,
      message: "Steering instruction prioritized in queue.",
      tone: "info",
    });
  }

  followUp(message: string): void {
    this.pendingQueue.push(message.trim());
    this.emit({ type: "queue_update", pending_count: this.pendingQueue.length });
  }

  clearQueue(): void {
    this.pendingQueue = [];
    this.emit({ type: "queue_update", pending_count: 0 });
  }

  abort(): void {
    this.cancelInFlightWork();
    this.emit({ type: "queue_update", pending_count: 0 });
    this.emit({ type: "agent_settled", summary: "Aborted by user" });
  }

  abortRetry(): void {
    this.cancelInFlightWork();
    this.emit({
      type: "auto_retry_end",
      attempt: 1,
      success: false,
      final_error: "Retry aborted by user",
    });
    this.emit({ type: "agent_settled", summary: "Retry aborted by user" });
  }

  compactSession(customInstructions?: string): void {
    this.emit({ type: "compaction_start", reason: customInstructions ?? "manual" });
    const suffix = customInstructions?.trim()
      ? ` (${customInstructions.trim()})`
      : "";
    this.emit({
      type: "compaction_end",
      aborted: false,
      will_retry: false,
      error_message: null,
      summary: `Compacted session history${suffix}.`,
    });
    this.emit({
      type: "extension_snackbar",
      id: `sb-${++this.seq}`,
      message: `Compacted session history${suffix}.`,
      tone: "info",
    });
  }

  pickProjectFolder(): string | null {
    return `/workspace/project-${++this.seq}`;
  }

  addProject(path: string): PiBootstrapData {
    const trimmed = path.trim();
    if (trimmed) {
      const existing = this.projects.find((p) => p.path === trimmed);
      if (existing) {
        this.activeProjectId = existing.id;
      } else {
        const name = trimmed.split("/").filter(Boolean).pop() ?? trimmed;
        const id = `proj-${++this.seq}`;
        this.projects = [...this.projects, { id, name, path: trimmed }];
        this.activeProjectId = id;
        const created = this.newSession(id);
        this.activeSessionId = created.id;
      }
    }
    return this.bootstrap();
  }

  removeProject(path: string): PiBootstrapData {
    const trimmed = path.trim();
    const target = this.projects.find((p) => p.path === trimmed || p.id === trimmed);
    if (target) {
      this.projects = this.projects.filter((p) => p.id !== target.id);
      this.sessions = this.sessions.filter((s) => s.projectId !== target.id);
      if (this.activeProjectId === target.id) {
        this.activeProjectId = this.projects[0]?.id ?? "";
        const nextSess = this.sessions.find((s) => s.projectId === this.activeProjectId);
        this.activeSessionId = nextSess?.id ?? "";
      }
    }
    return this.bootstrap();
  }

  switchProject(path: string): PiBootstrapData {
    this.cancelInFlightWork();
    const trimmed = path.trim();
    const target = this.projects.find((p) => p.path === trimmed || p.id === trimmed);
    if (target) {
      this.activeProjectId = target.id;
      const firstSess = this.sessions.find((s) => s.projectId === target.id);
      this.activeSessionId = firstSess?.id ?? "";
    }
    return this.bootstrap();
  }

  runBash(command: string): PiBashResult {
    this.bashRunning = true;
    const output = `$ ${command}\n[preview] executed cleanly`;
    this.emit({ type: "bash_execution_update", chunk: `${output}\n`, done: false, exit_code: null });
    this.bashRunning = false;
    this.emit({ type: "bash_execution_update", chunk: null, done: true, exit_code: 0 });
    return {
      output,
      exitCode: 0,
      cancelled: false,
      truncated: false,
      fullOutputPath: null,
    };
  }

  abortBash(): void {
    if (this.bashRunning) {
      this.bashRunning = false;
      this.emit({ type: "bash_execution_update", chunk: "\n[aborted]\n", done: true, exit_code: 130 });
    }
  }

  getSessionStats(): PiSessionStats {
    const msgs = this.messagesBySession.get(this.activeSessionId) ?? [];
    const userMessages = msgs.filter((m) => m.role === "user").length;
    const assistantMessages = msgs.filter((m) => m.role === "assistant").length;
    const toolCalls = msgs.reduce((sum, m) => sum + (m.toolCalls?.length ?? 0), 0);
    const totalChars = msgs.reduce((sum, m) => sum + m.content.length, 0);
    const approxTokens = Math.max(128, Math.round(totalChars / 4));
    return {
      sessionFile: this.sessions.find((s) => s.id === this.activeSessionId)?.path ?? null,
      sessionId: this.activeSessionId || null,
      userMessages,
      assistantMessages,
      toolCalls,
      toolResults: toolCalls,
      totalMessages: msgs.length,
      tokens: {
        input: approxTokens,
        output: Math.round(approxTokens * 0.6),
        cacheRead: Math.round(approxTokens * 0.25),
        cacheWrite: 0,
        total: Math.round(approxTokens * 1.85),
      },
      cost: Number((approxTokens * 0.000015).toFixed(4)),
      contextTokens: approxTokens,
      contextWindow: 200000,
      contextUsagePercent: Number(((approxTokens / 200000) * 100).toFixed(2)),
    };
  }

  getLastAssistantText(): string | null {
    const msgs = this.messagesBySession.get(this.activeSessionId) ?? [];
    for (let i = msgs.length - 1; i >= 0; i -= 1) {
      if (msgs[i].role === "assistant" && msgs[i].content.trim().length > 0) {
        return msgs[i].content;
      }
    }
    return null;
  }

  setAutoCompaction(enabled: boolean): void {
    this.autoCompactionEnabled = enabled;
  }

  setAutoRetry(enabled: boolean): void {
    this.autoRetryEnabled = enabled;
  }

  setSteeringMode(mode: PiQueueMode): void {
    this.steeringMode = mode;
  }

  setFollowUpMode(mode: PiQueueMode): void {
    this.followUpMode = mode;
  }

  cycleModel(): PiCycleModelPayload | null {
    if (this.models.length === 0) return null;
    const idx = this.models.findIndex(
      (m) => m.provider === this.selectedModel.provider && m.modelId === this.selectedModel.modelId
    );
    const next = this.models[(idx + 1) % this.models.length];
    this.selectedModel = next;
    return { provider: next.provider, id: next.modelId, model: next };
  }

  cycleThinkingLevel(): PiCycleThinkingPayload | null {
    if (this.thinkingLevels.length === 0) return null;
    const idx = this.thinkingLevels.indexOf(this.thinkingLevel);
    const next = this.thinkingLevels[(idx + 1) % this.thinkingLevels.length];
    this.thinkingLevel = next;
    this.emit({ type: "thinking_level_changed", level: next });
    return { level: next };
  }

  listCheckpoints(): TurnCheckpointView[] {
    const msgs = this.messagesBySession.get(this.activeSessionId) ?? [];
    return msgs
      .filter((m) => m.role === "user")
      .map((m) => ({
        entryId: m.id,
        promptPreview: m.content.replace(/\s+/g, " ").slice(0, 120),
        hasCodeSnapshot: true,
        createdAt: m.timestamp,
      }));
  }

  revertTurn(
    entryId: string,
    revertCode: boolean,
    userTurnIndex?: number,
    promptText?: string
  ): RevertTurnResult {
    this.cancelInFlightWork();
    const source = this.messagesBySession.get(this.activeSessionId) ?? [];
    let idx = source.findIndex((m) => m.id === entryId);
    if (idx < 0 && userTurnIndex !== undefined && userTurnIndex >= 0) {
      let seenUsers = 0;
      for (let i = 0; i < source.length; i += 1) {
        if (source[i].role === "user") {
          if (seenUsers === userTurnIndex) {
            idx = i;
            break;
          }
          seenUsers += 1;
        }
      }
    }
    if (idx < 0 && promptText !== undefined) {
      const trimmedTarget = promptText.trim();
      if (trimmedTarget.length > 0) {
        idx = source.findIndex(
          (m) => m.role === "user" && m.content.trim() === trimmedTarget
        );
      }
    }
    const restoredPrompt = idx >= 0 ? source[idx].content : (promptText ?? null);
    const sliced = idx >= 0 ? source.slice(0, idx) : [...source];
    this.messagesBySession.set(this.activeSessionId, sliced);
    this.updateSessionCount(this.activeSessionId);
    const session: PiSessionSummary =
      this.sessions.find((s) => s.id === this.activeSessionId) ?? {
        id: this.activeSessionId,
        projectId: this.activeProjectId,
        name: "Session",
        path: `/workspace/${this.activeProjectId}/.pi/sessions/${this.activeSessionId}.jsonl`,
        updatedAt: "Just now",
        messageCount: sliced.length,
      };
    if (revertCode) {
      const files = ["crates/verity-core/src/scope.rs"];
      this.lastRevertedFiles = files;
      return {
        session,
        messages: sliced,
        restoredPrompt,
        codeReverted: true,
        revertedFiles: files,
        canRedo: true,
        codeRevertNote: null,
      };
    }
    this.lastRevertedFiles = [];
    return {
      session,
      messages: sliced,
      restoredPrompt,
      codeReverted: false,
      revertedFiles: [],
      canRedo: false,
      codeRevertNote: null,
    };
  }

  redoRevert(): RedoRevertResult {
    const restoredFiles = [...this.lastRevertedFiles];
    this.lastRevertedFiles = [];
    return { restoredFiles };
  }

  getCommands(): PiCommandInfo[] {
    return [...this.commands];
  }

  getSettingsSnapshot(): {
    autoCompactionEnabled: boolean;
    autoRetryEnabled: boolean;
    steeringMode: PiQueueMode;
    followUpMode: PiQueueMode;
  } {
    return {
      autoCompactionEnabled: this.autoCompactionEnabled,
      autoRetryEnabled: this.autoRetryEnabled,
      steeringMode: this.steeringMode,
      followUpMode: this.followUpMode,
    };
  }

  respondExtensionUi(dialogId: string, answer: ExtensionUiAnswer): void {
    const label =
      answer.kind === "cancelled"
        ? "cancelled"
        : answer.kind === "confirmed"
          ? answer.data
            ? "confirmed"
            : "declined"
          : `selected "${answer.data}"`;
    this.emit({
      type: "extension_snackbar",
      id: `sb-${++this.seq}`,
      message: `Extension dialog ${dialogId}: ${label}`,
      tone: "info",
    });
  }

  listProviders(): readonly PublicProviderProfile[] {
    return [...this.providers];
  }

  upsertProvider(input: ProviderProfileInput): PublicProviderProfile {
    const baseErr = validateProviderBaseUrl(input.base_url);
    if (baseErr) throw new Error(baseErr);
    if (input.sign_in_url) {
      const signErr = validateExternalSignInUrl(input.sign_in_url);
      if (signErr) throw new Error(signErr);
    }
    const existing = this.providers.find((p) => p.id === input.id);
    const hasKey =
      input.api_key === undefined
        ? existing?.has_api_key ?? false
        : input.api_key.length > 0;
    const saved: PublicProviderProfile = {
      id: input.id.trim(),
      name: input.name.trim(),
      api: input.api,
      base_url: input.base_url.trim(),
      sign_in_url: input.sign_in_url?.trim() || null,
      models: input.models.map((m) => m.trim()).filter(Boolean),
      has_api_key: hasKey,
    };
    const exists = this.providers.some((p) => p.id === saved.id);
    this.providers = exists
      ? this.providers.map((p) => (p.id === saved.id ? saved : p))
      : [...this.providers, saved].sort((a, b) => a.id.localeCompare(b.id));
    return saved;
  }

  deleteProvider(id: string): boolean {
    const before = this.providers.length;
    this.providers = this.providers.filter((p) => p.id !== id);
    return this.providers.length < before;
  }

  private updateSessionCount(sessionId: string): void {
    const count = (this.messagesBySession.get(sessionId) ?? []).length;
    this.sessions = this.sessions.map((s) =>
      s.id === sessionId ? { ...s, messageCount: count, updatedAt: "Just now" } : s
    );
  }
}

