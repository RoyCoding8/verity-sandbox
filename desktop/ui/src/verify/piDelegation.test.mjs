import assert from "node:assert/strict";
import { createRequire } from "node:module";
import { existsSync, realpathSync, readFileSync } from "node:fs";
import path from "node:path";
import { test } from "node:test";
import ts from "typescript";

const piCli = process.env.VERITY_PI_CLI || (process.env.PATH || "").split(path.delimiter).flatMap(dir => [
  path.join(dir, "../@earendil-works/pi-coding-agent/dist/cli.js"),
  path.join(dir, "node_modules/@earendil-works/pi-coding-agent/dist/cli.js"),
  ...(process.platform !== "win32" && existsSync(path.join(dir, "pi")) ? [realpathSync(path.join(dir, "pi"))] : []),
]).find(existsSync);
assert.ok(piCli, "Install Pi or set VERITY_PI_CLI");
const piRequire = createRequire(process.env.VERITY_PI_PACKAGE || piCli);
const { Type } = piRequire("typebox");
const { Value } = piRequire("typebox/value");
const source = readFileSync(new URL("../../../src-tauri/resources/verity-extension.ts", import.meta.url), "utf8");
const compiled = ts.transpileModule(source, { compilerOptions: { module: ts.ModuleKind.CommonJS, target: ts.ScriptTarget.ES2022 } }).outputText;
const exports = {};
new Function("exports", "require", compiled)(exports, name => {
  if (name === "node:path") return path;
  if (name === "typebox") return { Type };
  if (name === "@earendil-works/pi-coding-agent") return { truncateTail: content => ({ content }) };
  throw new Error(`Unexpected extension dependency ${name}`);
});

