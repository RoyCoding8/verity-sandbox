import { useEffect, useState } from "react";
import { tauriApi, type ThinkingDisplayMode } from "../api/tauri";
import { isThinkingExpanded } from "../state/piStore";
import type { SubagentTaskItem, SubagentTranscriptView } from "../types/verity";
import { formatWorkedDuration } from "./ChatTranscript";
import {
  ChevronRightIcon,
  CpuIcon,
  ShieldCheckIcon,
  TerminalIcon,
} from "./Icons";
import "./SubagentTabView.css";

export interface SubagentTabViewProps {
  readonly taskId: string;
  readonly title: string;
  readonly parentTitle: string;
  readonly repoPath: string | null;
  readonly task: SubagentTaskItem | null;
  readonly thinkingDisplayMode: ThinkingDisplayMode;
  readonly thinkingExpandedOverrides: Readonly<Record<string, boolean>>;
  readonly onToggleThinkingExpanded: (messageId: string) => void;
  readonly onJumpToParent: () => void;
  readonly onOpenSpecReview: (taskId: string) => void;
}

export function SubagentTabView({
  taskId,
  title,
  parentTitle,
  repoPath,
  task,
  thinkingDisplayMode,
  thinkingExpandedOverrides,
  onToggleThinkingExpanded,
  onJumpToParent,
  onOpenSpecReview,
}: SubagentTabViewProps) {
  const [transcript, setTranscript] = useState<SubagentTranscriptView | null>(null);
  const [loading, setLoading] = useState(false);
  const [loadError, setLoadError] = useState<string | null>(null);

  useEffect(() => {
    let cancelled = false;
    if (!repoPath) {
      setTranscript(null);
      setLoading(false);
      setLoadError(null);
      return;
    }
    setLoading(true);
    setLoadError(null);
    void tauriApi
      .readSubagentTranscript(repoPath, taskId)
      .then((view) => {
        if (!cancelled) {
          setTranscript(view);
          setLoading(false);
        }
      })
      .catch((err: unknown) => {
        if (!cancelled) {
          setLoadError(err instanceof Error ? err.message : String(err));
          setLoading(false);
        }
      });
    return () => {
      cancelled = true;
    };
  }, [repoPath, taskId]);

  const effectivePrompt =
    transcript?.prompt?.trim() ||
    task?.goal?.trim() ||
    `Delegated task ${title}`;
  const effectiveDurationMs =
    transcript?.durationMs ??
    (task?.budget ? Math.round(task.budget.wallClockSecsUsed * 1000) : null);
  const entries = transcript?.entries ?? [];
  const evidence =
    transcript && transcript.evidence.length > 0
      ? transcript.evidence
      : (task?.result?.evidence ?? []);
  const fallbackSummary =
    transcript?.summary?.trim() ||
    task?.result?.summary?.trim() ||
    task?.handoff?.verdict.reason?.trim() ||
    null;

  const summaryThinkingId = `subagent:${taskId}:summary`;
  const summaryExpanded = isThinkingExpanded(
    thinkingDisplayMode,
    thinkingExpandedOverrides,
    summaryThinkingId
  );

  return (
    <div className="stv-shell">
      <div className="stv-scroll" role="log" aria-label={`Subagent transcript for ${title}`}>
        <div className="stv-inner">
          <div className="stv-parent-divider">
            <span className="stv-divider-line" aria-hidden="true" />
            <button
              type="button"
              className="stv-parent-pill"
              onClick={onJumpToParent}
              title={`Return to parent chat: ${parentTitle}`}
            >
              <CpuIcon size={13} />
              <span>Subagent of</span>
              <span className="stv-parent-sep" aria-hidden="true">·</span>
              <span className="stv-parent-name">{parentTitle}</span>
            </button>
            <span className="stv-divider-line" aria-hidden="true" />
          </div>

          <div className="stv-prompt-block">
            <span className="stv-sent-label">Sent by another agent</span>
            <div className="stv-prompt-bubble">{effectivePrompt}</div>
          </div>

          {loading ? (
            <div className="stv-loading" role="status">
              Loading subagent transcript...
            </div>
          ) : (
            <>
              {entries.length > 0 ? (
                <div className="stv-entries">
                  {entries.map((entry) => {
                    const entryThinkingKey = `subagent:${taskId}:${entry.id}`;
                    const thinkingOpen = isThinkingExpanded(
                      thinkingDisplayMode,
                      thinkingExpandedOverrides,
                      entryThinkingKey
                    );
                    return (
                      <article key={entry.id} className={`stv-entry stv-entry--${entry.role}`}>
                        {entry.thinking && entry.thinking.trim().length > 0 && (
                          <div className="stv-thinking">
                            <button
                              type="button"
                              className="stv-worked-btn"
                              aria-expanded={thinkingOpen}
                              onClick={() => onToggleThinkingExpanded(entryThinkingKey)}
                            >
                              <span className="stv-worked-left">
                                <span>{formatWorkedDuration(entry.thinkingDurationMs ?? effectiveDurationMs)}</span>
                                <ChevronRightIcon
                                  size={14}
                                  className={`stv-chevron${thinkingOpen ? " expanded" : ""}`}
                                />
                              </span>
                              {entry.timestamp && (
                                <span className="stv-entry-time">{entry.timestamp}</span>
                              )}
                            </button>
                            {thinkingOpen && (
                              <pre className="stv-thinking-pre">{entry.thinking}</pre>
                            )}
                          </div>
                        )}

                        {entry.role === "tool" ? (
                          <div className="stv-tool-row">
                            <TerminalIcon size={13} />
                            <span className="stv-tool-name">{entry.toolName ?? "tool"}</span>
                            {entry.toolStatus && (
                              <span className={`stv-tool-status stv-tool-status--${entry.toolStatus}`}>
                                {entry.toolStatus}
                              </span>
                            )}
                            {entry.content && (
                              <pre className="stv-tool-output">{entry.content}</pre>
                            )}
                          </div>
                        ) : (
                          entry.content.trim().length > 0 && (
                            <div className="stv-entry-body">{entry.content}</div>
                          )
                        )}
                      </article>
                    );
                  })}
                </div>
              ) : (
                <div className="stv-fallback">
                  <div className="stv-thinking">
                    <button
                      type="button"
                      className="stv-worked-btn"
                      aria-expanded={summaryExpanded}
                      onClick={() => onToggleThinkingExpanded(summaryThinkingId)}
                    >
                      <span className="stv-worked-left">
                        <span>{formatWorkedDuration(effectiveDurationMs)}</span>
                        <ChevronRightIcon
                          size={14}
                          className={`stv-chevron${summaryExpanded ? " expanded" : ""}`}
                        />
                      </span>
                    </button>
                    {summaryExpanded && (
                      <pre className="stv-thinking-pre">
                        {loadError
                          ? `Transcript unavailable (${loadError}). Showing recorded summary.`
                          : "No detailed reasoning trace recorded for this subagent run."}
                      </pre>
                    )}
                  </div>
                  {fallbackSummary && (
                    <div className="stv-entry-body">{fallbackSummary}</div>
                  )}
                </div>
              )}

              {evidence.length > 0 && (
                <section className="stv-evidence-card" aria-label="Verification evidence">
                  <h3 className="stv-evidence-title">Evidence</h3>
                  <ul className="stv-evidence-list">
                    {evidence.map((item, idx) => (
                      <li key={idx}>{item}</li>
                    ))}
                  </ul>
                </section>
              )}

              <div className="stv-footer-actions">
                <button
                  type="button"
                  className="md3-btn-tonal"
                  onClick={() => onOpenSpecReview(taskId)}
                >
                  <ShieldCheckIcon size={15} />
                  <span>Open Spec Review</span>
                </button>
              </div>
            </>
          )}
        </div>
      </div>
    </div>
  );
}
