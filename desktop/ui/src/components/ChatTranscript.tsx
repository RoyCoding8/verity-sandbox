import {
  memo,
  useEffect,
  useMemo,
  useRef,
  useState,
  type MouseEvent,
  type ReactNode,
} from "react";
import { isAllowedRasterMime, tauriApi, type PiChatMessage, type PiToolCallState, type ThinkingDisplayMode } from "../api/tauri";
import {
  isAllowedExternalUrl,
  parseInlineMarkdown,
  parseMarkdownBlocks,
  type HeadingLevel,
  type ListBlock,
} from "../lib/markdown";
import { tokenizeCode } from "../lib/syntaxHighlight";
import { isThinkingExpanded, type RetryBannerState } from "../state/piStore";
import { formatDurationSecs, type SubagentStatus, type SubagentTaskItem } from "../types/verity";
import {
  AlertIcon,
  CheckIcon,
  ChevronRightIcon,
  CopyIcon,
  CpuIcon,
  ExternalLinkIcon,
  GitBranchIcon,
  InfoIcon,
  RevertArrowIcon,
  ShieldCheckIcon,
  TerminalIcon,
  VerityLogoMark,
} from "./Icons";
import "./ChatTranscript.css";

type ExternalLinkError = (message: string, tone: "error") => void;

export interface ChatTranscriptProps {
  readonly sessionId?: string;
  readonly messages: readonly PiChatMessage[];
  readonly isStreaming: boolean;
  readonly liveTools: readonly PiToolCallState[];
  readonly retryBanner: RetryBannerState | null;
  readonly isCompacting?: boolean;
  readonly canRedoRevert?: boolean;
  readonly lastRevertedFiles?: readonly string[];
  readonly onAbortRetry: () => void;
  readonly onExternalLinkError: ExternalLinkError;
  readonly onRevertTurn?: (
    entryId: string,
    revertCode: boolean,
    fallbackPromptText?: string,
    userTurnIndex?: number
  ) => void;
  readonly onRedoRevert?: () => void;
  readonly thinkingDisplayMode?: ThinkingDisplayMode;
  readonly thinkingExpandedOverrides?: Readonly<Record<string, boolean>>;
  readonly onToggleThinkingExpanded?: (messageId: string) => void;
  readonly subagents?: readonly SubagentTaskItem[];
  readonly onOpenSubagentTab?: (task: SubagentTaskItem) => void;
}

// ============================================================
// External Links & Attachment Boundary Validation
// ============================================================

export async function handleExternalLinkClick(
  event: MouseEvent<HTMLAnchorElement>,
  url: string,
  onError: ExternalLinkError
): Promise<void> {
  event.preventDefault();
  if (!isAllowedExternalUrl(url)) {
    return;
  }
  try {
    await tauriApi.openExternalUrl(url);
  } catch (error) {
    onError(error instanceof Error ? error.message : String(error), "error");
  }
}

// ============================================================
// Markdown React Renderer (Zero innerHTML)
// ============================================================

function renderInlineMarkdown(text: string, onExternalLinkError: ExternalLinkError): ReactNode[] {
  return parseInlineMarkdown(text).map((node) => {
    switch (node.kind) {
      case "text":
        return node.text;
      case "code":
        return <code key={`md-${node.offset}`}>{node.text}</code>;
      case "link":
        return (
          <a
            key={`md-${node.offset}`}
            href={node.url}
            target="_blank"
            rel="noopener noreferrer"
            onClick={(event) => void handleExternalLinkClick(event, node.url, onExternalLinkError)}
          >
            {node.label}
          </a>
        );
      case "bold":
        return <strong key={`md-${node.offset}`}>{node.text}</strong>;
      case "strike":
        return <del key={`md-${node.offset}`}>{node.text}</del>;
      case "italic":
        return <em key={`md-${node.offset}`}>{node.text}</em>;
      default: {
        const _exhaustive: never = node;
        return _exhaustive;
      }
    }
  });
}

function renderListNode(block: ListBlock, keyPrefix: string, onExternalLinkError: ExternalLinkError): ReactNode {
  const listItems = block.items.map((item, idx) => (
    <li key={`${keyPrefix}-${idx}`}>
      {renderInlineMarkdown(item.text, onExternalLinkError)}
      {item.children.map((child, childIdx) =>
        renderListNode(child, `${keyPrefix}-${idx}-c${childIdx}`, onExternalLinkError)
      )}
    </li>
  ));

  if (block.ordered) {
    return (
      <ol key={keyPrefix} start={block.start}>
        {listItems}
      </ol>
    );
  }
  return <ul key={keyPrefix}>{listItems}</ul>;
}

