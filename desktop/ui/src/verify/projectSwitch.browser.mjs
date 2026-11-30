import { emit } from "@tauri-apps/api/event";
import { clearMocks, mockIPC } from "@tauri-apps/api/mocks";
import { act, createElement } from "react";
import { createRoot } from "react-dom/client";
import { App } from "../App";

globalThis.IS_REACT_ACT_ENVIRONMENT = true;

const projects = ["alpha", "beta"].map(id => ({ id, name: id, path: "/repo/" + id }));
const [alpha, beta] = projects;
const selectedModel = { provider: "fixture", modelId: "model", label: "Fixture model" };
const mergeTask = "shared-task";
const digest = project => (project === alpha ? "a" : "b").repeat(64);
const commit = project => (project === alpha ? "c" : "d").repeat(40);
const mergeResponse = project => ({ status: "merged", commit: commit(project), already_merged: false, conflicts: [] });
const rejection = "Alpha operation failed";

function handoff(project, taskId = mergeTask) {
  return {
    task_id: taskId, base_commit: "e".repeat(40), candidate_commit: commit(project),
    verifier: "kani", changed_paths: ["src/lib.rs"], extracted_spec: "Verified change",
    back_translation: null, hygiene_clean: true, hygiene_violations: [],
    verdict: { status: "pass", reason: "Checks passed", checks_passed: 1, probes_satisfied: 1 },
    spec_digest: digest(project),
  };
}

function auditResult(project, taskId) {
  return {
    schema_version: 1, task_id: taskId, mode: "audit", lifecycle: "completed", checking: "not_checked",
    reason: project.name + " audit result", provider: selectedModel.provider, model: selectedModel.modelId,
    thinking: "high", worktree_path: null, base_commit: null, candidate_commit: null, checked_commit: null,
    request_digest: digest(project), checks: [], evidence: [], summary: "Audit finished",
    elapsed_ms: 1, tool_calls: 0, cleaned_up: false, claim_limits: [],
  };
}

function expect(actual, expected) {
  if (JSON.stringify(actual) !== JSON.stringify(expected)) {
    throw new Error("Expected " + JSON.stringify(expected) + "\nReceived " + JSON.stringify(actual));
  }
}

function button(name) {
  return [...document.querySelectorAll("button")].find(element =>
    (element.getAttribute("aria-label") ?? element.textContent.trim()) === name);
}

function element(selector) {
  const found = document.querySelector(selector);
  if (!found) throw new Error("Missing element " + selector);
  return found;
}

async function click(target) {
  if (!target || target.disabled) throw new Error("Cannot click " + (target?.textContent ?? "missing target"));
  await act(async () => target.click());
}

async function selectProject(project) {
  if (button("Show projects and chats")) await click(button("Show projects and chats"));
  const selector = '[role="button"][title="' + project.path + '"]';
  await click(element(selector));
  if (button("Show projects and chats")) await click(button("Show projects and chats"));
  expect(element(selector).getAttribute("aria-current"), "true");
}

async function withApp(run, commands = {}) {
  const pending = Object.fromEntries(projects.map(project => [project.path, {
    spawn: Promise.withResolvers(),
    merge: Promise.withResolvers(),
  }]));
  const requests = [];
  let generation = 0;
  const sessions = projects.flatMap(project => ["Main chat", "Other chat"].map((name, index) => {
    const id = project.id + "-" + index;
    return { id, name, projectId: project.id, path: project.path + "/" + id,
      messageCount: 0, updatedAt: "2026-01-01T00:00:00Z" };
  }));
  async function connect(project, sessionId = project.id + "-0") {
    const data = {
      projects, activeProjectId: project.id, sessions, activeSessionId: sessionId,
      messages: [], models: [selectedModel], selectedModel, thinkingLevels: ["high"],
      thinkingLevel: "high", commands: [], providers: [],
    };
    await emit("pi:event", {
      kind: "workspace", generation: String(++generation),
      payload: { phase: "connected", data, streaming: false },
    });
  }

  mockIPC((command, args) => {
    if (command in commands) return commands[command](args);
    switch (command) {
      case "pi_bootstrap": return connect(alpha);
      case "pi_switch_project": return connect(projects.find(project => project.path === args.path));
      case "pi_switch_session": return connect(projects.find(project => project.id === args.projectId), args.sessionId);
      case "list_handoffs": return [handoff(projects.find(project => project.path === args.repoPath))];
      case "list_run_log":
      case "list_delegation_results": return [];
      case "delegate_subagent":
        requests.push({ path: args.input.repo_path, taskId: args.input.task_id });
        return pending[args.input.repo_path].spawn.promise;
      case "approve_and_merge_handoff":
        requests.push({ path: args.repoPath, taskId: args.taskId, digest: args.approvedDigest });
        return pending[args.repoPath].merge.promise;
      default: throw new Error("Unexpected Tauri command " + command);
    }
  }, { shouldMockEvents: true });

  const root = createRoot(element("#app"));
  try {
    await act(async () => root.render(createElement(App)));
    await run(pending, requests);
  } finally {
    await act(async () => root.unmount());
    clearMocks();
  }
}

