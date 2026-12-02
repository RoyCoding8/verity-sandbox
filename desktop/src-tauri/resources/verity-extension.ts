import * as path from "node:path";
import { mkdtemp, writeFile, unlink, rmdir } from "node:fs/promises";
import { tmpdir } from "node:os";
import {
  truncateTail,
  type ExtensionAPI,
} from "@earendil-works/pi-coding-agent";
import { Type } from "typebox";

const DEFAULT_CONTEXT_WINDOW = 128000;
const DEFAULT_MAX_TOKENS = 16384;
const DEFAULT_COST = Object.freeze({
  input: 0,
  output: 0,
  cacheRead: 0,
  cacheWrite: 0,
});
const KEYLESS_FALLBACK_API_KEY = "verity-no-key";
const VERITY_TOOLS = new Set(["verity_delegate", "verity_list_results", "verity_cleanup", "verity_cancel"]);

const API_MAP: Readonly<Record<string, string>> = Object.freeze({
  "openai-completions": "openai-completions",
  openai_compatible: "openai-completions",
  custom: "openai-completions",
  "openai-responses": "openai-responses",
  "anthropic-messages": "anthropic-messages",
  anthropic: "anthropic-messages",
  "google-generative-ai": "google-generative-ai",
  google: "google-generative-ai",
});

interface RawProviderEntry {
  id?: unknown;
  name?: unknown;
  api?: unknown;
  base_url?: unknown;
  models?: unknown;
  api_key_env?: unknown;
}

function isRecord(value: unknown): value is Record<string, unknown> {
  return value !== null && typeof value === "object" && !Array.isArray(value);
}

function resolvePiApi(rawApi: unknown): string {
  if (typeof rawApi !== "string") {
    return "openai-completions";
  }
  const normalized = rawApi.trim();
  if (!normalized) {
    return "openai-completions";
  }
  return API_MAP[normalized] || normalized;
}

function buildModels(rawModels: unknown) {
  if (!Array.isArray(rawModels)) {
    return [];
  }
  const seen = new Set<string>();
  const models: Array<{
    id: string;
    name: string;
    reasoning: boolean;
    input: ("text" | "image")[];
    cost: {
      input: number;
      output: number;
      cacheRead: number;
      cacheWrite: number;
    };
    contextWindow: number;
    maxTokens: number;
  }> = [];
  for (const item of rawModels) {
    if (typeof item !== "string") {
      continue;
    }
    const id = item.trim();
    if (!id || seen.has(id)) {
      continue;
    }
    seen.add(id);
    models.push({
      id,
      name: id,
      reasoning: true,
      input: ["text", "image"],
      cost: { ...DEFAULT_COST },
      contextWindow: DEFAULT_CONTEXT_WINDOW,
      maxTokens: DEFAULT_MAX_TOKENS,
    });
  }
  return models;
}

function isLocalhostBaseUrl(baseUrl: string): boolean {
  try {
    const parsed = new URL(baseUrl);
    const host = parsed.hostname.toLowerCase();
    return (
      host === "localhost" ||
      host === "127.0.0.1" ||
      host === "::1" ||
      host === "[::1]"
    );
  } catch {
    return false;
  }
}

function resolveApiKeyConfig(
  entry: RawProviderEntry,
  baseUrl: string,
): string | undefined {
  if (typeof entry.api_key_env === "string") {
    const envName = entry.api_key_env.trim();
    if (envName) {
      return `$${envName}`;
    }
  }
  if (isLocalhostBaseUrl(baseUrl)) {
    return KEYLESS_FALLBACK_API_KEY;
  }
  return undefined;
}