function renderHeadingNode(level: HeadingLevel, children: ReactNode[], key: string): ReactNode {
  const Tag = `h${level}` as const;
  return <Tag key={key}>{children}</Tag>;
}

type CopyState = "idle" | "copied" | "failed";

const CodeBlock = memo(function CodeBlock({
  lang,
  code,
}: {
  readonly lang: string;
  readonly code: string;
}) {
  const [copyState, setCopyState] = useState<CopyState>("idle");
  const timerRef = useRef<number | null>(null);

  useEffect(() => {
    return () => {
      if (timerRef.current !== null && typeof window !== "undefined") {
        window.clearTimeout(timerRef.current);
      }
    };
  }, []);

  async function handleCopy(): Promise<void> {
    let succeeded = false;
    if (typeof navigator !== "undefined" && navigator.clipboard?.writeText) {
      try {
        await navigator.clipboard.writeText(code);
        succeeded = true;
      } catch {
        succeeded = false;
      }
    }

    setCopyState(succeeded ? "copied" : "failed");
    if (typeof window !== "undefined") {
      if (timerRef.current !== null) {
        window.clearTimeout(timerRef.current);
      }
      timerRef.current = window.setTimeout(() => {
        setCopyState("idle");
        timerRef.current = null;
      }, 1800);
    }
  }

  const tokens = useMemo(() => tokenizeCode(code, lang), [code, lang]);

  return (
    <div className="pi-code-wrap">
      <div className="pi-code-header">
        <span className="pi-code-lang">{lang || "text"}</span>
        <button
          type="button"
          className={`pi-code-copy-btn${
            copyState === "copied" ? " copied" : copyState === "failed" ? " failed" : ""
          }`}
          onClick={() => void handleCopy()}
          aria-label={
            copyState === "copied"
              ? "Copied code"
              : copyState === "failed"
                ? "Copy failed"
                : "Copy code"
          }
        >
          {copyState === "copied" ? (
            <CheckIcon size={13} />
          ) : copyState === "failed" ? (
            <AlertIcon size={13} />
          ) : (
            <CopyIcon size={13} />
          )}
          <span>
            {copyState === "copied"
              ? "Copied"
              : copyState === "failed"
                ? "Copy failed"
                : "Copy"}
          </span>
        </button>
      </div>
      <pre className="pi-code-block">
        <code>
          {tokens.map((tok, idx) =>
            tok.kind === "plain" ? (
              tok.text
            ) : (
              <span key={idx} className={`pi-tok-${tok.kind}`}>
                {tok.text}
              </span>
            )
          )}
        </code>
      </pre>
    </div>
  );
});

const MarkdownView = memo(function MarkdownView({
  content,
  streaming,
  onExternalLinkError,
}: {
  readonly content: string;
  readonly streaming?: boolean;
  readonly onExternalLinkError: ExternalLinkError;
}) {
  const blocks = useMemo(() => parseMarkdownBlocks(content), [content]);
  return (
    <div className="pi-md">
      {blocks.map((block, index) => {
        const key = `${block.kind}-${index}`;
        switch (block.kind) {
          case "code":
            return <CodeBlock key={key} lang={block.lang} code={block.code} />;
          case "heading":
            return renderHeadingNode(block.level, renderInlineMarkdown(block.text, onExternalLinkError), key);
          case "hr":
            return <hr key={key} className="pi-md-hr" />;
          case "table":
            return (
              <div key={key} className="pi-md-table-wrap">
                <table className="pi-md-table">
                  <thead>
                    <tr>
                      {block.headers.map((header, colIdx) => (
                        <th
                          key={colIdx}
                          style={{ textAlign: block.alignments[colIdx] ?? "left" }}
                        >
                          {renderInlineMarkdown(header, onExternalLinkError)}
                        </th>
                      ))}
                    </tr>
                  </thead>
                  <tbody>
                    {block.rows.map((row, rowIdx) => (
                      <tr key={rowIdx}>
                        {block.headers.map((_, colIdx) => (
                          <td
                            key={colIdx}
                            style={{ textAlign: block.alignments[colIdx] ?? "left" }}
                          >
                            {renderInlineMarkdown(row[colIdx] ?? "", onExternalLinkError)}
                          </td>
                        ))}
                      </tr>
                    ))}
                  </tbody>
                </table>
              </div>
            );
          case "blockquote":
            return (
              <blockquote key={key}>
                {block.lines.map((line, lineIdx) => (
                  <p key={lineIdx}>{renderInlineMarkdown(line, onExternalLinkError)}</p>
                ))}
              </blockquote>
            );
          case "list":
            return renderListNode(block, key, onExternalLinkError);
          case "paragraph":
            return <p key={key}>{renderInlineMarkdown(block.text, onExternalLinkError)}</p>;
          default: {
            const _exhaustive: never = block;
            return _exhaustive;
          }
        }
      })}
      {streaming && <span className="pi-streaming-caret" aria-label="Streaming" />}
    </div>
  );
});