async function showVerification() {
  const show = document.querySelector('button[title="Show verification panel"]');
  if (show) await click(show);
}

function fill(input, value) {
  const setter = Object.getOwnPropertyDescriptor(Object.getPrototypeOf(input), "value").set;
  setter.call(input, value);
  input.dispatchEvent(new Event("input", { bubbles: true }));
}

async function prepareSpawn(taskId) {
  await showVerification();
  if (button("Spawn")) await click(button("Spawn"));
  await click(button("audit"));
  await act(async () => {
    fill(element('input[placeholder="unique-task-id"]'), taskId);
    fill(element("form textarea"), "Inspect " + taskId);
  });
}

function spawnInProgress() {
  return element('[aria-label="Verification workspace"] form button[type=submit]').disabled;
}

function activeDelegation() {
  return document.querySelector('[aria-label="Active delegation"]')?.textContent ?? "";
}

async function settle(operation, response, error) {
  await act(async () => {
    if (error) operation.reject(new Error(error));
    else operation.resolve(response);
  });
}

async function spawnAcrossProjects(reject) {
  await withApp(async (pending, requests) => {
    await prepareSpawn("alpha-audit");
    await click(button("Run Audit"));
    expect(activeDelegation().includes("alpha-audit"), true);
    await selectProject(beta);
    await prepareSpawn("beta-audit");

    const couldStartBeta = !spawnInProgress();
    if (couldStartBeta) await click(button("Run Audit"));
    await settle(pending[alpha.path].spawn, auditResult(alpha, "alpha-audit"), reject ? rejection : null);
    await click(button("Show run log"));
    const log = element('[aria-label="Run log drawer"]');
    expect({
      betaCouldStart: couldStartBeta,
      betaStillPending: spawnInProgress() && activeDelegation().includes("beta-audit"),
      betaStillCancellable: button("Cancel task")?.disabled === false,
      alphaResultVisible: document.body.textContent.includes("alpha audit result"),
      alphaReceiptVisible: log.textContent.includes("alpha-audit"),
      alphaErrorVisible: document.body.textContent.includes(rejection),
    }, {
      betaCouldStart: true, betaStillPending: true, betaStillCancellable: true,
      alphaResultVisible: false, alphaReceiptVisible: false, alphaErrorVisible: false,
    });

    expect(requests, [{ path: alpha.path, taskId: "alpha-audit" }, { path: beta.path, taskId: "beta-audit" }]);
    await settle(pending[beta.path].spawn, auditResult(beta, "beta-audit"), false);
    expect({
      betaStillPending: spawnInProgress(),
      betaResultVisible: document.body.textContent.includes("beta audit result"),
      betaReceiptVisible: log.textContent.includes("beta-audit"),
    }, { betaStillPending: false, betaResultVisible: true, betaReceiptVisible: true });
  });
}