function registerConfiguredProviders(pi: ExtensionAPI): void {
  if (typeof pi.registerProvider !== "function") {
    return;
  }

  const raw = process.env.VERITY_DESKTOP_PROVIDERS;
  if (typeof raw !== "string" || !raw.trim()) {
    return;
  }

  let providers: unknown;
  try {
    providers = JSON.parse(raw);
  } catch (err) {
    console.error(
      "[verity-providers] failed to parse VERITY_DESKTOP_PROVIDERS:",
      err,
    );
    return;
  }

  if (!Array.isArray(providers)) {
    return;
  }

  for (const rawEntry of providers) {
    if (!isRecord(rawEntry)) {
      continue;
    }
    const entry: RawProviderEntry = rawEntry;

    const id = typeof entry.id === "string" ? entry.id.trim() : "";
    const baseUrl =
      typeof entry.base_url === "string" ? entry.base_url.trim() : "";
    if (!id || !baseUrl) {
      continue;
    }

    const name =
      typeof entry.name === "string" && entry.name.trim()
        ? entry.name.trim()
        : id;
    const models = buildModels(entry.models);

    const config: Parameters<ExtensionAPI["registerProvider"]>[1] = {
      name,
      baseUrl,
      api: resolvePiApi(entry.api),
    };

    const apiKey = resolveApiKeyConfig(entry, baseUrl);
    if (apiKey !== undefined) {
      config.apiKey = apiKey;
    }

    if (models.length > 0) {
      config.models = models;
    }

    try {
      pi.registerProvider(id, config);
    } catch (err) {
      console.error(
        `[verity-providers] failed to register provider "${id}":`,
        err,
      );
    }
  }
}

function formatSubagentOutput(
  stdout: string,
  stderr: string,
  code: number | null | undefined,
): string {
  const parts: string[] = [];
  if (stdout.trim()) {
    parts.push(stdout.trimEnd());
  }
  if (stderr.trim()) {
    parts.push(`[stderr]\n${stderr.trimEnd()}`);
  }
  const combined =
    parts.length > 0 ? parts.join("\n\n") : "(subagent produced no output)";
  const truncated = truncateTail(combined, {
    maxLines: 200,
    maxBytes: 32 * 1024,
  });
  const body =
    typeof truncated === "string" ? truncated : truncated.content;
  if (code !== 0 && code !== null && code !== undefined) {
    return `${body}\n\n[exit code: ${code}]`;
  }
  return body;
}

const strings = () => Type.Array(Type.String());
const nonemptyStrings = () => Type.Array(Type.String({ minLength: 1 }), { minItems: 1 });
const workspace = {
  base_ref: Type.String({ minLength: 1 }),
  write_scope: nonemptyStrings(),
  forbidden: strings(),
};
const testCheck = Type.Object({
  id: Type.String({ minLength: 1 }),
  language: Type.Union([Type.Literal("javascript"), Type.Literal("typescript"), Type.Literal("python"), Type.Literal("rust")]),
  adapter: Type.Union([Type.Literal("node"), Type.Literal("vitest"), Type.Literal("pytest"), Type.Literal("unittest"), Type.Literal("cargo")]),
  project_dir: Type.String({ minLength: 1 }), targets: nonemptyStrings(), protected_paths: Type.Optional(strings()),
}, { additionalProperties: false });
const formalCheck = Type.Object({
  id: Type.String({ minLength: 1 }),
  adapter: Type.Union([Type.Literal("kani"), Type.Literal("lean"), Type.Literal("verus"), Type.Literal("tlc")]),
  project_dir: Type.String({ minLength: 1 }), targets: nonemptyStrings(),
  obligations: Type.Array(Type.Object({ name: Type.String(), statement: Type.String() }, { additionalProperties: false }), { minItems: 1 }),
  artifacts: Type.Array(Type.Object({ path: Type.String(), content: Type.String() }, { additionalProperties: false }), { minItems: 1 }),
  scope: Type.Union([Type.Literal("code"), Type.Literal("model"), Type.Literal("correspondence")]),
  assumptions: strings(), bounds: strings(), allowed_axioms: strings(),
}, { additionalProperties: false });
const modeSchema = Type.Union([
  Type.Object({ kind: Type.Literal("audit") }, { additionalProperties: false }),
  Type.Object({ kind: Type.Literal("tested"), ...workspace, acceptance: Type.String({ minLength: 1 }), checks: Type.Array(testCheck, { minItems: 1 }) }, { additionalProperties: false }),
  Type.Object({ kind: Type.Literal("formal"), ...workspace, contract: Type.Object({ identity: Type.String({ minLength: 1 }), checks: Type.Array(formalCheck, { minItems: 1 }) }, { additionalProperties: false }) }, { additionalProperties: false }),
  Type.Object({ kind: Type.Literal("unchecked"), ...workspace, exception_reason: Type.String({ minLength: 1 }) }, { additionalProperties: false }),
]);