// ============================================================
// Expandable Tool-Call Pills
// ============================================================

function formatToolDetail(detail: string): string {
  const trimmed = detail.trim();
  if (
    (trimmed.startsWith("{") && trimmed.endsWith("}")) ||
    (trimmed.startsWith("[") && trimmed.endsWith("]"))
  ) {
    try {
      const parsed: unknown = JSON.parse(trimmed);
      return JSON.stringify(parsed, null, 2);
    } catch {
      return detail;
    }
  }
  return detail;
}

function toolStatusLabel(status: PiToolCallState["status"]): string {
  switch (status) {
    case "running":
      return "Running";
    case "done":
      return "Done";
    case "error":
      return "Failed";
    default: {
      const _exhaustive: never = status;
      return _exhaustive;
    }
  }
}

function ToolCallCard({ tool }: { readonly tool: PiToolCallState }) {
  const [expanded, setExpanded] = useState(false);
  const detailText = tool.detail && tool.detail.trim().length > 0 ? tool.detail : undefined;
  const partialText =
    tool.partialOutput && tool.partialOutput.trim().length > 0
      ? tool.partialOutput
      : undefined;
  const effectiveOutput = detailText ?? partialText;
  const singleLinePreview = effectiveOutput
    ? effectiveOutput.replace(/\s+/g, " ").trim()
    : "";
  const showLivePartial =
    !expanded && tool.status === "running" && partialText !== undefined && !detailText;

  return (
    <div className="pi-tool-card">
      <button
        type="button"
        className="pi-tool-card-header"
        aria-expanded={expanded}
        onClick={() => setExpanded((prev) => !prev)}
      >
        <span className={`pi-tool-status-dot ${tool.status}`} aria-hidden="true" />
        <span className="pi-tool-name">{tool.name}</span>
        <span className="pi-tool-preview">{singleLinePreview}</span>
        <span className={`pi-tool-status-label ${tool.status}`}>
          {toolStatusLabel(tool.status)}
        </span>
        <span className={`pi-tool-chevron${expanded ? " expanded" : ""}`}>
          <ChevronRightIcon size={14} />
        </span>
      </button>

      {showLivePartial && (
        <div className="pi-tool-card-live-output">
          <pre className="pi-tool-card-pre pi-tool-card-pre--streaming">
            {partialText}
          </pre>
        </div>
      )}

      {expanded && (
        <div className="pi-tool-card-body">
          <div className="pi-tool-card-meta">
            <span>id: {tool.id}</span>
            <span>status: {tool.status}</span>
          </div>
          {detailText ? (
            <pre className="pi-tool-card-pre">{formatToolDetail(detailText)}</pre>
          ) : partialText ? (
            <pre className="pi-tool-card-pre pi-tool-card-pre--streaming">
              {partialText}
            </pre>
          ) : (
            <div className="pi-tool-card-meta">No additional output recorded.</div>
          )}
        </div>
      )}
    </div>
  );
}

function ToolCallList({ tools }: { readonly tools: readonly PiToolCallState[] }) {
  if (tools.length === 0) return null;
  return (
    <div className="pi-tool-list" aria-label="Tool executions">
      {tools.map((tool) => (
        <ToolCallCard key={tool.id} tool={tool} />
      ))}
    </div>
  );
}

// ============================================================
// Quiet Starter Prompt Lines (shared fallback)
// ============================================================

export interface StarterSuggestion {
  readonly id: string;
  readonly label: string;
  readonly prompt: string;
  readonly icon: ReactNode;
}

export const STARTER_SUGGESTIONS: readonly StarterSuggestion[] = [
  {
    id: "kani-verify",
    label: "Verify a Rust module with Kani",
    prompt:
      "Verify a Rust module with Kani: inspect check_scope bounds in crates/verity-core/src/scope.rs and prove write-scope invariants.",
    icon: <ShieldCheckIcon size={15} />,
  },
  {
    id: "scope-diff",
    label: "Review this diff for scope violations",
    prompt:
      "Review this diff for scope violations and inspect the dedicated edit/write guards in crates/verity-runtime/resources/worker-policy.mjs.",
    icon: <GitBranchIcon size={15} />,
  },
  {
    id: "state-invariant",
    label: "Trace a state-machine invariant",
    prompt:
      "Trace a state-machine invariant across Pi session exclusivity transitions and deferred provider reloads in crates/verity-core.",
    icon: <TerminalIcon size={15} />,
  },
];