test("production tools use one structured CLI request and the actual Pi selection", async () => {
  const saved = { ...process.env };
  try {
    process.env.VERITY_MCP_BIN = path.resolve("fixture-verity-cli");
    delete process.env.VERITY_MCP_ERROR;
    delete process.env.VERITY_DISABLE_SUBAGENT_TOOLS;
    delete process.env.VERITY_DESKTOP_PROVIDERS;
    const tools = new Map();
    const events = new Map();
    const calls = [];
    let active = ["read", "edit", "write"];
    let code = 0;
    let stdout = "";
    const pi = {
      registerTool(tool) { tools.set(tool.name, tool); active.push(tool.name); },
      on(name, handler) { events.set(name, handler); },
      getActiveTools: () => active, setActiveTools(next) { active = next; },
      getThinkingLevel: () => "high",
      async exec(binary, args, options) {
        calls.push({ binary, args, options });
        return args.length === 0 ? { code: 2, stdout: "Verity 1\n  verity delegate <request>\n  verity results <repo>\n  verity cleanup <repo>", stderr: "" }
          : { code, stdout, stderr: "", killed: false };
      },
    };
    exports.default(pi);
    const names = ["verity_cleanup", "verity_delegate", "verity_list_results"];
    assert.deepEqual([...tools.keys()].sort(), names);
    const statuses = [];
    const ctx = { cwd: path.resolve("repo with spaces"), model: { provider: "chosen-provider", id: "selected-model" }, ui: {
      setStatus: (...args) => statuses.push(args), notify: (...args) => statuses.push(args),
    } };
    await events.get("session_start")({}, ctx);
    assert.deepEqual(active.filter(name => name.startsWith("verity_")).sort(), names);
    assert.deepEqual(active.filter(name => !name.startsWith("verity_")), ["read", "edit", "write"]);
    const delegate = tools.get("verity_delegate");
    const workspace = { base_ref: "HEAD", write_scope: ["src"], forbidden: [] };
    const modes = [
      { kind: "audit" },
      { kind: "tested", ...workspace, acceptance: "Acceptance", checks: [{ id: "node", language: "javascript", adapter: "node", project_dir: ".", targets: ["test.js"], protected_paths: ["package.json"] }] },
      { kind: "formal", ...workspace, contract: { identity: "contract", checks: [{ id: "proof", adapter: "lean", project_dir: ".", targets: ["Proof.lean"], obligations: [{ name: "proof", statement: "True" }], artifacts: [{ path: "Proof.lean", content: "proof" }], scope: "model", assumptions: [], bounds: [], allowed_axioms: [] }] } },
      { kind: "unchecked", ...workspace, exception_reason: "Unsupported checker" },
    ];
    for (const mode of modes) {
      const params = { task_id: "fixture", goal: "A goal with spaces and $()", timeout_secs: 9, max_tool_calls: 3, mode };
      assert.equal(Value.Check(delegate.parameters, params), true);
      const result = { schema_version: 1, lifecycle: "completed", checking: mode.kind === "audit" || mode.kind === "unchecked" ? "not_checked" : "passed", task_id: "fixture", mode: mode.kind, reason: "Runtime verdict", worktree_path: mode.kind === "audit" ? null : "C:/actual/worktree", candidate_commit: "b".repeat(40), evidence: ["runtime.json"] };
      stdout = JSON.stringify(result);
      const updates = [];
      const returned = await delegate.execute("id", params, undefined, update => updates.push(update), ctx);
      const call = calls.at(-1);
      assert.equal(call.args.length, 2);
      assert.equal(call.args[0], "delegate");
      const request = JSON.parse(call.args[1]);
      assert.deepEqual(request.execution, { provider: "chosen-provider", model: "selected-model", thinking: "high", timeout_secs: 9, max_tool_calls: 3 });
      assert.deepEqual(request.mode, mode);
      assert.equal(request.repo_path, ctx.cwd);
      assert.equal(request.goal, params.goal);
      assert.deepEqual(returned.details.result, result);
      assert.deepEqual(updates.at(-1).details.result, result);
    }
    const params = { task_id: "fixture", goal: "Goal", timeout_secs: 9, max_tool_calls: 3, mode: { kind: "audit" } };
    assert.equal(Value.Check(delegate.parameters, { ...params, mode: { kind: "unknown" } }), false);
    assert.equal(Value.Check(delegate.parameters, { ...params, mode: { kind: "unchecked", ...workspace, exception_reason: "" } }), false);
    assert.equal(Value.Check(delegate.parameters, { ...params, mode: { ...modes[1], checks: [{ ...modes[1].checks[0], command: "echo success" }] } }), false);
    stdout = "not JSON";
    await assert.rejects(delegate.execute("id", params, undefined, undefined, ctx), /malformed JSON/);
    stdout = JSON.stringify({ task_id: "other", mode: "audit", reason: "Fake" });
    await assert.rejects(delegate.execute("id", params, undefined, undefined, ctx), /invalid delegation identity/);
    code = 1; stdout = JSON.stringify({ schema_version: 1, task_id: "fixture", mode: "audit", lifecycle: "failed", checking: "not_checked", reason: "Runtime failure", evidence: ["worker-stderr.log"] });
    const retainedFailure = await delegate.execute("id", params, undefined, undefined, ctx);
    assert.equal(retainedFailure.isError, true);
    assert.equal(retainedFailure.details.result.reason, "Runtime failure");
    assert.deepEqual(retainedFailure.details.result.evidence, ["worker-stderr.log"]);
    code = 2; stdout = "invalid task id";
    const failure = await delegate.execute("id", params, undefined, undefined, ctx);
    assert.equal(failure.isError, true);
    assert.equal(failure.details.verdictAvailable, false);
    await assert.rejects(delegate.execute("id", params, undefined, undefined, { ...ctx, model: undefined }), /Select a provider/);
    code = 0; stdout = "[]";
    await tools.get("verity_list_results").execute("id", {}, undefined, undefined, ctx);
    assert.deepEqual(calls.at(-1).args, ["results", ctx.cwd]);
    stdout = '{"cleaned":true}';
    await tools.get("verity_cleanup").execute("id", { task_id: "fixture", expected_candidate: "b".repeat(40) }, undefined, undefined, ctx);
    assert.deepEqual(calls.at(-1).args, ["cleanup", ctx.cwd, "fixture", "b".repeat(40)]);
  } finally {
    for (const key of Object.keys(process.env)) if (!(key in saved)) delete process.env[key];
    Object.assign(process.env, saved);
  }
});