async function spawnAfterReturn() {
  await withApp(async (pending) => {
    await prepareSpawn("alpha-audit");
    await click(button("Run Audit"));
    await selectProject(beta);
    await selectProject(alpha);
    await settle(pending[alpha.path].spawn, auditResult(alpha, "alpha-audit"), false);
    await showVerification();
    await click(button("Show run log"));
    expect({
      oldDelegationShown: document.body.textContent.includes("Inspect alpha-audit"),
      oldReceiptShown: element('[aria-label="Run log drawer"]').textContent.includes("alpha-audit"),
    }, { oldDelegationShown: false, oldReceiptShown: false });
  });
}

async function startMerge() {
  await showVerification();
  await click(button("Approve Spec for Merge"));
  await click(button("CAS Merge"));
  expect(button("Merging...")?.disabled, true);
}

async function mergeAcrossProjects(reject) {
  await withApp(async (pending, requests) => {
    await startMerge();
    await click(button("Close merge queue"));
    await selectProject(beta);
    await startMerge();
    expect(requests, projects.map(project => ({ path: project.path, taskId: mergeTask, digest: digest(project) })));

    await settle(pending[alpha.path].merge, mergeResponse(alpha), reject ? rejection : null);
    const dialog = element('[role="dialog"]');
    expect({
      betaStillMerging: button("Merging...")?.disabled === true,
      alphaCommitVisible: dialog.textContent.includes(commit(alpha).slice(0, 12)),
      alphaErrorVisible: dialog.textContent.includes(rejection),
    }, { betaStillMerging: true, alphaCommitVisible: false, alphaErrorVisible: false });

    const betaError = "Beta merge failed";
    await settle(pending[beta.path].merge, mergeResponse(beta), reject ? null : betaError);
    if (reject) {
      expect(dialog.textContent.includes(commit(beta).slice(0, 12)), true);
    } else {
      expect({ betaErrorVisible: dialog.textContent.includes(betaError), canRetry: button("CAS Merge")?.disabled === false },
        { betaErrorVisible: true, canRetry: true });
    }
    await click(button("Close merge queue"));
    await click(button("Show run log"));
    const receipts = element('[aria-label="Run log drawer"]').textContent;
    expect({
      alphaReceiptVisible: receipts.includes(commit(alpha).slice(0, 12)),
      betaReceiptVisible: receipts.includes(commit(beta).slice(0, 12)),
    }, { alphaReceiptVisible: false, betaReceiptVisible: reject });
  });
}

async function lateHandoff() {
  const initialHandoffs = Promise.withResolvers();
  let results = [];
  await withApp(async () => {
    results = [auditResult(alpha, mergeTask)];
    await act(async () => emit("pi:event", {
      kind: "pi", generation: "1", payload: { type: "agent_settled" },
    }));
    await showVerification();
    await click(element('button[aria-pressed] [title="' + mergeTask + '"]').closest("button"));
    expect(document.body.textContent.includes("alpha audit result"), true);
    await act(async () => initialHandoffs.resolve([handoff(alpha), handoff(alpha, "older-handoff")]));
    expect({
      completedResultVisible: document.body.textContent.includes("alpha audit result"),
      olderHandoffVisible: document.body.textContent.includes("Write task older-handoff"),
      staleHandoffVisible: document.body.textContent.includes("Write task shared-task"),
    }, { completedResultVisible: true, olderHandoffVisible: true, staleHandoffVisible: false });
  }, {
    list_handoffs: () => initialHandoffs.promise,
    list_delegation_results: () => results,
  });
}

async function historyAcrossWorkspaces(switchWorkspace) {
  const requests = [];
  const tree = preview => [{
    id: "message", parentId: null, role: "user", preview,
    timestamp: "2026-01-01T00:00:00Z", depth: 0, isActiveBranch: true,
  }];
  await withApp(async () => {
    await click(button("Open history tree"));
    await click(button("Open history tree"));
    await switchWorkspace();
    expect(requests.map(request => request.generation), ["1", "1"]);

    const stalePreview = "Previous chat history";
    await settle(requests[0], tree(stalePreview), false);
    await settle(requests[1], null, rejection);
    expect({
      staleTree: document.body.textContent.includes(stalePreview),
      staleError: document.body.textContent.includes(rejection),
    }, { staleTree: false, staleError: false });

    const currentError = "Current history request failed";
    await click(button("Open history tree"));
    await settle(requests[2], null, currentError);
    expect(document.body.textContent.includes(currentError), true);
    const currentPreview = "Current chat history";
    await click(button("Open history tree"));
    await settle(requests[3], tree(currentPreview), false);
    expect(element('[role="dialog"]').textContent.includes(currentPreview), true);
    expect(requests.map(request => request.generation), ["1", "1", "2", "2"]);
  }, {
    pi_get_tree: ({ expectedGeneration }) => {
      const request = Promise.withResolvers();
      requests.push({ ...request, generation: expectedGeneration });
      return request.promise;
    },
  });
}

