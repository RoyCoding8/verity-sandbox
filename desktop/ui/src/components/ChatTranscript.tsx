import {
  memo,
  useEffect,
  useMemo,
  useRef,
  useState,
  type MouseEvent,
  type ReactNode,
} from "react";
import { isAllowedRasterMime, tauriApi, type PiChatMessage, type PiToolCallState, type PiTurnStep, type ThinkingDisplayMode } from "../api/tauri";
import { parseStructuredSegments, type VerityHandoffPayload } from "../lib/formatStructured";
import {
  isAllowedExternalUrl,
  parseMarkdownSegments,
  stripMarkdownToPlainText,
} from "../lib/markdown";
import { useVisibleElapsedSeconds } from "../hooks/useVisibleTimer";
import { tokenizeCode } from "../lib/syntaxHighlight";
import { isThinkingExpanded, type RetryBannerState } from "../state/piStore";
import { formatDurationSecs, type SubagentStatus, type SubagentTaskItem } from "../types/verity";
import {
  AlertIcon,
  CheckIcon,
  ChevronDownIcon,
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
  readonly activeTurnStartedAtMs?: number | null;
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
// Brain Icon (for Deep-Code muted thinking rows)
// ============================================================

export function BrainIcon({ size = 14, className }: { readonly size?: number; readonly className?: string }) {
  return (
    <svg
      width={size}
      height={size}
      viewBox="0 0 24 24"
      fill="none"
      stroke="currentColor"
      strokeWidth={1.7}
      strokeLinecap="round"
      strokeLinejoin="round"
      aria-hidden="true"
      className={className}
    >
      <path d="M9.5 2A2.5 2.5 0 0 1 12 4.5v15a2.5 2.5 0 0 1-4.96.44 2.5 2.5 0 0 1-2.96-3.08 3 3 0 0 1-.34-5.58 2.5 2.5 0 0 1 1.32-4.24 2.5 2.5 0 0 1 4.44-1.54Z" />
      <path d="M14.5 2A2.5 2.5 0 0 0 12 4.5v15a2.5 2.5 0 0 0 4.96.44 2.5 2.5 0 0 0 2.96-3.08 3 3 0 0 0 .34-5.58 2.5 2.5 0 0 0-1.32-4.24 2.5 2.5 0 0 0-4.44-1.54Z" />
    </svg>
  );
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
// GFM Markdown Renderer (micromark + 1,000-char highlight guard)
// ============================================================

const HIGHLIGHT_CHAR_LIMIT = 1000;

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

  const tokens = useMemo(
    () => (code.length > HIGHLIGHT_CHAR_LIMIT ? null : tokenizeCode(code, lang)),
    [code, lang]
  );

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
          {tokens === null
            ? code
            : tokens.map((tok, idx) =>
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
  variant = "default",
  onExternalLinkError,
}: {
  readonly content: string;
  readonly streaming?: boolean;
  readonly variant?: "default" | "compact";
  readonly onExternalLinkError: ExternalLinkError;
}) {
  const segments = useMemo(() => parseMarkdownSegments(content), [content]);

  function handleContainerClick(event: MouseEvent<HTMLDivElement>): void {
    const target = event.target as HTMLElement | null;
    const anchor = target?.closest?.("a[href]") as HTMLAnchorElement | null;
    if (!anchor) return;
    const href = anchor.getAttribute("href");
    if (!href) return;
    void handleExternalLinkClick(
      event as unknown as MouseEvent<HTMLAnchorElement>,
      href,
      onExternalLinkError
    );
  }

  return (
    <div
      className={variant === "compact" ? "pi-md pi-md--compact" : "pi-md"}
      onClick={handleContainerClick}
    >
      {segments.map((seg, index) =>
        seg.kind === "code" ? (
          <CodeBlock key={`code-${index}`} lang={seg.lang} code={seg.code} />
        ) : (
          <div
            key={`html-${index}`}
            className="pi-md-html"
            dangerouslySetInnerHTML={{ __html: seg.html }}
          />
        )
      )}
      {streaming && <span className="pi-streaming-caret" aria-label="Streaming" />}
    </div>
  );
});

// ============================================================
// Structured JSON & Verity Handoff Renderer
// ============================================================

const CollapsibleJsonBlock = memo(function CollapsibleJsonBlock({
  formatted,
  summary,
  defaultOpen = false,
}: {
  readonly formatted: string;
  readonly summary: string;
  readonly defaultOpen?: boolean;
}) {
  const [open, setOpen] = useState(defaultOpen);
  const tokens = useMemo(() => (open ? tokenizeCode(formatted, "json") : []), [open, formatted]);

  return (
    <div className="pi-json-block">
      <button
        type="button"
        className="pi-json-toggle"
        aria-expanded={open}
        onClick={() => setOpen((prev) => !prev)}
      >
        <span className="pi-json-badge">JSON</span>
        <span className="pi-json-summary">{summary}</span>
        <span className={`pi-row-chevron${open ? " expanded" : ""}`}>
          <ChevronRightIcon size={13} />
        </span>
      </button>
      {open && (
        <pre className="pi-json-pre">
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
      )}
    </div>
  );
});

function VerityHandoffView({
  handoff,
  onExternalLinkError,
}: {
  readonly handoff: VerityHandoffPayload;
  readonly onExternalLinkError: ExternalLinkError;
}) {
  const [showRaw, setShowRaw] = useState(false);
  const formattedRaw = useMemo(() => {
    try {
      return JSON.stringify(JSON.parse(handoff.rawJson), null, 2);
    } catch {
      return handoff.rawJson;
    }
  }, [handoff.rawJson]);

  return (
    <div className="pi-handoff-block">
      {handoff.summary && (
        <MarkdownView
          content={handoff.summary}
          onExternalLinkError={onExternalLinkError}
        />
      )}
      <div className="pi-handoff-meta">
        <span
          className="pi-handoff-commit"
          title={`Candidate commit ${handoff.candidateCommit}`}
        >
          <GitBranchIcon size={11} />
          <span>{handoff.shortCommit}</span>
        </span>
        <button
          type="button"
          className="pi-handoff-raw-btn"
          aria-expanded={showRaw}
          onClick={() => setShowRaw((prev) => !prev)}
        >
          {showRaw ? "Hide JSON" : "View JSON"}
        </button>
      </div>
      {showRaw && (
        <CollapsibleJsonBlock formatted={formattedRaw} summary="handoff payload" defaultOpen />
      )}
    </div>
  );
}

const NOOP_LINK_ERROR: ExternalLinkError = () => {};

export const StructuredContent = memo(function StructuredContent({
  content,
  streaming,
  mode = "markdown",
  onExternalLinkError = NOOP_LINK_ERROR,
}: {
  readonly content: string;
  readonly streaming?: boolean;
  readonly mode?: "markdown" | "plain";
  readonly onExternalLinkError?: ExternalLinkError;
}) {
  const segments = useMemo(() => parseStructuredSegments(content), [content]);

  if (segments.length === 1 && segments[0].kind === "text") {
    return mode === "markdown" ? (
      <MarkdownView
        content={segments[0].text}
        streaming={streaming}
        onExternalLinkError={onExternalLinkError}
      />
    ) : (
      <pre className="pi-tool-output-pre">{segments[0].text}</pre>
    );
  }

  return (
    <div className="pi-structured-content">
      {segments.map((seg, idx) => {
        const isLast = idx === segments.length - 1;
        switch (seg.kind) {
          case "handoff":
            return (
              <VerityHandoffView
                key={`h-${idx}`}
                handoff={seg.handoff}
                onExternalLinkError={onExternalLinkError}
              />
            );
          case "json":
            return (
              <CollapsibleJsonBlock
                key={`j-${idx}`}
                formatted={seg.formatted}
                summary={seg.summary}
              />
            );
          case "text":
            return mode === "markdown" ? (
              <MarkdownView
                key={`t-${idx}`}
                content={seg.text}
                streaming={Boolean(streaming && isLast)}
                onExternalLinkError={onExternalLinkError}
              />
            ) : (
              <pre key={`t-${idx}`} className="pi-tool-output-pre">
                {seg.text}
              </pre>
            );
          default: {
            const _exhaustive: never = seg;
            return _exhaustive;
          }
        }
      })}
    </div>
  );
});

// ============================================================
// TerminalBlock Tool-Call Row (dsh pattern)
// ============================================================

const ANSI_ESC_RE = /(?:\u001b\[[0-9;?]*[ -/]*[@-~]|\u001b\][^\u0007\u001b]*(?:\u0007|\u001b\\))/g;
const TERMINAL_FOLD_THRESHOLD = 16;
const TERMINAL_HEAD_LINES = 8;
const TERMINAL_TAIL_LINES = 8;

export function sanitizeTerminalOutput(raw: string): string {
  const stripped = raw.replace(ANSI_ESC_RE, "");
  return stripped
    .replace(/\r\n/g, "\n")
    .split("\n")
    .map((line) => {
      if (!line.includes("\r")) return line;
      const parts = line.split("\r");
      for (let i = parts.length - 1; i >= 0; i -= 1) {
        if (parts[i].length > 0) return parts[i];
      }
      return "";
    })
    .join("\n");
}

function formatToolRowHeader(tool: PiToolCallState): {
  readonly prompt: string;
  readonly label: string;
} {
  const cmd = tool.command?.replace(/\s+/g, " ").trim();
  if (cmd) {
    return { prompt: "$", label: cmd };
  }
  const argSummary = tool.argsSummary?.replace(/\s+/g, " ").trim();
  if (argSummary) {
    return { prompt: ">_", label: `${tool.name}  ${argSummary}` };
  }
  const fallback = tool.detail?.replace(/\s+/g, " ").trim();
  const isShell = tool.name === "bash" || tool.name === "shell" || tool.name === "run_command";
  if (isShell && fallback) {
    return { prompt: "$", label: fallback };
  }
  return { prompt: ">_", label: fallback ? `${tool.name}  ${fallback}` : tool.name };
}

function FoldedTerminalOutput({
  text,
  streaming = false,
  onExternalLinkError,
}: {
  readonly text: string;
  readonly streaming?: boolean;
  readonly onExternalLinkError: ExternalLinkError;
}) {
  const [showAll, setShowAll] = useState(false);
  const cleaned = useMemo(() => sanitizeTerminalOutput(text), [text]);
  const lines = useMemo(() => cleaned.split("\n"), [cleaned]);
  const isFoldable = lines.length > TERMINAL_FOLD_THRESHOLD;

  if (!isFoldable || showAll) {
    return (
      <div className="pi-terminal-output-wrap">
        {streaming ? (
          <pre className="pi-tool-output-pre pi-tool-output-pre--streaming">{cleaned}</pre>
        ) : (
          <StructuredContent
            content={cleaned}
            mode="plain"
            onExternalLinkError={onExternalLinkError}
          />
        )}
        {isFoldable && (
          <button
            type="button"
            className="pi-terminal-fold-btn"
            onClick={() => setShowAll(false)}
          >
            Collapse output ({lines.length} lines)
          </button>
        )}
      </div>
    );
  }

  const head = lines.slice(0, TERMINAL_HEAD_LINES).join("\n");
  const tail = lines.slice(-TERMINAL_TAIL_LINES).join("\n");
  const omitted = lines.length - TERMINAL_HEAD_LINES - TERMINAL_TAIL_LINES;

  return (
    <div className="pi-terminal-output-wrap">
      <pre className={streaming ? "pi-tool-output-pre pi-tool-output-pre--streaming" : "pi-tool-output-pre"}>
        {head}
      </pre>
      <button
        type="button"
        className="pi-terminal-fold-btn"
        onClick={() => setShowAll(true)}
      >
        Show {omitted} hidden {omitted === 1 ? "line" : "lines"} ({lines.length} total)
      </button>
      <pre className={streaming ? "pi-tool-output-pre pi-tool-output-pre--streaming" : "pi-tool-output-pre"}>
        {tail}
      </pre>
    </div>
  );
}

export function ToolCallRow({
  tool,
  onExternalLinkError = NOOP_LINK_ERROR,
}: {
  readonly tool: PiToolCallState;
  readonly onExternalLinkError?: ExternalLinkError;
}) {
  const [expanded, setExpanded] = useState(false);
  const outputText =
    tool.partialOutput && tool.partialOutput.trim().length > 0
      ? tool.partialOutput
      : !tool.command && !tool.argsSummary && tool.detail && tool.detail.trim().length > 0
        ? tool.detail
        : undefined;
  const header = formatToolRowHeader(tool);
  const showDot = tool.status === "running" || tool.status === "error";
  const showExitCodePill =
    tool.status === "error" &&
    typeof tool.exitCode === "number" &&
    Number.isFinite(tool.exitCode) &&
    tool.exitCode !== 0;
  const showLivePartial =
    !expanded &&
    tool.status === "running" &&
    Boolean(tool.partialOutput && tool.partialOutput.trim().length > 0);

  return (
    <div className={`pi-tool-row${expanded ? " pi-tool-row--expanded" : ""}`}>
      <button
        type="button"
        className="pi-tool-row-btn"
        aria-expanded={expanded}
        onClick={() => setExpanded((prev) => !prev)}
      >
        <span className="pi-tool-prompt" aria-hidden="true">
          {header.prompt}
        </span>
        {showDot && (
          <span
            className={`pi-tool-status-dot ${tool.status}`}
            aria-label={tool.status === "running" ? "Running" : "Failed"}
          />
        )}
        <span className="pi-tool-summary" title={header.label}>
          {header.label}
        </span>
        {showExitCodePill && (
          <span className="pi-tool-exit-pill" title={`Exited with code ${tool.exitCode}`}>
            exit {tool.exitCode}
          </span>
        )}
        <span className={`pi-row-chevron${expanded ? " expanded" : ""}`}>
          <ChevronRightIcon size={13} />
        </span>
      </button>

      {showLivePartial && tool.partialOutput && (
        <div className="pi-tool-row-live">
          <FoldedTerminalOutput
            text={tool.partialOutput}
            streaming
            onExternalLinkError={onExternalLinkError}
          />
        </div>
      )}

      {expanded && (
        <div className="pi-tool-row-body">
          {outputText ? (
            <FoldedTerminalOutput
              text={outputText}
              onExternalLinkError={onExternalLinkError}
            />
          ) : (
            <div className="pi-tool-empty-note">No output recorded.</div>
          )}
        </div>
      )}
    </div>
  );
}

// ============================================================
// Borderless Muted Single-Line Thinking Row (Deep-Code style)
// ============================================================

export function ThinkingRow({
  thinking,
  streaming = false,
  defaultExpanded = false,
  onExternalLinkError = NOOP_LINK_ERROR,
}: {
  readonly thinking: string;
  readonly streaming?: boolean;
  readonly defaultExpanded?: boolean;
  readonly onExternalLinkError?: ExternalLinkError;
}) {
  const [expanded, setExpanded] = useState(defaultExpanded);
  const proseRef = useRef<HTMLDivElement | null>(null);

  useEffect(() => {
    setExpanded(defaultExpanded);
  }, [defaultExpanded]);

  useEffect(() => {
    if (streaming && expanded && proseRef.current) {
      proseRef.current.scrollTop = proseRef.current.scrollHeight;
    }
  }, [streaming, expanded, thinking]);

  const preview = useMemo(() => stripMarkdownToPlainText(thinking), [thinking]);

  return (
    <div className={`pi-thinking-row${streaming ? " pi-thinking-row--streaming" : ""}`}>
      <button
        type="button"
        className="pi-thinking-row-btn"
        aria-expanded={expanded}
        onClick={() => setExpanded((prev) => !prev)}
      >
        <span className="pi-thinking-row-icon" aria-hidden="true">
          {streaming ? <ThinkingConstellation animated /> : <BrainIcon size={14} />}
        </span>
        <span className="pi-thinking-row-preview">
          {preview || (streaming ? "Thinking..." : "Reasoning")}
        </span>
        <span className={`pi-row-chevron${expanded ? " expanded" : ""}`}>
          <ChevronRightIcon size={13} />
        </span>
      </button>

      {expanded && (
        <div ref={proseRef} className="pi-thinking-row-prose">
          <MarkdownView
            content={thinking}
            variant="compact"
            streaming={streaming}
            onExternalLinkError={onExternalLinkError}
          />
        </div>
      )}
    </div>
  );
}

// ============================================================
// Single "Worked for Xs v" Collapsible Turn Header
// ============================================================

export function formatWorkedDuration(durationMs?: number | null, stopped = false): string {
  const prefix = stopped ? "Stopped after" : "Worked for";
  if (typeof durationMs !== "number" || !Number.isFinite(durationMs) || durationMs < 0) {
    return stopped ? "Stopped" : "Worked";
  }
  const secs = durationMs / 1000;
  if (secs < 10) {
    const rounded = Math.max(0.1, Math.round(secs * 10) / 10);
    return `${prefix} ${Number.isInteger(rounded) ? `${rounded}s` : `${rounded.toFixed(1)}s`}`;
  }
  if (secs < 60) {
    return `${prefix} ${Math.round(secs)}s`;
  }
  return `${prefix} ${formatDurationSecs(secs)}`;
}

function formatLiveWorkingSecs(elapsedSecs: number): string {
  const clamped = Math.max(0, Math.floor(elapsedSecs));
  if (clamped < 60) return `Working for ${clamped}s`;
  return `Working for ${formatDurationSecs(clamped)}`;
}

function LiveWorkingHeader({
  startedAtMs,
}: {
  readonly startedAtMs: number | null;
}) {
  const nowPerf = () => (typeof performance !== "undefined" ? performance.now() : Date.now());
  const computeInitialMs = (startMs: number | null): number =>
    typeof startMs === "number" && Number.isFinite(startMs) && startMs > 0
      ? Math.max(0, Date.now() - startMs)
      : 0;

  const baseElapsedMsRef = useRef<number>(computeInitialMs(startedAtMs));
  const anchorPerfRef = useRef<number>(nowPerf());
  const maxElapsedSecsRef = useRef<number>(Math.floor(baseElapsedMsRef.current / 1000));
  const [elapsedSecs, setElapsedSecs] = useState<number>(maxElapsedSecsRef.current);

  useEffect(() => {
    const nextBase = Math.max(
      maxElapsedSecsRef.current * 1000,
      computeInitialMs(startedAtMs)
    );
    baseElapsedMsRef.current = nextBase;
    anchorPerfRef.current = nowPerf();
    const nextSecs = Math.max(maxElapsedSecsRef.current, Math.floor(nextBase / 1000));
    maxElapsedSecsRef.current = nextSecs;
    setElapsedSecs(nextSecs);
  }, [startedAtMs]);

  useEffect(() => {
    const id = window.setInterval(() => {
      const totalMs = baseElapsedMsRef.current + Math.max(0, nowPerf() - anchorPerfRef.current);
      const nextSecs = Math.max(maxElapsedSecsRef.current, Math.floor(totalMs / 1000));
      if (nextSecs !== maxElapsedSecsRef.current) {
        maxElapsedSecsRef.current = nextSecs;
        setElapsedSecs(nextSecs);
      }
    }, 1000);
    return () => window.clearInterval(id);
  }, []);

  return (
    <div className="pi-working-header" role="status" aria-live="polite">
      <ThinkingConstellation animated />
      <span className="pi-working-label">{formatLiveWorkingSecs(elapsedSecs)}</span>
    </div>
  );
}

export function WorkedSection({
  turnId,
  durationMs,
  stopped = false,
  timestamp,
  thinkingDisplayMode,
  thinkingExpandedOverrides,
  onToggleThinkingExpanded,
  children,
}: {
  readonly turnId: string;
  readonly durationMs?: number | null;
  readonly stopped?: boolean;
  readonly timestamp?: string;
  readonly thinkingDisplayMode: ThinkingDisplayMode;
  readonly thinkingExpandedOverrides: Readonly<Record<string, boolean>>;
  readonly onToggleThinkingExpanded?: (id: string) => void;
  readonly children: ReactNode;
}) {
  const [localOverride, setLocalOverride] = useState<boolean | undefined>(undefined);
  const expanded = onToggleThinkingExpanded
    ? isThinkingExpanded(thinkingDisplayMode, thinkingExpandedOverrides, turnId)
    : (localOverride ?? thinkingDisplayMode === "verbose");

  const label = formatWorkedDuration(durationMs, stopped);

  return (
    <div className={`pi-worked-section${expanded ? " pi-worked-section--expanded" : ""}`}>
      <button
        type="button"
        className="pi-worked-header"
        aria-expanded={expanded}
        onClick={() => {
          if (onToggleThinkingExpanded) {
            onToggleThinkingExpanded(turnId);
          } else {
            setLocalOverride((prev) => !(prev ?? thinkingDisplayMode === "verbose"));
          }
        }}
      >
        <span className="pi-worked-header-left">
          <span className="pi-worked-label">{label}</span>
          <span className={`pi-worked-chevron${expanded ? " expanded" : ""}`}>
            <ChevronDownIcon size={13} />
          </span>
        </span>
        {timestamp && <span className="pi-thinking-time">{timestamp}</span>}
      </button>

      {expanded && <div className="pi-worked-body">{children}</div>}
    </div>
  );
}

// ============================================================
// Quiet Starter Prompt Lines & Thinking Indicator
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

// ============================================================
// Inline Subagent Card
// ============================================================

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
  onExternalLinkError,
}: {
  readonly task: SubagentTaskItem;
  readonly onOpenTab?: (task: SubagentTaskItem) => void;
  readonly onExternalLinkError: ExternalLinkError;
}) {
  const [expanded, setExpanded] = useState(false);
  const statusInfo = subagentStatusMeta(task.status);
  const title = task.goal.trim() || task.taskId;
  const fullSummary =
    task.result?.summary?.trim() ||
    task.handoff?.verdict.reason?.trim() ||
    task.result?.reason?.trim() ||
    "Delegated task recorded.";
  const snippet = useMemo(() => stripMarkdownToPlainText(fullSummary), [fullSummary]);
  const liveSecs = useVisibleElapsedSeconds(
    task.status === "running",
    task.budget?.wallClockSecsUsed ?? 0
  );
  const durationLabel =
    task.status === "running"
      ? formatDurationSecs(liveSecs)
      : task.budget && task.budget.wallClockSecsUsed > 0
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
          <div className="pi-subagent-summary">
            <StructuredContent
              content={fullSummary}
              onExternalLinkError={onExternalLinkError}
            />
          </div>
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
// Turn Grouping & Subagent Anchoring (Pure Helpers)
// ============================================================

type TranscriptBlock =
  | { readonly kind: "user"; readonly message: PiChatMessage; readonly userTurnIndex: number }
  | { readonly kind: "system"; readonly message: PiChatMessage }
  | { readonly kind: "notice"; readonly message: PiChatMessage }
  | { readonly kind: "assistant_turn"; readonly id: string; readonly messages: readonly PiChatMessage[] };

function groupTranscriptBlocks(messages: readonly PiChatMessage[]): readonly TranscriptBlock[] {
  const blocks: TranscriptBlock[] = [];
  let userTurnIndex = 0;
  let pendingAssistant: PiChatMessage[] = [];

  const flushAssistant = () => {
    if (pendingAssistant.length === 0) return;
    blocks.push({
      kind: "assistant_turn",
      id: `turn:${pendingAssistant[0].id}`,
      messages: pendingAssistant,
    });
    pendingAssistant = [];
  };

  for (const msg of messages) {
    if (msg.role === "assistant") {
      pendingAssistant.push(msg);
    } else if (msg.role === "user") {
      flushAssistant();
      blocks.push({ kind: "user", message: msg, userTurnIndex });
      userTurnIndex += 1;
    } else if (msg.role === "notice") {
      if (msg.content.trim().length > 0) {
        flushAssistant();
        blocks.push({ kind: "notice", message: msg });
      }
    } else {
      const hasContent = msg.content.trim().length > 0;
      const hasAttachments = Boolean(msg.attachments && msg.attachments.length > 0);
      if (hasContent || hasAttachments) {
        flushAssistant();
        blocks.push({ kind: "system", message: msg });
      }
    }
  }
  flushAssistant();
  return blocks;
}

function isDelegateToolName(name: string): boolean {
  const lower = name.toLowerCase();
  return lower.includes("delegate") || lower.includes("subagent");
}

function anchorSubagentsToTurns(
  blocks: readonly TranscriptBlock[],
  subagents: readonly SubagentTaskItem[]
): {
  readonly byTurnId: ReadonlyMap<string, readonly SubagentTaskItem[]>;
  readonly orphans: readonly SubagentTaskItem[];
} {
  if (subagents.length === 0) {
    return { byTurnId: new Map(), orphans: [] };
  }

  const assistantTurns = blocks.filter(
    (b): b is Extract<TranscriptBlock, { kind: "assistant_turn" }> => b.kind === "assistant_turn"
  );
  if (assistantTurns.length === 0) {
    return { byTurnId: new Map(), orphans: subagents };
  }

  const byTurnId = new Map<string, SubagentTaskItem[]>();
  const matchedTaskIds = new Set<string>();
  const delegateSlots: { readonly turnId: string; used: boolean }[] = [];

  for (const turn of assistantTurns) {
    for (const msg of turn.messages) {
      for (const tool of msg.toolCalls ?? []) {
        if (isDelegateToolName(tool.name)) {
          delegateSlots.push({ turnId: turn.id, used: false });
        }
      }
    }
  }

  const attach = (turnId: string, task: SubagentTaskItem) => {
    const list = byTurnId.get(turnId);
    if (list) list.push(task);
    else byTurnId.set(turnId, [task]);
    matchedTaskIds.add(task.taskId);
  };

  // Pass 1: exact taskId match inside tool calls or assistant message text/thinking.
  for (const task of subagents) {
    for (const turn of assistantTurns) {
      const matchesTurn = turn.messages.some((msg) => {
        if (msg.content.includes(task.taskId) || msg.thinking?.includes(task.taskId)) {
          return true;
        }
        return Boolean(
          msg.toolCalls?.some(
            (t) =>
              t.id.includes(task.taskId) ||
              t.detail?.includes(task.taskId) ||
              t.partialOutput?.includes(task.taskId)
          )
        );
      });
      if (matchesTurn) {
        attach(turn.id, task);
        const slot = delegateSlots.find((s) => s.turnId === turn.id && !s.used);
        if (slot) slot.used = true;
        break;
      }
    }
  }

  // Pass 2: match remaining subagents chronologically to unmatched delegate tool call slots.
  for (const task of subagents) {
    if (matchedTaskIds.has(task.taskId)) continue;
    const slot = delegateSlots.find((s) => !s.used);
    if (slot) {
      slot.used = true;
      attach(slot.turnId, task);
    }
  }

  // Remaining subagents with no matching turn stay in the orphan fallback section.
  const orphans = subagents.filter((t) => !matchedTaskIds.has(t.taskId));
  return { byTurnId, orphans };
}

function computeTurnDurationMs(messages: readonly PiChatMessage[]): number | null {
  let earliestStart: number | null = null;
  let latestEnd: number | null = null;
  for (const msg of messages) {
    if (typeof msg.turnStartedAtMs === "number" && Number.isFinite(msg.turnStartedAtMs) && msg.turnStartedAtMs > 0) {
      earliestStart = earliestStart === null ? msg.turnStartedAtMs : Math.min(earliestStart, msg.turnStartedAtMs);
    }
    if (typeof msg.turnEndedAtMs === "number" && Number.isFinite(msg.turnEndedAtMs) && msg.turnEndedAtMs > 0) {
      latestEnd = latestEnd === null ? msg.turnEndedAtMs : Math.max(latestEnd, msg.turnEndedAtMs);
    }
  }
  if (earliestStart !== null && latestEnd !== null && latestEnd >= earliestStart) {
    return latestEnd - earliestStart;
  }

  let total = 0;
  let hasAny = false;
  for (const msg of messages) {
    if (typeof msg.thinkingDurationMs === "number" && Number.isFinite(msg.thinkingDurationMs)) {
      total += Math.max(0, msg.thinkingDurationMs);
      hasAny = true;
    }
  }
  return hasAny ? total : null;
}

function collectTurnSteps(
  turnMsgs: readonly PiChatMessage[],
  extraLiveTools: readonly PiToolCallState[]
): readonly PiTurnStep[] {
  const steps: PiTurnStep[] = [];
  const seenToolIds = new Set<string>();

  for (const m of turnMsgs) {
    if (m.steps !== undefined) {
      for (const step of m.steps) {
        if (step.kind === "tool_call") {
          if (seenToolIds.has(step.tool.id)) continue;
          seenToolIds.add(step.tool.id);
          steps.push(step);
        } else if (step.text.trim().length > 0) {
          steps.push(step);
        }
      }
      continue;
    }

    // Legacy fallback for messages without chronological steps
    if (m.thinking && m.thinking.trim().length > 0) {
      steps.push({
        kind: "thinking",
        id: `${m.id}:legacy-think`,
        text: m.thinking,
        streaming: Boolean(m.streaming && (m.thinkingStreaming ?? !m.content.trim())),
        startedAtMs: m.thinkingStartedAtMs,
        durationMs: m.thinkingDurationMs,
      });
    }
    if (m.content.trim().length > 0) {
      steps.push({
        kind: "text",
        id: `${m.id}:legacy-text`,
        text: m.content,
        streaming: Boolean(m.streaming),
      });
    }
    for (const tool of m.toolCalls ?? []) {
      if (seenToolIds.has(tool.id)) continue;
      seenToolIds.add(tool.id);
      steps.push({ kind: "tool_call", tool });
    }
  }

  for (const tool of extraLiveTools) {
    if (seenToolIds.has(tool.id)) continue;
    seenToolIds.add(tool.id);
    steps.push({ kind: "tool_call", tool });
  }

  return steps;
}

// ============================================================
// ChatTranscript
// ============================================================

export function ChatTranscript({
  sessionId,
  messages,
  isStreaming,
  liveTools,
  activeTurnStartedAtMs = null,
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

  // message.steps is the single source of truth for tool calls; keep liveTools prop accepted for API compatibility.
  void liveTools;

  const blocks = useMemo(() => groupTranscriptBlocks(messages), [messages]);
  const { byTurnId: anchoredSubagentsByTurn, orphans: orphanSubagents } = useMemo(
    () => anchorSubagentsToTurns(blocks, subagents),
    [blocks, subagents]
  );

  const lastAssistantBlockIdx = useMemo(() => {
    for (let i = blocks.length - 1; i >= 0; i -= 1) {
      if (blocks[i].kind === "assistant_turn") return i;
    }
    return -1;
  }, [blocks]);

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
              {blocks.map((block, blockIdx) => {
                if (block.kind === "notice") {
                  const notice = block.message;
                  const isSubagentNotice = notice.customType === "verity-subagent-complete";
                  const noticeTitle = isSubagentNotice ? "Subagent completed" : "Status notice";
                  return (
                    <aside
                      key={notice.id}
                      className={`pi-notice-card${isSubagentNotice ? " pi-notice-card--subagent" : ""}`}
                      role="status"
                    >
                      <div className="pi-notice-header">
                        <span className="pi-notice-icon" aria-hidden="true">
                          {isSubagentNotice ? <CpuIcon size={13} /> : <InfoIcon size={13} />}
                        </span>
                        <span className="pi-notice-title">{noticeTitle}</span>
                        {notice.timestamp && (
                          <span className="pi-notice-time">{notice.timestamp}</span>
                        )}
                      </div>
                      <div className="pi-notice-body">
                        <MarkdownView
                          content={notice.content}
                          variant="compact"
                          onExternalLinkError={onExternalLinkError}
                        />
                      </div>
                    </aside>
                  );
                }

                if (block.kind === "user" || block.kind === "system") {
                  const message = block.message;
                  const hasContent = message.content.trim().length > 0;
                  return (
                    <article key={message.id} className={`pi-message-row ${message.role}`}>
                      <div className="pi-message-header">
                        {message.role === "user" ? (
                          <span className="pi-role-avatar user" aria-hidden="true">
                            U
                          </span>
                        ) : (
                          <span className="pi-role-avatar system" aria-hidden="true">
                            <InfoIcon size={12} />
                          </span>
                        )}
                        <span className="pi-message-role">
                          {message.role === "user" ? "You" : "System"}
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
                        <MarkdownView
                          content={message.content}
                          streaming={message.streaming}
                          onExternalLinkError={onExternalLinkError}
                        />
                      </div>

                      {message.role === "user" && (
                        <div
                          className={`pi-message-actions user${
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

                          {onRevertTurn && (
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

                      {block.kind === "user" &&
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
                                  block.userTurnIndex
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
                                  block.userTurnIndex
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
                }

                // Assistant turn block: live "Working for Xs" -> collapsible "Worked for Xs" + chronological steps + final answer
                const turnMsgs = block.messages;
                const isLastAssistantTurn = blockIdx === lastAssistantBlockIdx;
                const isTurnStreaming =
                  turnMsgs.some((m) => Boolean(m.streaming)) ||
                  (isLastAssistantTurn && isStreaming);

                const allSteps = collectTurnSteps(turnMsgs, []);

                const lastStep = allSteps.length > 0 ? allSteps[allSteps.length - 1] : null;
                const trailingFinalTextStep =
                  lastStep && lastStep.kind === "text" && lastStep.text.trim().length > 0
                    ? lastStep
                    : null;
                const workSteps = trailingFinalTextStep ? allSteps.slice(0, -1) : allSteps;

                const finalMsg = turnMsgs[turnMsgs.length - 1];
                const finalContent = trailingFinalTextStep ? trailingFinalTextStep.text : "";
                const errorMsg = [...turnMsgs]
                  .reverse()
                  .find((m) => m.stopReason === "error" || Boolean(m.errorMessage?.trim()));
                const finalErrorText = errorMsg?.errorMessage?.trim() ?? "";
                const isErrorTurn = Boolean(errorMsg);
                const isStoppedTurn =
                  isErrorTurn ||
                  turnMsgs.some(
                    (m) =>
                      m.stopReason === "aborted" ||
                      m.stopReason === "cancelled" ||
                      m.stopReason === "canceled"
                  );

                const hasWorkSteps = workSteps.length > 0;
                const turnDurationMs = computeTurnDurationMs(turnMsgs);
                const turnTimestamp = finalMsg?.timestamp;
                const liveStartedAtMs =
                  activeTurnStartedAtMs ?? turnMsgs[0]?.turnStartedAtMs ?? null;
                const anchoredSubagents = anchoredSubagentsByTurn.get(block.id) ?? [];

                const renderWorkItems = () => (
                  <div className="pi-work-items">
                    {workSteps.map((step) => {
                      if (step.kind === "thinking") {
                        const activeThinking = Boolean(step.streaming && isTurnStreaming);
                        return (
                          <ThinkingRow
                            key={step.id}
                            thinking={step.text}
                            streaming={activeThinking}
                            defaultExpanded={thinkingDisplayMode === "verbose" || activeThinking}
                            onExternalLinkError={onExternalLinkError}
                          />
                        );
                      }
                      if (step.kind === "text") {
                        return (
                          <div key={step.id} className="pi-intermediate-prose">
                            <StructuredContent
                              content={step.text}
                              onExternalLinkError={onExternalLinkError}
                            />
                          </div>
                        );
                      }
                      return (
                        <ToolCallRow
                          key={step.tool.id}
                          tool={step.tool}
                          onExternalLinkError={onExternalLinkError}
                        />
                      );
                    })}
                  </div>
                );

                return (
                  <article key={block.id} className="pi-message-row assistant">
                    <div className="pi-message-bubble assistant">
                      {isTurnStreaming ? (
                        <>
                          <LiveWorkingHeader startedAtMs={liveStartedAtMs} />
                          {hasWorkSteps && renderWorkItems()}
                        </>
                      ) : hasWorkSteps || isStoppedTurn ? (
                        <WorkedSection
                          turnId={block.id}
                          durationMs={turnDurationMs}
                          stopped={isStoppedTurn}
                          timestamp={turnTimestamp}
                          thinkingDisplayMode={thinkingDisplayMode}
                          thinkingExpandedOverrides={thinkingExpandedOverrides}
                          onToggleThinkingExpanded={onToggleThinkingExpanded}
                        >
                          {hasWorkSteps ? renderWorkItems() : null}
                        </WorkedSection>
                      ) : (
                        <div className="pi-message-header">
                          <span className="pi-role-avatar assistant" aria-hidden="true">
                            <VerityLogoMark size={13} strokeWidth={2.1} />
                          </span>
                          <span className="pi-message-role">Verity</span>
                          {turnTimestamp && (
                            <span className="pi-message-time">{turnTimestamp}</span>
                          )}
                        </div>
                      )}

                      {finalContent && (
                        <div className="pi-final-answer">
                          <StructuredContent
                            content={finalContent}
                            streaming={Boolean(trailingFinalTextStep?.streaming && isTurnStreaming && !isErrorTurn)}
                            onExternalLinkError={onExternalLinkError}
                          />
                        </div>
                      )}

                      {isErrorTurn && (
                        <div className="pi-turn-error-callout" role="alert">
                          <span className="pi-turn-error-icon" aria-hidden="true">
                            <AlertIcon size={15} />
                          </span>
                          <span className="pi-turn-error-text">
                            {finalErrorText || "The response stopped due to an error."}
                          </span>
                        </div>
                      )}

                      {anchoredSubagents.length > 0 && (
                        <section
                          className="pi-subagent-list pi-subagent-list--anchored"
                          aria-label="Delegated subagents"
                        >
                          {anchoredSubagents.map((task) => (
                            <InlineSubagentCard
                              key={task.taskId}
                              task={task}
                              onOpenTab={onOpenSubagentTab}
                              onExternalLinkError={onExternalLinkError}
                            />
                          ))}
                        </section>
                      )}
                    </div>

                    {!isTurnStreaming && finalContent && finalMsg && (
                      <div className="pi-message-actions assistant">
                        <button
                          type="button"
                          className={`pi-msg-action-btn${
                            copiedMessageId === finalMsg.id ? " copied" : ""
                          }`}
                          onClick={() => void handleCopyMessage(finalMsg.id, finalContent)}
                          aria-label={
                            copiedMessageId === finalMsg.id
                              ? "Copied message"
                              : "Copy message"
                          }
                          title="Copy message markdown"
                        >
                          {copiedMessageId === finalMsg.id ? (
                            <CheckIcon size={13} />
                          ) : (
                            <CopyIcon size={13} />
                          )}
                          <span>{copiedMessageId === finalMsg.id ? "Copied" : "Copy"}</span>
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
                  <div className="pi-message-bubble assistant">
                    <LiveWorkingHeader startedAtMs={activeTurnStartedAtMs} />
                  </div>
                </article>
              )}
            </>
          )}

          {orphanSubagents.length > 0 && (
            <section className="pi-subagent-list" aria-label="Delegated subagents">
              {orphanSubagents.map((task) => (
                <InlineSubagentCard
                  key={task.taskId}
                  task={task}
                  onOpenTab={onOpenSubagentTab}
                  onExternalLinkError={onExternalLinkError}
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
