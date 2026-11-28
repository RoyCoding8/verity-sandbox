import { useState } from "react";
import type { DelegationResult } from "../types/delegation";

export function DelegationReview({ result, onCleanup }: {
  result: DelegationResult; onCleanup: (expectedCandidate: string) => Promise<void>;
}) {
  const [expected, setExpected] = useState("");
  const [cleanup, setCleanup] = useState<"idle" | "pending" | "removed">(result.cleaned_up ? "removed" : "idle");
  const [error, setError] = useState<string | null>(null);
  async function remove() {
    setCleanup("pending"); setError(null);
    try { await onCleanup(expected); setCleanup("removed"); }
    catch (error) { setError(String(error)); setCleanup("idle"); }
  }
  return <section className="vr-panel" aria-label="Delegation result review">
    <div className="vr-header"><h2>{result.mode} result</h2></div>
    <div className="vr-spawn-form">
      <p>{result.lifecycle} · {result.checking === "not_checked" ? "Not checked" : result.checking}</p>
      <p>{result.reason}</p><p>{result.summary}</p>
      <dl>
        <dt>Provider / model / thinking</dt><dd>{result.provider} / {result.model} / {result.thinking ?? "off"}</dd>
        <dt>Worker path</dt><dd>{result.worktree_path ?? (result.mode === "audit" ? "No worktree (audit)" : "Not provisioned")}{result.cleaned_up ? " (cleaned up)" : ""}</dd>
        <dt>Candidate SHA</dt><dd>{result.candidate_commit ?? "No committed candidate"}</dd>
        <dt>Checked SHA</dt><dd>{result.checked_commit ?? "Not checked"}</dd>
        <dt>Request / contract digest</dt><dd>{result.request_digest}</dd>
        <dt>Measured usage</dt><dd>{result.tool_calls} tools · {result.elapsed_ms} ms</dd>
      </dl>
      {result.checks.map(check => <article key={check.id}>
        <h3>{check.id} · {check.outcome}{check.unavailable ? " · unavailable" : ""}</h3>
        <p>{check.reason}</p><p>{check.executed} executed · {check.failed} failed · {check.skipped} skipped</p>
        <p>{check.version ?? "Version unavailable"} · scope {check.scope ?? "tests"}</p>
        {[...check.assumptions, ...check.bounds, ...check.evidence].map((line, i) => <p key={i}>{line}</p>)}
      </article>)}
      <h3>Evidence and claim limits</h3>
      {[...result.evidence, ...result.claim_limits].map((line, i) => <p key={i}>{line}</p>)}
      <p>Review does not merge this candidate. Existing formal handoffs use their separate strict approval gate.</p>
      {result.worktree_path && result.candidate_commit && <>
        <label className="vr-field">Expected candidate SHA for explicit cleanup
          <input className="vr-input" value={expected} onChange={e => setExpected(e.target.value)} />
        </label>
        <button type="button" className="vr-btn" disabled={cleanup !== "idle" || expected !== result.candidate_commit}
          onClick={() => void remove()}>{cleanup === "removed" ? "Worker cleaned up" : cleanup === "pending" ? "Cleaning up…" : "Remove reviewed worker worktree"}</button>
        <p>Runtime refuses active runs, dirty worktrees, changed candidate refs, and unknown paths. The result remains available.</p>
      </>}
      {error && <p role="alert">{error}</p>}
    </div>
  </section>;
}
