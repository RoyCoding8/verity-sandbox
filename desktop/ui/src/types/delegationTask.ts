import type { DelegationResult } from "./delegation";
import type { SpawnSubagentRequest, SubagentTaskItem } from "./verity";

export function appendMissingDelegations(
  current: readonly SubagentTaskItem[],
  loaded: readonly SubagentTaskItem[],
): SubagentTaskItem[] {
  const ids = new Set(current.map(task => task.taskId));
  return [...current, ...loaded.filter(task => !ids.has(task.taskId))];
}

export function delegationTask(result: DelegationResult, request?: SpawnSubagentRequest): SubagentTaskItem {
  return {
    taskId: result.task_id, goal: request?.goal ?? result.task_id, mode: result.mode,
    status: result.lifecycle === "running"
      ? "running"
      : result.lifecycle === "timed_out"
        ? "timed_out"
        : result.lifecycle === "completed" &&
            (result.mode === "audit" || result.mode === "unchecked" || result.checking === "passed")
          ? "completed"
          : "failed",
    verifier: null, worktreePath: result.worktree_path,
    writeScope: request && request.mode.kind !== "audit" ? request.mode.write_scope : [],
    budget: { toolCallsUsed: result.tool_calls, toolCallsLimit: request?.maxToolCalls ?? 0,
      wallClockSecsUsed: result.elapsed_ms / 1000, wallClockSecsLimit: request?.timeoutSecs ?? 0 },
    result,
  };
}