function parseCliJson(stdout: string): unknown {
  try { return JSON.parse(stdout); }
  catch { throw new Error("Verity CLI returned malformed JSON; no verdict is available"); }
}

function registerVeritySubagentTools(pi: ExtensionAPI): void {
  if (process.env.VERITY_DISABLE_SUBAGENT_TOOLS === "1") return;
  const verityBin = process.env.VERITY_MCP_BIN?.trim();
  let suspendedTools: string[] = [];
  pi.on("session_start", async (_event, ctx) => {
    const activeTools = pi.getActiveTools();
    suspendedTools = [...new Set([...suspendedTools, ...activeTools.filter(name => VERITY_TOOLS.has(name))])];
    pi.setActiveTools(activeTools.filter(name => !VERITY_TOOLS.has(name)));
    let problem = process.env.VERITY_MCP_ERROR?.trim();
    if (!problem && !verityBin) {
      problem = "Verity CLI was not found. Rebuild the desktop app or set VERITY_MCP_BIN to the CLI's absolute path.";
    } else if (!problem && verityBin && !path.isAbsolute(verityBin)) {
      problem = `VERITY_MCP_BIN must be an absolute path: ${verityBin}`;
    } else if (!problem && verityBin) {
      try {
        const result = await pi.exec(verityBin, [], { timeout: 5_000 });
        const output = `${result.stdout}\n${result.stderr}`;
        if (result.code !== 2 || !output.includes("Verity ") || !output.includes("verity delegate ") || !output.includes("verity cleanup ") || !output.includes("verity results ")) {
          problem = `Verity CLI at ${verityBin} failed its startup check (exit ${result.code}). Rebuild the desktop app or check VERITY_MCP_BIN.`;
        }
      } catch (error) { problem = `Verity CLI at ${verityBin} could not start: ${String(error)}`; }
    }
    if (problem) {
      ctx.ui.setStatus("verity-delegation", "Verity delegation unavailable");
      ctx.ui.notify(problem, "warning");
    } else {
      pi.setActiveTools([...new Set([...pi.getActiveTools(), ...suspendedTools])]);
      suspendedTools = [];
      ctx.ui.setStatus("verity-delegation", undefined);
    }
  });
  if (!verityBin) return;

  pi.registerTool({
    name: "verity_delegate", label: "Verity Delegate",
    description: "Delegate a native audit, tested, formal, or explicitly discouraged unchecked task. The runtime creates every writable worktree and independently checks submissions. No automatic merge or fallback.",
    promptSnippet: "Delegate using audit, tested, formal, or discouraged unchecked mode with the current provider/model/thinking.",
    promptGuidelines: [
      "Audit creates no worktree and has no edit/write tools. Use it to inspect and report.",
      "Tested requires acceptance text and supported check entries. Formal requires a main-owned contract and obligations. Never supply arbitrary checker commands.",
      "Every writable mode gets an automatic worktree. Do not create one yourself. Both agents receive the exact path. Dedicated edit/write tools are bounded to that tree, including unchecked.",
      "Native shell remains cooperative. This is not an OS sandbox; no WSL, containers, bwrap, or sandbox-exec.",
      "Unchecked is discouraged. Stop and choose a checked mode unless supported checks genuinely cannot apply. Explain the exception. Failed checks never trigger unchecked fallback.",
      "Results retain candidate identity, reason, measured usage, and evidence. Passing tests do not prove complete acceptance coverage. Formal scope/assumptions/bounds limit the claim. Review is separate from strict formal merge approval.",
    ],
    parameters: Type.Object({
      task_id: Type.String({ minLength: 1 }), goal: Type.String({ minLength: 1 }),
      repo_path: Type.Optional(Type.String()), retry_of: Type.Optional(Type.String()),
      timeout_secs: Type.Integer({ minimum: 1, maximum: 86400 }), max_tool_calls: Type.Integer({ minimum: 1 }), mode: modeSchema,
    }, { additionalProperties: false }),
    async execute(_id, params, signal, onUpdate, ctx) {
      if (!ctx.model) throw new Error("Select a provider and model before delegation");
      const repo = path.resolve(ctx.cwd, params.repo_path?.trim() || ".");
      const request = {
        repo_path: repo, task_id: params.task_id, goal: params.goal, retry_of: params.retry_of,
        execution: { provider: ctx.model.provider, model: ctx.model.id, thinking: ctx.thinkingLevel ?? pi.getThinkingLevel(), timeout_secs: params.timeout_secs, max_tool_calls: params.max_tool_calls },
        mode: params.mode,
      };
      onUpdate?.({ content: [{ type: "text", text: params.mode.kind === "audit"
        ? `Auditing ${repo}; no worktree or edit/write tools.`
        : `Runtime is provisioning the ${params.mode.kind} worktree for ${params.task_id}. The exact path will be returned by the runtime.` }], details: { request } });
      const directory = await mkdtemp(path.join(tmpdir(), "verity-request-"));
      const requestFile = path.join(directory, "request.json");
      let settled = false;
      let cancellation: Promise<void> | undefined;
      let cancellationError: string | undefined;
      const cancel = () => {
        cancellation ??= (async () => {
          for (let attempt = 0; attempt < 50 && !settled; attempt++) {
            const response = await pi.exec(verityBin, ["cancel", repo, params.task_id], { cwd: repo, timeout: 5_000 });
            if (response.code === 0) return;
            if (!`${response.stdout}\n${response.stderr}`.includes("task is not active")) {
              throw new Error(formatSubagentOutput(response.stdout, response.stderr, response.code));
            }
            await new Promise(resolve => setTimeout(resolve, 100));
          }
          if (!settled) throw new Error("Cancellation could not reach the controller after task reservation retries");
        })().catch(error => {
          cancellationError = String(error);
          onUpdate?.({ content: [{ type: "text", text: `Cancellation failed: ${cancellationError}. Waiting for the controller's result.` }],
            details: { cancellationError, taskId: params.task_id } });
        });
      };
      let result: Awaited<ReturnType<ExtensionAPI["exec"]>>;
      let deadline: ReturnType<typeof setTimeout> | undefined;
      let primaryFailed = false;
      try {
        await writeFile(requestFile, JSON.stringify(request), { flag: "wx", mode: 0o600 });
        const running = pi.exec(verityBin, ["delegate", `@${requestFile}`], { cwd: repo });
        signal?.addEventListener("abort", cancel, { once: true });
        if (signal?.aborted) cancel();
        deadline = setTimeout(cancel, Math.min((params.timeout_secs + 120) * 1000, 2_147_483_647));
        result = await running;
      } catch (error) {
        primaryFailed = true;
        throw error;
      } finally {
        settled = true;
        signal?.removeEventListener("abort", cancel);
        clearTimeout(deadline);
        await cancellation;
        let unlinkError: unknown;
        try { await unlink(requestFile); }
        catch (error) {
          if ((error as NodeJS.ErrnoException)?.code !== "ENOENT") unlinkError = error;
        }
        try { await rmdir(directory); } catch {}
        if (!primaryFailed && unlinkError !== undefined) throw unlinkError;
      }
      if (result.killed) {
        return { isError: true, content: [{ type: "text", text: formatSubagentOutput(result.stdout, result.stderr, result.code) }],
          details: { exitCode: result.code, killed: result.killed, verdictAvailable: false } };
      }
      let delegated: unknown;
      try { delegated = parseCliJson(result.stdout); }
      catch (error) {
        if (result.code === 0) throw error;
        return { isError: true, content: [{ type: "text", text: formatSubagentOutput(result.stdout, result.stderr, result.code) }],
          details: { exitCode: result.code, killed: false, verdictAvailable: false } };
      }
      if (!isRecord(delegated) || delegated.schema_version !== 1 || delegated.task_id !== params.task_id ||
        delegated.mode !== params.mode.kind || typeof delegated.reason !== "string" ||
        !["completed", "failed", "cancelled", "timed_out"].includes(String(delegated.lifecycle)) ||
        !["passed", "failed", "not_checked"].includes(String(delegated.checking)) ||
        ((params.mode.kind === "tested" || params.mode.kind === "formal") && delegated.checking === "not_checked")) {
        throw new Error("Verity returned an invalid delegation identity or result");
      }
      onUpdate?.({ content: [{ type: "text", text: JSON.stringify(delegated) }], details: { result: delegated } });
      return { isError: Boolean(cancellationError) || delegated.lifecycle !== "completed" || delegated.checking === "failed",
        content: [{ type: "text", text: JSON.stringify(delegated, null, 2) }, ...(cancellationError ? [{ type: "text" as const, text: `Cancellation failed: ${cancellationError}` }] : [])],
        details: { result: delegated, ...(cancellationError ? { cancellationError } : {}) } };
    },
  });
  pi.registerTool({
    name: "verity_cancel", label: "Verity Cancel",
    description: "Request cooperative cancellation of one active task. Its controller stops native worker/checker groups and persists the result.",
    parameters: Type.Object({ repo_path: Type.Optional(Type.String()), task_id: Type.String({ minLength: 1 }) }, { additionalProperties: false }),
    async execute(_id, params, _signal, _onUpdate, ctx) {
      const repo = path.resolve(ctx.cwd, params.repo_path?.trim() || ".");
      const response = await pi.exec(verityBin, ["cancel", repo, params.task_id], { cwd: repo, timeout: 5_000 });
      if (response.code !== 0) throw new Error(formatSubagentOutput(response.stdout, response.stderr, response.code));
      return { content: [{ type: "text", text: response.stdout }], details: { cancellationRequested: true, taskId: params.task_id } };
    },
  });
  pi.registerTool({
    name: "verity_list_results", label: "Verity Results",
    description: "Load persisted results for all four delegation modes. Legacy formal handoffs remain available through desktop review.",
    parameters: Type.Object({ repo_path: Type.Optional(Type.String()) }, { additionalProperties: false }),
    async execute(_id, params, signal, _onUpdate, ctx) {
      const repo = path.resolve(ctx.cwd, params.repo_path?.trim() || ".");
      const result = await pi.exec(verityBin, ["results", repo], { cwd: repo, signal, timeout: 10_000 });
      if (result.code !== 0) throw new Error(formatSubagentOutput(result.stdout, result.stderr, result.code));
      const results = parseCliJson(result.stdout);
      if (!Array.isArray(results)) throw new Error("Verity returned invalid result listing");
      return { content: [{ type: "text", text: JSON.stringify(results, null, 2) }], details: { results } };
    },
  });
  pi.registerTool({
    name: "verity_cleanup", label: "Verity Cleanup",
    description: "Explicitly remove a retained worker worktree and matching candidate ref after review. Requires expected candidate identity. Runtime refuses active, dirty, changed, or unknown workspaces and preserves the result.",
    parameters: Type.Object({ repo_path: Type.Optional(Type.String()), task_id: Type.String(), expected_candidate: Type.String() }, { additionalProperties: false }),
    async execute(_id, params, signal, _onUpdate, ctx) {
      const repo = path.resolve(ctx.cwd, params.repo_path?.trim() || ".");
      const result = await pi.exec(verityBin, ["cleanup", repo, params.task_id, params.expected_candidate], { cwd: repo, signal, timeout: 30_000 });
      if (result.code !== 0) throw new Error(formatSubagentOutput(result.stdout, result.stderr, result.code));
      const cleanup = parseCliJson(result.stdout);
      return { content: [{ type: "text", text: JSON.stringify(cleanup, null, 2) }], details: { cleanup } };
    },
  });
}

export default function verityExtension(pi: ExtensionAPI): void {
  registerConfiguredProviders(pi);
  registerVeritySubagentTools(pi);
}