// ============================================================
// Thinking Indicator (3-Dot Constellation) & Thinking Panel
// ============================================================

function ThinkingConstellation({ animated }: { readonly animated: boolean }) {
  return (
    <span
      className={`pi-constellation${animated ? " pi-constellation--animated" : ""}`}
      aria-hidden="true"
    >
      <span className="pi-constellation-dot pi-constellation-dot--1" />
      <span className="pi-constellation-dot pi-constellation-dot--2" />
      <span className="pi-constellation-dot pi-constellation-dot--3" />
    </span>
  );
}

function ThinkingIndicator() {
  return (
    <div className="pi-thinking-indicator" role="status" aria-live="polite">
      <ThinkingConstellation animated />
      <span className="pi-thinking-label">Thinking...</span>
    </div>
  );
}

export function formatWorkedDuration(durationMs?: number | null): string {
  if (typeof durationMs !== "number" || !Number.isFinite(durationMs) || durationMs < 0) {
    return "Worked";
  }
  const secs = durationMs / 1000;
  if (secs < 10) {
    const rounded = Math.max(0.1, Math.round(secs * 10) / 10);
    return `Worked for ${Number.isInteger(rounded) ? `${rounded}s` : `${rounded.toFixed(1)}s`}`;
  }
  if (secs < 60) {
    return `Worked for ${Math.round(secs)}s`;
  }
  return `Worked for ${formatDurationSecs(secs)}`;
}

function ThinkingPanel({
  messageId,
  thinking,
  streaming,
  hasContent,
  thinkingStreaming,
  thinkingDurationMs,
  timestamp,
  thinkingDisplayMode,
  thinkingExpandedOverrides,
  onToggleThinkingExpanded,
}: {
  readonly messageId: string;
  readonly thinking: string;
  readonly streaming: boolean;
  readonly hasContent: boolean;
  readonly thinkingStreaming?: boolean;
  readonly thinkingDurationMs?: number;
  readonly timestamp?: string;
  readonly thinkingDisplayMode: ThinkingDisplayMode;
  readonly thinkingExpandedOverrides: Readonly<Record<string, boolean>>;
  readonly onToggleThinkingExpanded?: (messageId: string) => void;
}) {
  const isThinkingActive = streaming && (thinkingStreaming ?? !hasContent);
  const [localOverride, setLocalOverride] = useState<boolean | undefined>(undefined);
  const bodyRef = useRef<HTMLDivElement | null>(null);

  const expanded = onToggleThinkingExpanded
    ? isThinkingExpanded(thinkingDisplayMode, thinkingExpandedOverrides, messageId)
    : (localOverride ?? thinkingDisplayMode === "verbose");

  useEffect(() => {
    if (isThinkingActive && expanded && bodyRef.current) {
      bodyRef.current.scrollTop = bodyRef.current.scrollHeight;
    }
  }, [isThinkingActive, expanded, thinking]);

  const completedLabel = formatWorkedDuration(thinkingDurationMs);

  return (
    <div
      className={`pi-thinking-panel${isThinkingActive ? " pi-thinking-panel--streaming" : ""}${
        expanded ? " pi-thinking-panel--expanded" : ""
      }`}
    >
      <button
        type="button"
        className="pi-thinking-header"
        aria-expanded={expanded}
        onClick={() => {
          if (onToggleThinkingExpanded) {
            onToggleThinkingExpanded(messageId);
          } else {
            setLocalOverride((prev) => !(prev ?? thinkingDisplayMode === "verbose"));
          }
        }}
      >
        <span className="pi-thinking-header-left">
          {isThinkingActive && <ThinkingConstellation animated />}
          <span className="pi-thinking-label">
            {isThinkingActive ? "Thinking..." : completedLabel}
          </span>
          <span className={`pi-thinking-chevron${expanded ? " expanded" : ""}`}>
            <ChevronRightIcon size={14} />
          </span>
        </span>
        {timestamp && <span className="pi-thinking-time">{timestamp}</span>}
      </button>

      {expanded && (
        <div ref={bodyRef} className="pi-thinking-body">
          <pre className="pi-thinking-content">
            {thinking}
            {isThinkingActive && (
              <span className="pi-streaming-caret" aria-hidden="true" />
            )}
          </pre>
        </div>
      )}
    </div>
  );
}

