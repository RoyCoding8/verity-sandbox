import { useEffect, useMemo, useState, type ReactNode } from "react";
import { useEscapeKey } from "../hooks/useEscapeKey";
import type { PiQueueMode, PiSessionStats, SessionSettingsTab, SlashOrSkillCommand, ThinkingDisplayMode } from "../types/pi";
import { displaySlashName, mergeSlashCommands, normalizeCommandSource, sourceBadgeMeta } from "../lib/slashCommands";
import {
  CheckIcon,
  ChevronRightIcon,
  CloseIcon,
  CpuIcon,
  RefreshIcon,
  SearchIcon,
  SettingsIcon,
  SparklesIcon,
  TerminalIcon,
} from "./Icons";
import "./ModalsOverlay.css";
import "./SessionSettingsModal.css";

export type { SessionSettingsTab };

export interface SessionSettingsModalProps {
  open: boolean;
  initialTab?: SessionSettingsTab;
  onClose: () => void;
  autoCompactionEnabled: boolean;
  autoRetryEnabled: boolean;
  steeringMode: PiQueueMode;
  followUpMode: PiQueueMode;
  onToggleAutoCompaction: (enabled: boolean) => void;
  onToggleAutoRetry: (enabled: boolean) => void;
  onChangeSteeringMode: (mode: PiQueueMode) => void;
  onChangeFollowUpMode: (mode: PiQueueMode) => void;
  onCycleModel: () => void;
  onCycleThinkingLevel: () => void;
  stats: PiSessionStats | null;
  statsLoading?: boolean;
  onRefreshStats: () => void;
  commands: readonly SlashOrSkillCommand[];
  onInsertCommand: (commandText: string) => void;
  autoBackgroundAfterSecs?: number;
  thinkingDisplayMode?: ThinkingDisplayMode;
  onChangeAutoBackgroundAfterSecs?: (secs: number) => void;
  onChangeThinkingDisplayMode?: (mode: ThinkingDisplayMode) => void;
}

type CommandSourceFilter = "all" | "skill" | "prompt" | "extension" | "builtin";

const SOURCE_FILTERS: readonly { readonly id: CommandSourceFilter; readonly label: string }[] = [
  { id: "all", label: "All" },
  { id: "skill", label: "Skills" },
  { id: "prompt", label: "Prompts" },
  { id: "extension", label: "Extensions" },
  { id: "builtin", label: "Built-in" },
];

const MODE_OPTIONS: readonly { readonly value: PiQueueMode; readonly label: string }[] = [
  { value: "all", label: "All" },
  { value: "one-at-a-time", label: "One at a time" },
];

const THINKING_DISPLAY_OPTIONS: readonly { readonly value: ThinkingDisplayMode; readonly label: string }[] = [
  { value: "concise", label: "Concise" },
  { value: "verbose", label: "Verbose" },
];

const NUMBER_FORMAT = new Intl.NumberFormat();

function formatCount(value: number | null | undefined): string {
  return typeof value === "number" && Number.isFinite(value) ? NUMBER_FORMAT.format(Math.round(value)) : "—";
}

function formatCost(cost: number | undefined): string {
  if (cost === undefined || !Number.isFinite(cost)) return "—";
  if (cost === 0) return "$0.00";
  return cost < 0.01 ? `$${cost.toFixed(4)}` : `$${cost.toFixed(2)}`;
}

function computeTotalTokens(stats: PiSessionStats): number | undefined {
  const total = stats.tokens?.total;
  if (total !== undefined && Number.isFinite(total)) return total;
  const parts = [stats.tokens?.input, stats.tokens?.output, stats.tokens?.cacheRead, stats.tokens?.cacheWrite]
    .filter((v): v is number => v !== undefined && Number.isFinite(v));
  return parts.length > 0 ? parts.reduce((sum, n) => sum + n, 0) : undefined;
}

