import { useCallback, useEffect, useMemo, useState } from "react";
import "./md3-tokens.css";
import "./components/AppShell.css";
import {
  isTauriRuntime,
  type ExtensionUiAnswer,
} from "./api/tauri";
import { ChatTranscript, STARTER_SUGGESTIONS } from "./components/ChatTranscript";
import { Composer } from "./components/Composer";
import { DelegationReview } from "./components/DelegationReview";
import { ExtensionToastLayer } from "./components/ExtensionToastLayer";
import { ExtensionUiLayer } from "./components/ExtensionUiLayer";
import { ForkModal } from "./components/ForkModal";
import { HistoryTreeModal } from "./components/HistoryTreeModal";
import {
  AlertIcon,
  CloseIcon,
  CopyIcon,
  GitMergeIcon,
  SettingsIcon,
  ShieldCheckIcon,
  TerminalIcon,
} from "./components/Icons";
import { MergeQueueModal } from "./components/MergeQueueModal";
import { ProviderSettingsModal } from "./components/ProviderSettingsModal";
import { RunLogDrawer } from "./components/RunLogDrawer";
import { SessionSettingsModal } from "./components/SessionSettingsModal";
import { Sidebar } from "./components/Sidebar";
import { SpecReviewDrawer } from "./components/SpecReviewDrawer";
import { SubagentRail } from "./components/SubagentRail";
import { useDelegationWorkspace } from "./hooks/useDelegationWorkspace";
import { usePiWorkspace } from "./state/piStore";

export function App() {
  const workspace = usePiWorkspace();
  return <ProjectShell key={workspace.state.activeProjectId} workspace={workspace} />;
}