function subagentStatusMeta(status: SubagentStatus): { label: string; tone: "running" | "success" | "warning" | "danger" } {
  switch (status) {
    case "running":
      return { label: "Running", tone: "running" };
    case "awaiting_spec_review":
      return { label: "Review", tone: "warning" };
    case "approved_for_merge":
      return { label: "Approved", tone: "success" };
    case "merged":
      return { label: "Merged", tone: "success" };
    case "completed":
    case "completed_readonly":
      return { label: "Finished", tone: "success" };
    case "rejected":
      return { label: "Rejected", tone: "danger" };
    case "failed":
      return { label: "Failed", tone: "danger" };
    default: {
      const _exhaustive: never = status;
      return _exhaustive;
    }
  }
}

function InlineSubagentCard({
  task,
  onOpenTab,
}: {
  readonly task: SubagentTaskItem;
  readonly onOpenTab?: (task: SubagentTaskItem) => void;
}) {
  const [expanded, setExpanded] = useState(false);
  const statusInfo = subagentStatusMeta(task.status);
  const title = task.goal.trim() || task.taskId;
  const fullSummary =
    task.result?.summary?.trim() ||
    task.handoff?.verdict.reason?.trim() ||
    task.result?.reason?.trim() ||
    "Delegated task recorded.";
  const snippet = fullSummary.replace(/\s+/g, " ").trim();
  const durationLabel =
    task.budget && task.budget.wallClockSecsUsed > 0
      ? formatDurationSecs(task.budget.wallClockSecsUsed)
      : task.mode;

  return (
    <div className={`pi-subagent-card pi-subagent-card--${statusInfo.tone}`}>
      <div className="pi-subagent-card-row">
        <button
          type="button"
          className="pi-subagent-card-toggle"
          aria-expanded={expanded}
          onClick={() => setExpanded((prev) => !prev)}
        >
          <span className="pi-subagent-avatar" aria-hidden="true">
            <CpuIcon size={14} />
            <span className={`pi-subagent-status-dot pi-subagent-status-dot--${statusInfo.tone}`} />
          </span>
          <span className="pi-subagent-copy">
            <span className="pi-subagent-headline">
              <span className="pi-subagent-title">{title}</span>
              <span className={`pi-subagent-status-pill pi-subagent-status-pill--${statusInfo.tone}`}>
                {statusInfo.label}
              </span>
            </span>
            <span className="pi-subagent-snippet">{snippet}</span>
          </span>
          <span className="pi-subagent-meta-right">
            <span className="pi-subagent-time">{durationLabel}</span>
            <span className={`pi-subagent-chevron${expanded ? " expanded" : ""}`}>
              <ChevronRightIcon size={14} />
            </span>
          </span>
        </button>

        {onOpenTab && (
          <button
            type="button"
            className="pi-subagent-open-btn"
            onClick={() => onOpenTab(task)}
            title={`Open ${title} in a dedicated tab`}
          >
            <ExternalLinkIcon size={12} />
            <span>Open tab</span>
          </button>
        )}
      </div>

      {expanded && (
        <div className="pi-subagent-card-body">
          <p className="pi-subagent-summary">{fullSummary}</p>
          <div className="pi-subagent-meta-chips">
            <span className="pi-subagent-chip">{task.taskId}</span>
            <span className="pi-subagent-chip">mode: {task.mode}</span>
            {task.budget && (
              <span className="pi-subagent-chip">
                {task.budget.toolCallsUsed} tool calls · {formatDurationSecs(task.budget.wallClockSecsUsed)}
              </span>
            )}
          </div>
          {task.result && task.result.evidence.length > 0 && (
            <ul className="pi-subagent-evidence">
              {task.result.evidence.slice(0, 4).map((line, idx) => (
                <li key={idx}>{line}</li>
              ))}
            </ul>
          )}
        </div>
      )}
    </div>
  );
}

// ============================================================
// ChatTranscript
// ============================================================