function computeContextPercent(stats: PiSessionStats, totalTokens: number | undefined): number | undefined {
  if (typeof stats.contextUsagePercent === "number" && Number.isFinite(stats.contextUsagePercent)) {
    return Math.min(100, Math.max(0, stats.contextUsagePercent));
  }
  if (totalTokens !== undefined && typeof stats.contextWindow === "number" && stats.contextWindow > 0) {
    return Math.min(100, Math.max(0, (totalTokens / stats.contextWindow) * 100));
  }
  return undefined;
}

function SwitchRow({
  labelId,
  title,
  description,
  checked,
  onToggle,
}: {
  labelId: string;
  title: string;
  description: string;
  checked: boolean;
  onToggle: (next: boolean) => void;
}) {
  return (
    <div className="ssm-setting-row">
      <div className="ssm-setting-copy">
        <span id={labelId} className="ssm-setting-title">{title}</span>
        <span className="ssm-setting-desc">{description}</span>
      </div>
      <button
        type="button"
        role="switch"
        aria-checked={checked}
        aria-labelledby={labelId}
        className={`ssm-switch ${checked ? "ssm-switch--checked" : ""}`}
        onClick={() => onToggle(!checked)}
      >
        <span className="ssm-switch-thumb" aria-hidden="true">
          {checked && <CheckIcon size={12} strokeWidth={2.5} />}
        </span>
      </button>
    </div>
  );
}

function SegmentedControl<T extends string>({
  labelId,
  title,
  description,
  value,
  options,
  onChange,
}: {
  labelId: string;
  title: string;
  description: string;
  value: T;
  options: readonly { readonly value: T; readonly label: string }[];
  onChange: (next: T) => void;
}) {
  return (
    <div className="ssm-setting-row">
      <div className="ssm-setting-copy">
        <span id={labelId} className="ssm-setting-title">{title}</span>
        <span className="ssm-setting-desc">{description}</span>
      </div>
      <div className="ssm-segmented" role="radiogroup" aria-labelledby={labelId}>
        {options.map((option) => {
          const active = value === option.value;
          return (
            <button
              key={option.value}
              type="button"
              role="radio"
              aria-checked={active}
              className={`ssm-segmented-btn ${active ? "ssm-segmented-btn--active" : ""}`}
              onClick={() => onChange(option.value)}
            >
              {active && <CheckIcon size={12} strokeWidth={2.4} />}
              {option.label}
            </button>
          );
        })}
      </div>
    </div>
  );
}

function StatTile({ label, value, sub }: { label: string; value: string; sub: string }) {
  return (
    <div className="ssm-metric-card">
      <span className="ssm-metric-label">{label}</span>
      <span className="ssm-metric-value">{value}</span>
      <span className="ssm-metric-sub">{sub}</span>
    </div>
  );
}