async function selectOtherChat() {
  await click(button("Show projects and chats"));
  const otherChat = [...document.querySelectorAll('[role="listitem"]')]
    .find(row => row.textContent.includes("Other chat"));
  await click(otherChat);
  expect(otherChat.getAttribute("aria-current"), "page");
}

async function latePollAfterCleanup() {
  const initial = {
    ...auditResult(alpha, mergeTask), mode: "unchecked",
    worktree_path: alpha.path + "/.verity/worktrees/" + mergeTask,
    base_commit: "e".repeat(40), candidate_commit: commit(alpha), summary: "Worker finished",
  };
  const confirmed = { ...initial, cleaned_up: true };
  const cleanup = Promise.withResolvers();
  const poll = Promise.withResolvers();
  const cleanupRequests = [];
  const polling = () => act(async () => emit("pi:event", {
    kind: "pi", generation: "1", payload: { type: "agent_settled" },
  }));
  let results = [initial];
  await withApp(async () => {
    await showVerification();
    const review = () => element('[aria-label="Delegation result review"]').textContent;
    expect(review().includes("(cleaned up)"), false);
    const input = element('[aria-label="Delegation result review"] input');
    await act(async () => fill(input, initial.candidate_commit));
    results = poll.promise;
    await polling();
    await click(button("Remove reviewed worker worktree"));
    expect(cleanupRequests, [{ repoPath: alpha.path, taskId: mergeTask, expectedCandidate: commit(alpha) }]);
    await settle(cleanup, confirmed, false);
    expect(review().includes("(cleaned up)"), true);

    await settle(poll, [initial, auditResult(alpha, "other-result")], false);
    expect({
      receiptVisible: review().includes("(cleaned up)"),
      cleanupDisabled: button("Worker cleaned up")?.disabled === true,
      otherResultVisible: document.body.textContent.includes("other-result"),
    }, { receiptVisible: true, cleanupDisabled: true, otherResultVisible: true });

    results = [{ ...confirmed, summary: "Receipt from the next poll" }];
    await polling();
    expect(review().includes("Receipt from the next poll"), true);
  }, {
    list_handoffs: () => [],
    list_delegation_results: () => results,
    cleanup_delegation: args => {
      cleanupRequests.push(args);
      return cleanup.promise;
    },
  });
}

const cases = [
  ["stale spawn success leaves the active project's delegation busy and cancellable", () => spawnAcrossProjects(false)],
  ["stale spawn rejection leaves the active project's delegation busy and shows no stale error", () => spawnAcrossProjects(true)],
  ["stale spawn success after leaving and returning does not restore the previous view's result", spawnAfterReturn],
  ["stale merge success leaves the active project's same-ID merge pending", () => mergeAcrossProjects(false)],
  ["stale merge rejection leaves the active project's same-ID merge pending", () => mergeAcrossProjects(true)],
  ["delayed initial handoffs keep the newer, polled delegation result visible", lateHandoff],
  ["history replies stay in their project", () => historyAcrossWorkspaces(() => selectProject(beta))],
  ["history replies stay in their session", () => historyAcrossWorkspaces(selectOtherChat)],
  ["a late poll preserves confirmed cleanup and accepts other and later results", latePollAfterCleanup],
];

async function main() {
  const results = [];
  for (const [name, run] of cases) {
    try {
      await run();
      results.push({ name });
    } catch (error) {
      results.push({ name, error: error instanceof Error ? error.stack ?? error.message : String(error) });
    }
  }
  return results;
}

globalThis.__verityTestResults = main();