export function ChatTranscript({
  sessionId,
  messages,
  isStreaming,
  liveTools,
  retryBanner,
  isCompacting = false,
  canRedoRevert = false,
  lastRevertedFiles = [],
  onAbortRetry,
  onExternalLinkError,
  onRevertTurn,
  onRedoRevert,
  thinkingDisplayMode = "concise",
  thinkingExpandedOverrides = {},
  onToggleThinkingExpanded,
  subagents = [],
  onOpenSubagentTab,
}: ChatTranscriptProps) {
  const scrollContainerRef = useRef<HTMLDivElement | null>(null);
  const isPinnedToBottomRef = useRef(true);
  const bottomRef = useRef<HTMLDivElement | null>(null);
  const copyTimerRef = useRef<number | null>(null);
  const [copiedMessageId, setCopiedMessageId] = useState<string | null>(null);
  const [revertPopoverMessageId, setRevertPopoverMessageId] = useState<string | null>(null);

  useEffect(() => {
    return () => {
      if (copyTimerRef.current !== null && typeof window !== "undefined") {
        window.clearTimeout(copyTimerRef.current);
      }
    };
  }, []);

  useEffect(() => {
    if (isStreaming && revertPopoverMessageId !== null) {
      setRevertPopoverMessageId(null);
    }
  }, [isStreaming, revertPopoverMessageId]);

  useEffect(() => {
    if (revertPopoverMessageId === null) return;
    const handleKeyDown = (event: KeyboardEvent) => {
      if (event.key === "Escape") {
        event.preventDefault();
        setRevertPopoverMessageId(null);
      }
    };
    window.addEventListener("keydown", handleKeyDown);
    return () => window.removeEventListener("keydown", handleKeyDown);
  }, [revertPopoverMessageId]);

  async function handleCopyMessage(messageId: string, text: string): Promise<void> {
    let succeeded = false;
    if (typeof navigator !== "undefined" && navigator.clipboard?.writeText) {
      try {
        await navigator.clipboard.writeText(text);
        succeeded = true;
      } catch {
        succeeded = false;
      }
    }
    if (!succeeded) return;
    setCopiedMessageId(messageId);
    if (typeof window !== "undefined") {
      if (copyTimerRef.current !== null) {
        window.clearTimeout(copyTimerRef.current);
      }
      copyTimerRef.current = window.setTimeout(() => {
        setCopiedMessageId(null);
        copyTimerRef.current = null;
      }, 1800);
    }
  }
  const lastMessage = messages.length > 0 ? messages[messages.length - 1] : null;
  const lastContentLength = lastMessage?.content.length ?? 0;
  const lastThinkingLength = lastMessage?.thinking?.length ?? 0;
  const hasStreamingAssistantMessage = messages.some(
    (m) => m.role === "assistant" && Boolean(m.streaming)
  );

  const userTurnIndexById = useMemo(() => {
    const map = new Map<string, number>();
    let userIdx = 0;
    for (const msg of messages) {
      if (msg.role === "user") {
        map.set(msg.id, userIdx);
        userIdx += 1;
      }
    }
    return map;
  }, [messages]);

  const visibleLiveTools = useMemo(() => {
    if (liveTools.length === 0) return liveTools;
    const renderedToolIds = new Set<string>();
    for (const msg of messages) {
      if (msg.toolCalls) {
        for (const tool of msg.toolCalls) {
          renderedToolIds.add(tool.id);
        }
      }
    }
    return liveTools.filter((tool) => !renderedToolIds.has(tool.id));
  }, [messages, liveTools]);

  useEffect(() => {
    isPinnedToBottomRef.current = true;
    bottomRef.current?.scrollIntoView({ behavior: "auto", block: "end" });
  }, [sessionId]);

  useEffect(() => {
    const el = scrollContainerRef.current;
    if (!el) return;
    const handleScroll = () => {
      isPinnedToBottomRef.current =
        el.scrollHeight - el.scrollTop - el.clientHeight < 48;
    };
    el.addEventListener("scroll", handleScroll, { passive: true });
    return () => {
      el.removeEventListener("scroll", handleScroll);
    };
  }, []);

  useEffect(() => {
    if (!isPinnedToBottomRef.current) return;
    bottomRef.current?.scrollIntoView({
      behavior: isStreaming ? "auto" : "smooth",
      block: "end",
    });
  }, [
    messages.length,
    isStreaming,
    visibleLiveTools.length,
    lastContentLength,
    lastThinkingLength,
  ]);

  return (
    <div className="pi-transcript-shell">
      <div
        ref={scrollContainerRef}
        className="pi-transcript-scroll"
        role="log"
        aria-live="polite"
      >
        <div className="pi-transcript-inner">
          {messages.length === 0 && !isStreaming ? (
            <div className="pi-empty-hero">
              <h2 className="pi-empty-title">Where should we start?</h2>
            </div>
          ) : (
            <>
              {messages.map((message) => {
                const hasThinking = Boolean(
                  message.thinking && message.thinking.trim().length > 0
                );
                const hasContent = message.content.trim().length > 0;
                const hasAttachments = Boolean(
                  message.attachments && message.attachments.length > 0
                );
                if (message.role === "system" && !hasContent && !hasAttachments) {
                  return null;
                }
                const errorText = message.errorMessage?.trim() ?? "";
                const isErrorTurn =
                  message.stopReason === "error" || errorText.length > 0;
                const isAssistantStreaming =
                  message.role === "assistant" &&
                  Boolean(message.streaming) &&
                  !isErrorTurn;

                return (
                  <article key={message.id} className={`pi-message-row ${message.role}`}>
                    <div className="pi-message-header">
                      {message.role === "assistant" ? (
                        <span className="pi-role-avatar assistant" aria-hidden="true">
                          <VerityLogoMark size={13} strokeWidth={2.1} />
                        </span>
                      ) : message.role === "user" ? (
                        <span className="pi-role-avatar user" aria-hidden="true">
                          U
                        </span>
                      ) : (
                        <span className="pi-role-avatar system" aria-hidden="true">
                          <InfoIcon size={12} />
                        </span>
                      )}
                      <span className="pi-message-role">
                        {message.role === "user"
                          ? "You"
                          : message.role === "assistant"
                            ? "Verity"
                            : "System"}
                      </span>
                      <span className="pi-message-time">{message.timestamp}</span>
                    </div>

                    <div className={`pi-message-bubble ${message.role}`}>
                      {message.attachments && message.attachments.length > 0 && (
                        <div className="pi-message-attachments">
                          {message.attachments.map((att, idx) => (
                            <span
                              key={`${att.filename}-${idx}`}
                              className="pi-attachment-thumb"
                            >
                              {isAllowedRasterMime(att.mime_type) && (
                                <img
                                  src={`data:${att.mime_type.trim().toLowerCase()};base64,${att.base64_data}`}
                                  alt={att.filename}
                                />
                              )}
                              <span>{att.filename}</span>
                            </span>
                          ))}
                        </div>
                      )}

                      {message.role === "assistant" ? (
                        <>
                          {hasThinking ? (
                            <ThinkingPanel
                              messageId={message.id}
                              thinking={message.thinking ?? ""}
                              streaming={isAssistantStreaming}
                              hasContent={hasContent}
                              thinkingStreaming={message.thinkingStreaming}
                              thinkingDurationMs={message.thinkingDurationMs}
                              timestamp={message.timestamp}
                              thinkingDisplayMode={thinkingDisplayMode}
                              thinkingExpandedOverrides={thinkingExpandedOverrides}
                              onToggleThinkingExpanded={onToggleThinkingExpanded}
                            />
                          ) : (
                            isAssistantStreaming && !hasContent && <ThinkingIndicator />
                          )}

                          {hasContent && (
                            <MarkdownView
                              content={message.content}
                              streaming={isAssistantStreaming}
                              onExternalLinkError={onExternalLinkError}
                            />
                          )}

                          {isErrorTurn && (
                            <div className="pi-turn-error-callout" role="alert">
                              <span className="pi-turn-error-icon" aria-hidden="true">
                                <AlertIcon size={15} />
                              </span>
                              <span className="pi-turn-error-text">
                                {errorText || "The response stopped due to an error."}
                              </span>
                            </div>
                          )}
                        </>
                      ) : (
                        <MarkdownView
                          content={message.content}
                          streaming={message.streaming}
                          onExternalLinkError={onExternalLinkError}
                        />
                      )}
                    </div>

                    {message.toolCalls && message.toolCalls.length > 0 && (
                      <ToolCallList tools={message.toolCalls} />
                    )}

                    {(message.role === "user" || message.role === "assistant") &&
                      !isAssistantStreaming && (
                        <div
                          className={`pi-message-actions ${message.role}${
                            revertPopoverMessageId === message.id
                              ? " pi-message-actions--open"
                              : ""
                          }`}
                        >
                          {hasContent && (
                            <button
                              type="button"
                              className={`pi-msg-action-btn${
                                copiedMessageId === message.id ? " copied" : ""
                              }`}
                              onClick={() => void handleCopyMessage(message.id, message.content)}
                              aria-label={
                                copiedMessageId === message.id
                                  ? "Copied message"
                                  : "Copy message"
                              }
                              title="Copy message markdown"
                            >
                              {copiedMessageId === message.id ? (
                                <CheckIcon size={13} />
                              ) : (
                                <CopyIcon size={13} />
                              )}
                              <span>{copiedMessageId === message.id ? "Copied" : "Copy"}</span>
                            </button>
                          )}

                          {message.role === "user" && onRevertTurn && (
                            <button
                              type="button"
                              className={`pi-msg-action-btn${
                                revertPopoverMessageId === message.id ? " active" : ""
                              }`}
                              disabled={isStreaming}
                              aria-expanded={revertPopoverMessageId === message.id}
                              aria-haspopup="menu"
                              onClick={() =>
                                setRevertPopoverMessageId((prev) =>
                                  prev === message.id ? null : message.id
                                )
                              }
                              title={
                                isStreaming
                                  ? "Wait for the current turn to finish before reverting"
                                  : "Revert to this turn"
                              }
                            >
                              <RevertArrowIcon size={13} />
                              <span>Revert</span>
                            </button>
                          )}
                        </div>
                      )}

                    {message.role === "user" &&
                      onRevertTurn &&
                      revertPopoverMessageId === message.id && (
                        <div
                          className="pi-revert-popover"
                          role="menu"
                          aria-label="Revert turn options"
                        >
                          <button
                            type="button"
                            role="menuitem"
                            className="pi-revert-option-btn"
                            disabled={isStreaming}
                            onClick={() => {
                              setRevertPopoverMessageId(null);
                              onRevertTurn(
                                message.id,
                                false,
                                message.content,
                                userTurnIndexById.get(message.id)
                              );
                            }}
                          >
                            Revert chat only
                          </button>
                          <button
                            type="button"
                            role="menuitem"
                            className="pi-revert-option-btn pi-revert-option-btn--code"
                            disabled={isStreaming}
                            onClick={() => {
                              setRevertPopoverMessageId(null);
                              onRevertTurn(
                                message.id,
                                true,
                                message.content,
                                userTurnIndexById.get(message.id)
                              );
                            }}
                          >
                            Revert chat &amp; code
                          </button>
                          <button
                            type="button"
                            role="menuitem"
                            className="pi-revert-cancel-btn"
                            onClick={() => setRevertPopoverMessageId(null)}
                          >
                            Cancel
                          </button>
                        </div>
                      )}
                  </article>
                );
              })}

              {isStreaming && !hasStreamingAssistantMessage && (
                <article
                  className="pi-message-row assistant pi-message-row--pending"
                  aria-busy="true"
                >
                  <div className="pi-message-header">
                    <span className="pi-role-avatar assistant" aria-hidden="true">
                      <VerityLogoMark size={13} strokeWidth={2.1} />
                    </span>
                    <span className="pi-message-role">Verity</span>
                  </div>
                  <div className="pi-message-bubble assistant">
                    <ThinkingIndicator />
                  </div>
                </article>
              )}
            </>
          )}

          {visibleLiveTools.length > 0 && (
            <div className="pi-message-row assistant">
              <ToolCallList tools={visibleLiveTools} />
            </div>
          )}


          {subagents.length > 0 && (
            <section className="pi-subagent-list" aria-label="Delegated subagents">
              {subagents.map((task) => (
                <InlineSubagentCard
                  key={task.taskId}
                  task={task}
                  onOpenTab={onOpenSubagentTab}
                />
              ))}
            </section>
          )}

          <div ref={bottomRef} />
        </div>
      </div>

      {canRedoRevert && (
        <div className="pi-redo-revert-banner" role="status" aria-live="polite">
          <span className="pi-redo-revert-text">
            <RevertArrowIcon size={14} />
            <span>
              {lastRevertedFiles.length > 0
                ? `Code reverted (${lastRevertedFiles.length} ${
                    lastRevertedFiles.length === 1 ? "file" : "files"
                  })`
                : "Code reverted"}
            </span>
          </span>
          {onRedoRevert && (
            <button
              type="button"
              className="pi-redo-revert-btn"
              onClick={onRedoRevert}
            >
              Undo revert
            </button>
          )}
        </div>
      )}

      {isCompacting && (
        <div className="pi-compaction-pill" role="status" aria-live="polite">
          <span className="pi-compaction-dot" aria-hidden="true" />
          <span>Compacting conversation context...</span>
        </div>
      )}

      {retryBanner && (
        <div className="pi-retry-banner" role="status">
          <span className="pi-retry-banner-text">
            <AlertIcon size={15} />
            <span>
              Auto-retrying request (attempt {retryBanner.attempt} of {retryBanner.maxAttempts},{" "}
              {Math.ceil(retryBanner.delayMs / 1000)}s backoff)...
            </span>
          </span>
          <button type="button" className="md3-btn-outlined" onClick={onAbortRetry}>
            Abort retry
          </button>
        </div>
      )}
    </div>
  );
}