export function SessionSettingsModal({
  open,
  initialTab = "behavior",
  onClose,
  autoCompactionEnabled,
  autoRetryEnabled,
  steeringMode,
  followUpMode,
  onToggleAutoCompaction,
  onToggleAutoRetry,
  onChangeSteeringMode,
  onChangeFollowUpMode,
  onCycleModel,
  onCycleThinkingLevel,
  stats,
  statsLoading = false,
  onRefreshStats,
  commands,
  onInsertCommand,
  autoBackgroundAfterSecs = 120,
  thinkingDisplayMode = "concise",
  onChangeAutoBackgroundAfterSecs,
  onChangeThinkingDisplayMode,
}: SessionSettingsModalProps) {
  const [activeTab, setActiveTab] = useState<SessionSettingsTab>(initialTab);
  const [searchQuery, setSearchQuery] = useState("");
  const [sourceFilter, setSourceFilter] = useState<CommandSourceFilter>("all");

  useEffect(() => {
    if (!open) return;
    setActiveTab(initialTab);
    setSearchQuery("");
    setSourceFilter("all");
  }, [open, initialTab]);

  useEscapeKey(open, onClose);

  const directoryCommands = useMemo(
    () =>
      mergeSlashCommands(commands).map((cmd) => ({
        name: cmd.normalizedName,
        displayName: displaySlashName(cmd.name),
        description: cmd.description || undefined,
        source: cmd.source,
        location: cmd.location,
        usage: cmd.usage,
      })),
    [commands]
  );

  const sourceCounts = useMemo(() => {
    const counts: Record<CommandSourceFilter, number> = {
      all: directoryCommands.length, skill: 0, prompt: 0, extension: 0, builtin: 0,
    };
    for (const cmd of directoryCommands) {
      const norm = normalizeCommandSource(cmd.source);
      if (norm === "skill" || norm === "prompt" || norm === "extension" || norm === "builtin") counts[norm] += 1;
    }
    return counts;
  }, [directoryCommands]);

  const filteredCommands = useMemo(() => {
    const query = searchQuery.trim().toLowerCase();
    return directoryCommands.filter((cmd) => {
      if (sourceFilter !== "all" && normalizeCommandSource(cmd.source) !== sourceFilter) return false;
      if (!query) return true;
      return (
        cmd.displayName.toLowerCase().includes(query) ||
        cmd.name.toLowerCase().includes(query) ||
        (cmd.description?.toLowerCase().includes(query) ?? false) ||
        (cmd.location?.toLowerCase().includes(query) ?? false)
      );
    });
  }, [directoryCommands, searchQuery, sourceFilter]);

  if (!open) return null;

  const totalTokens = stats ? computeTotalTokens(stats) : undefined;
  const contextPercent = stats ? computeContextPercent(stats, totalTokens) : undefined;
  const totalMessages = stats
    ? stats.totalMessages ??
      (stats.userMessages !== undefined || stats.assistantMessages !== undefined
        ? (stats.userMessages ?? 0) + (stats.assistantMessages ?? 0)
        : undefined)
    : undefined;
  const progressToneClass =
    contextPercent !== undefined && contextPercent >= 90
      ? "ssm-progress-fill--danger"
      : contextPercent !== undefined && contextPercent >= 75
        ? "ssm-progress-fill--warning"
        : "";

  const tabs: readonly { id: SessionSettingsTab; label: string; icon: ReactNode; count?: number }[] = [
    { id: "behavior", label: "Behavior", icon: <SettingsIcon size={14} /> },
    { id: "stats", label: "Session Stats", icon: <CpuIcon size={14} /> },
    { id: "commands", label: "Commands & Skills", icon: <TerminalIcon size={14} />, count: directoryCommands.length },
  ];

  return (
    <div className="md3-scrim" onClick={onClose}>
      <div
        className="md3-dialog ssm-dialog"
        role="dialog"
        aria-modal="true"
        aria-labelledby="session-settings-title"
        onClick={(e) => e.stopPropagation()}
      >
        <header className="md3-dialog-header">
          <div className="vo-dialog-heading">
            <span className="vo-dialog-icon" aria-hidden="true"><SettingsIcon size={17} /></span>
            <div className="vo-dialog-header-text">
              <h2 id="session-settings-title" className="md3-dialog-title">Session Settings</h2>
              <p className="md3-dialog-subtitle">
                Configure agent behavior, inspect token usage, and browse slash commands.
              </p>
            </div>
          </div>
          <button type="button" className="md3-icon-btn" aria-label="Close session settings" onClick={onClose}>
            <CloseIcon size={16} />
          </button>
        </header>

        <nav className="ssm-tabs" role="tablist" aria-label="Session settings sections">
          {tabs.map((tab) => (
            <button
              key={tab.id}
              type="button"
              role="tab"
              id={`ssm-tab-${tab.id}`}
              aria-selected={activeTab === tab.id}
              aria-controls={`ssm-panel-${tab.id}`}
              className={`ssm-tab ${activeTab === tab.id ? "ssm-tab--active" : ""}`}
              onClick={() => setActiveTab(tab.id)}
            >
              {tab.icon}
              {tab.label}
              {tab.count !== undefined && <span className="ssm-tab-count">{tab.count}</span>}
            </button>
          ))}
        </nav>

        <div className="md3-dialog-body">
          {activeTab === "behavior" && (
            <div id="ssm-panel-behavior" role="tabpanel" aria-labelledby="ssm-tab-behavior" className="ssm-panel">
              <section className="ssm-section">
                <h3 className="ssm-section-label">Automation</h3>
                <div className="ssm-setting-list">
                  <SwitchRow
                    labelId="ssm-auto-compaction-label"
                    title="Auto-Compaction"
                    description="Automatically compact older turns when approaching the context window limit."
                    checked={autoCompactionEnabled}
                    onToggle={onToggleAutoCompaction}
                  />
                  <SwitchRow
                    labelId="ssm-auto-retry-label"
                    title="Auto-Retry"
                    description="Automatically retry transient provider or network errors with backoff."
                    checked={autoRetryEnabled}
                    onToggle={onToggleAutoRetry}
                  />
                </div>
              </section>


              <section className="ssm-section">
                <h3 className="ssm-section-label">Display &amp; Backgrounding</h3>
                <div className="ssm-setting-list">
                  <div className="ssm-setting-row">
                    <div className="ssm-setting-copy">
                      <label htmlFor="ssm-auto-bg-secs" className="ssm-setting-title">
                        Auto-background after (seconds)
                      </label>
                      <span className="ssm-setting-desc">
                        Long-running commands and subagents move to the background after this threshold and notify the main agent on completion. Set to 0 to disable.
                      </span>
                    </div>
                    <div className="ssm-number-input-wrap">
                      <input
                        id="ssm-auto-bg-secs"
                        type="number"
                        min={0}
                        step={10}
                        className="md3-input ssm-number-input"
                        value={autoBackgroundAfterSecs}
                        onChange={(e) => {
                          const parsed = Number.parseInt(e.target.value, 10);
                          onChangeAutoBackgroundAfterSecs?.(
                            Number.isFinite(parsed) && parsed >= 0 ? parsed : 0
                          );
                        }}
                      />
                      <span className="ssm-number-unit">
                        {autoBackgroundAfterSecs === 0 ? "off" : "sec"}
                      </span>
                    </div>
                  </div>
                  <SegmentedControl
                    labelId="ssm-thinking-display-label"
                    title="Thinking display mode"
                    description="Concise keeps reasoning collapsed by default; Verbose expands reasoning turns automatically. Both support manual per-turn toggle."
                    value={thinkingDisplayMode}
                    options={THINKING_DISPLAY_OPTIONS}
                    onChange={(mode) => onChangeThinkingDisplayMode?.(mode)}
                  />
                </div>
              </section>

              <section className="ssm-section">
                <h3 className="ssm-section-label">Queue Dispatch</h3>
                <div className="ssm-setting-list">
                  <SegmentedControl
                    labelId="ssm-steering-mode-label"
                    title="Steering Mode"
                    description="Deliver queued steering messages together or one at a time during an active turn."
                    value={steeringMode}
                    options={MODE_OPTIONS}
                    onChange={onChangeSteeringMode}
                  />
                  <SegmentedControl
                    labelId="ssm-followup-mode-label"
                    title="Follow-Up Mode"
                    description="Dispatch queued follow-up prompts all at once or one at a time after a turn finishes."
                    value={followUpMode}
                    options={MODE_OPTIONS}
                    onChange={onChangeFollowUpMode}
                  />
                </div>
              </section>

              <section className="ssm-section">
                <h3 className="ssm-section-label">Quick Actions</h3>
                <div className="ssm-quick-actions">
                  {[
                    { title: "Cycle Model", sub: "Switch to the next configured model", icon: <CpuIcon size={16} />, onClick: onCycleModel },
                    { title: "Cycle Thinking Level", sub: "Step through reasoning effort levels", icon: <SparklesIcon size={16} />, onClick: onCycleThinkingLevel },
                  ].map((item) => (
                    <button key={item.title} type="button" className="ssm-action-card" onClick={item.onClick}>
                      <span className="ssm-action-card-main">
                        <span className="ssm-action-icon" aria-hidden="true">{item.icon}</span>
                        <span className="ssm-action-text">
                          <span className="ssm-action-title">{item.title}</span>
                          <span className="ssm-action-sub">{item.sub}</span>
                        </span>
                      </span>
                      <ChevronRightIcon size={15} className="ssm-action-chevron" />
                    </button>
                  ))}
                </div>
              </section>
            </div>
          )}

          {activeTab === "stats" && (
            <div id="ssm-panel-stats" role="tabpanel" aria-labelledby="ssm-tab-stats" className="ssm-panel">
              <div className="ssm-stats-toolbar">
                <div className="ssm-session-id-wrap">
                  <span>Session</span>
                  <code className="vo-entry-id">{stats?.sessionId ?? "No active session"}</code>
                </div>
                <button type="button" className="md3-btn-tonal" disabled={statsLoading} onClick={onRefreshStats}>
                  <RefreshIcon size={14} className={statsLoading ? "ssm-spin" : undefined} />
                  {statsLoading ? "Refreshing..." : "Refresh"}
                </button>
              </div>

              {stats === null ? (
                <div className="vo-empty-state">
                  <span className="vo-empty-state-icon" aria-hidden="true"><CpuIcon size={18} /></span>
                  <p className="vo-empty-state-title">
                    {statsLoading ? "Loading session statistics..." : "No session statistics available"}
                  </p>
                  <p className="vo-empty-state-desc">
                    Send a message or click Refresh to load token usage, context utilization, and estimated cost for this session.
                  </p>
                </div>
              ) : (
                <>
                  <div className="ssm-context-card">
                    <div className="ssm-context-header">
                      <span className="ssm-context-title">Context Usage</span>
                      <span className="ssm-context-values">
                        <span className="ssm-context-percent">
                          {contextPercent !== undefined ? `${contextPercent.toFixed(1)}%` : "—"}
                        </span>
                        <span className="ssm-context-tokens">
                          {formatCount(totalTokens)}
                          {stats.contextWindow != null ? ` / ${formatCount(stats.contextWindow)} tokens` : " tokens"}
                        </span>
                      </span>
                    </div>
                    <div
                      className="ssm-progress-track"
                      role="progressbar"
                      aria-label="Context window usage"
                      aria-valuemin={0}
                      aria-valuemax={100}
                      aria-valuenow={contextPercent !== undefined ? Math.round(contextPercent) : 0}
                    >
                      <div className={`ssm-progress-fill ${progressToneClass}`} style={{ width: `${contextPercent ?? 0}%` }} />
                    </div>
                  </div>

                  <div className="ssm-metrics-grid">
                    <StatTile
                      label="Total Tokens"
                      value={formatCount(totalTokens)}
                      sub={stats.contextWindow != null ? `Window: ${formatCount(stats.contextWindow)}` : "Across current session"}
                    />
                    <StatTile label="Estimated Cost" value={formatCost(stats.cost)} sub="Session cumulative estimate" />
                    <StatTile
                      label="Messages"
                      value={formatCount(totalMessages)}
                      sub={`${formatCount(stats.userMessages)} user · ${formatCount(stats.assistantMessages)} assistant`}
                    />
                    <StatTile label="Tool Calls" value={formatCount(stats.toolCalls)} sub="Executed in this session" />
                  </div>

                  <div className="ssm-breakdown-card">
                    <span className="ssm-section-label">Token Breakdown</span>
                    <div className="ssm-breakdown-grid">
                      {[
                        ["Input", stats.tokens?.input],
                        ["Output", stats.tokens?.output],
                        ["Cache Read", stats.tokens?.cacheRead],
                        ["Cache Write", stats.tokens?.cacheWrite],
                      ].map(([label, val]) => (
                        <div key={label as string} className="ssm-breakdown-cell">
                          <span className="ssm-breakdown-label">{label}</span>
                          <span className="ssm-breakdown-val">{formatCount(val as number | undefined)}</span>
                        </div>
                      ))}
                    </div>
                  </div>
                </>
              )}
            </div>
          )}

          {activeTab === "commands" && (
            <div id="ssm-panel-commands" role="tabpanel" aria-labelledby="ssm-tab-commands" className="ssm-panel">
              <div className="vo-search-row">
                <div className="vo-search-wrap">
                  <span className="vo-search-icon" aria-hidden="true"><SearchIcon size={15} /></span>
                  <input
                    type="search"
                    className="md3-input vo-search-input"
                    aria-label="Search commands and skills"
                    placeholder="Search slash commands, skills, or paths..."
                    value={searchQuery}
                    onChange={(e) => setSearchQuery(e.target.value)}
                  />
                </div>
                <span className="vo-search-count">{filteredCommands.length} / {directoryCommands.length}</span>
              </div>

              <div className="ssm-filter-pills" role="group" aria-label="Filter commands by source">
                {SOURCE_FILTERS.map((filter) => {
                  const active = sourceFilter === filter.id;
                  return (
                    <button
                      key={filter.id}
                      type="button"
                      aria-pressed={active}
                      className={`ssm-filter-pill ${active ? "ssm-filter-pill--active" : ""}`}
                      onClick={() => setSourceFilter(filter.id)}
                    >
                      <span>{filter.label}</span>
                      <span className="ssm-filter-pill-count">{sourceCounts[filter.id]}</span>
                    </button>
                  );
                })}
              </div>

              {filteredCommands.length === 0 ? (
                <div className="vo-empty-state">
                  <span className="vo-empty-state-icon" aria-hidden="true"><TerminalIcon size={18} /></span>
                  <p className="vo-empty-state-title">No matching commands</p>
                  <p className="vo-empty-state-desc">
                    {directoryCommands.length === 0
                      ? "No slash commands or skills are registered for this session."
                      : "Try clearing your search query or selecting a different source filter."}
                  </p>
                </div>
              ) : (
                <div className="ssm-command-list">
                  {filteredCommands.map((cmd) => {
                    const sourceMeta = sourceBadgeMeta(cmd.source, "ssm-source-badge");
                    return (
                      <button
                        key={`${cmd.source}:${cmd.name}:${cmd.displayName}`}
                        type="button"
                        className="ssm-command-item"
                        onClick={() => { onInsertCommand(`${cmd.displayName} `); onClose(); }}
                      >
                        <div className="ssm-command-main">
                          <div className="ssm-command-top">
                            <span className="ssm-command-name">{cmd.displayName}</span>
                            <span className={`ssm-source-badge ${sourceMeta.className}`}>{sourceMeta.label}</span>
                            {cmd.usage && <span className="ssm-command-usage">{cmd.usage}</span>}
                          </div>
                          {cmd.description && <span className="ssm-command-desc">{cmd.description}</span>}
                          {cmd.location && <span className="ssm-command-location" title={cmd.location}>{cmd.location}</span>}
                        </div>
                        <span className="ssm-command-insert">Insert <ChevronRightIcon size={13} /></span>
                      </button>
                    );
                  })}
                </div>
              )}
            </div>
          )}
        </div>

        <footer className="md3-dialog-footer">
          <button type="button" className="md3-btn-text" onClick={onClose}>Close</button>
        </footer>
      </div>
    </div>
  );
}