function ProjectShell({ workspace }: { workspace: ReturnType<typeof usePiWorkspace> }) {
  const { state, activeSession, actions } = workspace;
  const desktopRuntime = isTauriRuntime();

  const [verityPanelOpen, setVerityPanelOpen] = useState(false);
  const [mergeQueueOpen, setMergeQueueOpen] = useState(false);
  const [runLogOpen, setRunLogOpen] = useState(false);
  const [pendingComposerInsert, setPendingComposerInsert] = useState<string | null>(
    null
  );
  const [dismissedStoreError, setDismissedStoreError] = useState<string | null>(
    null
  );

  useEffect(() => {
    if (state.error === null) {
      setDismissedStoreError(null);
    }
  }, [state.error]);

  const activeProject = useMemo(
    () => state.projects.find((p) => p.id === state.activeProjectId) ?? null,
    [state.projects, state.activeProjectId]
  );
  const activeProjectPath = activeProject?.path ?? null;

  const handleOpenMergeQueueOnApprove = useCallback(() => {
    setMergeQueueOpen(true);
  }, []);

  const delegation = useDelegationWorkspace({
    desktopRuntime,
    activeProjectPath,
    generation: state.generation,
    isStreaming: state.isStreaming,
    selectedModel: state.selectedModel,
    thinkingLevel: state.thinkingLevel,
    onSpecApproved: handleOpenMergeQueueOnApprove,
  });

  const contextUsagePercent = useMemo(() => {
    const raw = state.sessionStats?.contextUsagePercent;
    if (typeof raw !== "number" || !Number.isFinite(raw)) return null;
    return Math.max(0, Math.min(100, Math.round(raw)));
  }, [state.sessionStats]);

  const extensionStatusEntries = useMemo(
    () => Object.entries(state.extensionStatus),
    [state.extensionStatus]
  );

  const effectiveEditorPrefill = pendingComposerInsert ?? state.editorPrefillText;

  const handleConsumeEditorPrefill = useCallback((): string | null => {
    if (pendingComposerInsert !== null) {
      const next = pendingComposerInsert;
      setPendingComposerInsert(null);
      return next;
    }
    return actions.consumeEditorPrefill();
  }, [pendingComposerInsert, actions.consumeEditorPrefill]);

  const handleInsertCommand = useCallback(
    (commandText: string) => {
      setPendingComposerInsert(commandText);
      actions.closeSettingsModal();
    },
    [actions.closeSettingsModal]
  );

  const handleRespondExtensionDialog = useCallback(
    (id: string, ans: ExtensionUiAnswer) => actions.respondExtensionDialog(id, ans),
    [actions.respondExtensionDialog]
  );

  function handleToggleRunLog() {
    setRunLogOpen((open) => !open);
  }

  const visibleError =
    delegation.shellError ??
    (state.error !== null && state.error !== dismissedStoreError
      ? state.error
      : null);

  function handleDismissError() {
    if (delegation.shellError !== null) {
      delegation.setShellError(null);
    } else if (state.error !== null) {
      setDismissedStoreError(state.error);
    }
  }

  const hasMessages = state.messages.length > 0;
  const isHeroEmpty = !hasMessages && state.liveTools.length === 0;
  const rightRailOpen = verityPanelOpen || runLogOpen;

  const composerElement = (variant: "hero" | "docked") => (
    state.connectionState === "disconnected" ? (
      <button type="button" onClick={actions.retryBootstrap}>Reconnect</button>
    ) : state.connectionState === "connecting" ? null : <Composer
      draft={state.draft}
      attachments={state.attachments}
      models={state.models}
      selectedModel={state.selectedModel}
      thinkingLevels={state.thinkingLevels}
      thinkingLevel={state.thinkingLevel}
      commands={state.commands}
      isStreaming={state.isStreaming}
      pendingQueueCount={state.pendingQueueCount}
      bashRunning={state.bashRunning}
      editorPrefillText={effectiveEditorPrefill}
      variant={variant}
      onDraftChange={actions.setDraft}
      onConsumeEditorPrefill={handleConsumeEditorPrefill}
      onRecallUp={actions.recallUp}
      onRecallDown={actions.recallDown}
      onAddAttachment={actions.addAttachment}
      onRemoveAttachment={actions.removeAttachment}
      onSelectModel={(p, m) => void actions.selectModel(p, m)}
      onSelectThinkingLevel={(l) => void actions.selectThinkingLevel(l)}
      onSend={() => void actions.sendPrompt()}
      onSteer={() => void actions.steerPrompt()}
      onFollowUp={() => void actions.followUpPrompt()}
      onClearQueue={() => void actions.clearQueue()}
      onAbort={() => void actions.abortTurn()}
      onAbortBash={() => void actions.abortBash()}
    />
  );

  return (
    <div
      className={
        rightRailOpen
          ? "verity-shell verity-shell--panel-open"
          : "verity-shell"
      }
    >
      <Sidebar
        projects={state.projects}
        activeProjectId={state.activeProjectId}
        sessions={state.sessions}
        activeSessionId={state.activeSessionId}
        theme={state.theme}
        isDesktop={desktopRuntime}
        onSelectProject={(path) => void actions.selectProject(path)}
        onPickAndAddProject={() => void actions.pickAndAddProject()}
        onAddProject={(path) => void actions.addProject(path)}
        onRemoveProject={(path) => void actions.removeProject(path)}
        onSelectSession={(s) => void actions.switchSession(s)}
        onCreateSession={(projectPath) => void actions.createSession(projectPath)}
        onRenameSession={(id, name) => void actions.renameSession(id, name)}
        onArchiveSession={(id, archived) => void actions.archiveSession(id, archived)}
        onDeleteSession={(id) => void actions.deleteSession(id)}
        onOpenHistoryTree={() => void actions.openHistoryTree()}
        onOpenFork={() => void actions.openForkModal()}
        onCloneSession={() => void actions.cloneCurrentSession()}
        onExportHtml={() => void actions.exportSessionHtml()}
        onOpenProviders={() => void actions.openProvidersModal()}
        onToggleTheme={actions.toggleTheme}
      />

      <main className="verity-main">
        <header className="verity-topbar">
          <div className="verity-topbar-left">
            {hasMessages && (
              <>
                <h1 className="verity-topbar-title">
                  {state.extensionTitle ?? activeSession?.name ?? "Verity"}
                </h1>
                {state.isStreaming && (
                  <span className="verity-status-pill" role="status">
                    <span className="verity-status-dot" aria-hidden="true" />
                    Running
                  </span>
                )}
              </>
            )}
            {state.isCompacting && isHeroEmpty && (
              <span className="verity-status-pill verity-status-pill--compacting" role="status">
                <span className="verity-status-dot" aria-hidden="true" />
                Compacting...
              </span>
            )}
            {extensionStatusEntries.length > 0 && (
              <div className="verity-ext-status-strip" aria-label="Extension status">
                {extensionStatusEntries.map(([key, text]) => (
                  <span
                    key={key}
                    className="verity-ext-status-pill"
                    title={`${key}: ${text}`}
                  >
                    <span className="verity-ext-status-key">{key}</span>
                    <span className="verity-ext-status-text">{text}</span>
                  </span>
                ))}
              </div>
            )}
          </div>

          <div className="verity-topbar-actions">
            {contextUsagePercent !== null && (
              <button
                type="button"
                className="verity-topbar-pill verity-topbar-pill--context"
                onClick={() => actions.openSettingsModal("stats")}
                title="View session statistics and context usage"
                aria-label={`Context usage ${contextUsagePercent}%`}
              >
                <span>{contextUsagePercent}% ctx</span>
              </button>
            )}

            <button
              type="button"
              className="verity-topbar-pill"
              disabled={state.messages.length === 0}
              onClick={() => void actions.copyFullChat()}
              title="Copy full chat as Markdown"
            >
              <CopyIcon size={15} />
              <span className="verity-topbar-btn-label">Copy chat</span>
            </button>

            <button
              type="button"
              className={
                state.settingsModalOpen
                  ? "verity-topbar-pill verity-topbar-pill--active"
                  : "verity-topbar-pill"
              }
              aria-pressed={state.settingsModalOpen}
              onClick={() => actions.openSettingsModal("behavior")}
              title="Open session settings, stats, and skills"
            >
              <SettingsIcon size={15} />
              <span className="verity-topbar-btn-label">Session &amp; Skills</span>
            </button>

            <button
              type="button"
              className={
                delegation.mergeEntries.length > 0
                  ? "verity-topbar-pill verity-topbar-pill--highlighted"
                  : "verity-topbar-pill"
              }
              onClick={() => setMergeQueueOpen(true)}
              title="Open merge queue"
            >
              <GitMergeIcon size={15} />
              <span className="verity-topbar-btn-label">Merge Queue</span>
              {delegation.mergeEntries.length > 0 && (
                <span className="verity-topbar-badge">
                  {delegation.mergeEntries.length}
                </span>
              )}
            </button>

            <button
              type="button"
              className={
                runLogOpen
                  ? "verity-topbar-pill verity-topbar-pill--icon verity-topbar-pill--active"
                  : "verity-topbar-pill verity-topbar-pill--icon"
              }
              aria-pressed={runLogOpen}
              aria-label={runLogOpen ? "Hide run log" : "Show run log"}
              onClick={handleToggleRunLog}
              title={runLogOpen ? "Hide run log" : "Show run log"}
            >
              <TerminalIcon size={15} />
            </button>

            <button
              type="button"
              className={
                verityPanelOpen
                  ? "verity-topbar-pill verity-topbar-pill--active"
                  : "verity-topbar-pill"
              }
              aria-pressed={verityPanelOpen}
              onClick={() => setVerityPanelOpen((v) => !v)}
              title={
                verityPanelOpen
                  ? "Hide verification panel"
                  : "Show verification panel"
              }
            >
              <ShieldCheckIcon size={15} />
              <span className="verity-topbar-btn-label">Verification</span>
              {delegation.pendingHandoffCount > 0 ? (
                <span className="verity-topbar-badge">
                  {delegation.pendingHandoffCount}
                </span>
              ) : (
                delegation.subagents.length > 0 && (
                  <span className="verity-topbar-dot" aria-hidden="true" />
                )
              )}
            </button>
          </div>
        </header>

        {visibleError && (
          <div className="verity-error-banner" role="alert">
            <span className="verity-error-banner-content">
              <AlertIcon size={15} className="verity-error-banner-icon" />
              <span>{visibleError}</span>
            </span>
            <button
              type="button"
              className="md3-icon-btn md3-icon-btn-sm"
              aria-label="Dismiss error"
              onClick={handleDismissError}
            >
              <CloseIcon size={14} />
            </button>
          </div>
        )}

        {state.loading ? (
          <div className="verity-loading-stage" role="status" aria-live="polite">
            <div className="verity-loading-indicator">
              <span className="verity-loading-dot" aria-hidden="true" />
              <span>Loading workspace...</span>
            </div>
          </div>
        ) : isHeroEmpty ? (
          <div className="verity-hero-stage">
            <div className="verity-hero-content">
              <h1 className="verity-hero-headline">Where should we start?</h1>

              {state.retryBanner && (
                <div className="pi-retry-banner" role="status">
                  <span className="pi-retry-banner-text">
                    <AlertIcon size={15} />
                    <span>
                      Auto-retrying request (attempt {state.retryBanner.attempt} of{" "}
                      {state.retryBanner.maxAttempts},{" "}
                      {Math.ceil(state.retryBanner.delayMs / 1000)}s backoff)...
                    </span>
                  </span>
                  <button
                    type="button"
                    className="md3-btn-outlined"
                    onClick={() => void actions.abortRetry()}
                  >
                    Abort retry
                  </button>
                </div>
              )}

              {composerElement("hero")}

              <div className="verity-hero-suggestions">
                {STARTER_SUGGESTIONS.map((item) => (
                  <button
                    key={item.id}
                    type="button"
                    className="verity-suggestion-line"
                    onClick={() => actions.setDraft(item.prompt)}
                  >
                    <span className="verity-suggestion-icon" aria-hidden="true">
                      {item.icon}
                    </span>
                    <span>{item.label}</span>
                  </button>
                ))}
              </div>
            </div>
          </div>
        ) : (
          <>
            <div className="verity-transcript-stage">
              <ChatTranscript
                sessionId={state.activeSessionId}
                messages={state.messages}
                isStreaming={state.isStreaming}
                liveTools={state.liveTools}
                retryBanner={state.retryBanner}
                onExternalLinkError={actions.notify}
                isCompacting={state.isCompacting}
                canRedoRevert={state.canRedoRevert}
                lastRevertedFiles={state.lastRevertedFiles}
                onAbortRetry={() => void actions.abortRetry()}
                onPickStarterPrompt={(prompt) => actions.setDraft(prompt)}
                onRevertTurn={(entryId, revertCode, fallbackPromptText) =>
                  void actions.revertTurn(entryId, revertCode, fallbackPromptText)
                }
                onRedoRevert={() => void actions.redoRevert()}
              />
            </div>

            {composerElement("docked")}
          </>
        )}
      </main>

      {rightRailOpen && (
        <aside
          className="verity-right-rail"
          aria-label={
            verityPanelOpen ? "Verification workspace" : "Run log"
          }
        >
          {runLogOpen && (
            <RunLogDrawer
              rawLines={delegation.rawLogLines}
              open={runLogOpen}
              onSelectTask={(taskId) => {
                delegation.setSelectedTaskId(taskId);
                setVerityPanelOpen(true);
              }}
              onClose={() => setRunLogOpen(false)}
            />
          )}
          {verityPanelOpen && (
            <>
              <SubagentRail
                tasks={delegation.subagents}
                selectedTaskId={delegation.selectedTaskId}
                onSelectTask={delegation.setSelectedTaskId}
                onSpawnSubagent={delegation.handleSpawnSubagent}
                spawning={delegation.spawning}
              />
              {delegation.manualTask?.repoPath === activeProjectPath &&
                !delegation.subagents.some((task) => task.taskId === delegation.manualTask?.taskId) && (
                <section className="vr-panel" aria-label="Active delegation">
                  <p>Task {delegation.manualTask.taskId}. Waiting for the runtime to publish its worktree and initial result.</p>
                  <button
                    type="button"
                    className="vr-btn"
                    disabled={delegation.cancellingManual}
                    onClick={() => void delegation.handleCancelManualTask()}
                  >
                    {delegation.cancellingManual ? "Cancellation requested" : "Cancel task"}
                  </button>
                </section>
              )}
              {delegation.selectedTask?.result && (
                <DelegationReview
                  key={delegation.selectedTask.taskId}
                  result={delegation.selectedTask.result}
                  onCancel={() => delegation.handleCancelTask(delegation.selectedTask!.taskId)}
                  onCleanup={(expectedCandidate) =>
                    delegation.handleCleanupTask(delegation.selectedTask!.taskId, expectedCandidate)
                  }
                />
              )}
              {!delegation.selectedTask?.result && (
                <SpecReviewDrawer
                  handoff={delegation.selectedTask?.handoff ?? null}
                  approved={
                    delegation.selectedTask
                      ? Boolean(delegation.approvedIds[delegation.selectedTask.taskId])
                      : false
                  }
                  onApprove={delegation.handleApproveSpec}
                  onReject={delegation.handleRejectSpec}
                />
              )}
            </>
          )}
        </aside>
      )}

      <HistoryTreeModal
        open={state.modal.kind === "history_tree"}
        nodes={state.modal.kind === "history_tree" ? state.modal.nodes : []}
        onForkFromNode={actions.forkAtEntry}
        onClose={actions.closeModal}
      />
      <ForkModal
        open={state.modal.kind === "fork"}
        candidates={state.modal.kind === "fork" ? state.modal.candidates : []}
        onFork={actions.forkAtEntry}
        onClose={actions.closeModal}
      />
      <ProviderSettingsModal
        open={state.modal.kind === "providers"}
        providers={state.providers}
        onSave={actions.upsertProvider}
        onDelete={actions.deleteProvider}
        onClose={actions.closeModal}
      />
      <SessionSettingsModal
        open={state.settingsModalOpen}
        initialTab={state.settingsModalTab}
        onClose={actions.closeSettingsModal}
        autoCompactionEnabled={state.autoCompactionEnabled}
        autoRetryEnabled={state.autoRetryEnabled}
        steeringMode={state.steeringMode}
        followUpMode={state.followUpMode}
        onToggleAutoCompaction={(enabled) => void actions.setAutoCompaction(enabled)}
        onToggleAutoRetry={(enabled) => void actions.setAutoRetry(enabled)}
        onChangeSteeringMode={(mode) => void actions.setSteeringMode(mode)}
        onChangeFollowUpMode={(mode) => void actions.setFollowUpMode(mode)}
        onCycleModel={() => void actions.cycleModel()}
        onCycleThinkingLevel={() => void actions.cycleThinkingLevel()}
        stats={state.sessionStats}
        onRefreshStats={() => void actions.refreshSessionStats()}
        commands={state.commands}
        onInsertCommand={handleInsertCommand}
      />
      <MergeQueueModal
        open={mergeQueueOpen}
        entries={delegation.mergeEntries}
        onTriggerMerge={delegation.handleTriggerMerge}
        onInspectSpec={(id) => {
          delegation.setSelectedTaskId(id);
          setMergeQueueOpen(false);
          setVerityPanelOpen(true);
        }}
        onClose={() => setMergeQueueOpen(false)}
      />
      <ExtensionUiLayer
        dialogs={state.extensionDialogs}
        snackbars={state.extensionSnackbars}
        widgets={state.extensionWidgets}
        onRespond={handleRespondExtensionDialog}
        onDismissSnackbar={actions.dismissSnackbar}
        onDismissWidget={actions.dismissWidget}
      />
      <ExtensionToastLayer
        toasts={state.extensionToasts}
        onDismissToast={actions.dismissToast}
      />
    </div>
  );
}
