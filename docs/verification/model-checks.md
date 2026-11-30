# Model and harness checks

The formal workflow installs checksum-pinned `tla2tools` 1.7.4. Commands below use `TLC_JAR` as its absolute path. Each induction wrapper runs one original `Next` step, then stops further expansion. Reachability checks establish the base case. The induction checks start from states allowed by the strengthening, including states outside the reachable set.

| Model directory | Reachability command | Induction command | Bound |
|---|---|---|---|
| `formal/tla/session` | `java -jar "$TLC_JAR" -workers 1 -config Session.cfg Session.tla` | `java -jar "$TLC_JAR" -workers 1 -config Inductive.cfg SessionInduction.tla` | Two session IDs, generations 0–2, two attempts, a FIFO of capacity two, and one outstanding request |
| `formal/tla/approval` | `java -jar "$TLC_JAR" -workers 1 -config Competing.cfg Approval.tla` and `RepeatTask.cfg` | `java -jar "$TLC_JAR" -workers 1 -config Inductive.cfg ApprovalInduction.tla` | Two attempts, two branches, three evidence verdicts, six abstract OIDs, one external action, and `UseExpectedOid = TRUE` |
| `formal/tla/restore` | `java -jar "$TLC_JAR" -workers 1 -config Restore.cfg Restore.tla` | `java -jar "$TLC_JAR" -workers 1 -config Inductive.cfg RestoreInduction.tla` | Two affected file positions, one sibling, two session identities, zero or one old redo record, at most one crash, and `SkipStaleCheck = FALSE` |

## Session v3

- `NoStaleApply` records the incoming generation and the UI generation at application. The ordered queue carries a workspace event before any ordinary event from its generation. The late-callback witness reaches and drops an old event.
- `NoStaleExecute` records the requested and selected generation in one modeled backend action. The witness issues under A, then processes the request after promotion. The backend returns the stale result.
- `ShownIsConfirmed` relates the UI session and all queued snapshots to the confirmed session history indexed by generation. Disconnect retains that identity and marks the snapshot read-only.
- `FailedSwitchKeepsState` uses the generation and phase carried by the ordered failure event. A live prior child yields the previous connected snapshot. A failed replacement without a live child yields the previously confirmed snapshot in the disconnected phase.
- `IdleMeansSettled` distinguishes run start, turn end, settle and idle display. The witness reaches turn end while the UI remains busy. The model treats the current run as the run installed by the ordered stream.
- Literal `NoOrphanDialog` fails while the child is already blocked and the dialog event is in transit. `NoOrphanDialogWithDelivery` permits that interval. It checks ownership on answer and requires each blocking dialog to be visible or queued for the same child. Ending the attempt cancels its open dialog. A delivery guarantee or a cancellation path for a stalled stream is a separate liveness obligation.

The strengthening relates the backend state to the result of consuming the pending stream from the UI state. It constrains request provenance and the confirmed history. Receipt predicates record completed actions, so the induction wrapper picks a representative incoming receipt. TLC checks the actual next receipt. Pi and filesystem confirmation, the atomic supervisor selection and generation check, and the stream sender's ordering are model assumptions. The snapshot identity abstracts all transcript data.

[Current behavior traces](../../formal/tla/session/current-counterexamples.txt) cover the implementation at `fb1d18f`. [Protocol v2 traces](../../formal/tla/session/v2-counterexamples.txt) reproduce the dropped promoted-child dialog, the unfenced stale request, and the failed replacement that leaves a disconnected UI without a disconnected phase. CI checks each expected violation by name.

## Approval

`ReviewedEvidence` needs the phase-specific evidence, digest, observed ref, and created merge identity. `PreservesRefUpdates` saves the expected and actual pre-write ref for both integration paths. Disabling expected-OID CAS in `LostUpdate.cfg` exposes a counterexample. `RepeatHasNoWrite` requires both that an already-merged result has no ref write and that an accepted included candidate returns already-merged after the ancestry decision. The repeated-task config reaches that result. `StableCheckoutEffects` needs the checkout history from routing and symbolic HEAD observation. Its condition allows external checkout movement outside the guarantee.

The induction wrapper projects the universal per-attempt conjunction onto one arbitrary tracked attempt. The other attempt's steps preserve the tracked attempt record, checkout branch, and checkout-history flag. They may rewrite refs, index or disk, which the global type invariant admits. The wrapper enumerates OID choices and representative index/disk pairs for the equality and affected-file tests read by the tracked attempt. The event tuple is written by transitions and ignored by invariants and guards.

## Restore

`ApplyRequiresFreshness` needs sampled files and path-overlap status tied to preflight, the selected redo record, and its owner. `RefusalsRetainFilesAndMetadata` needs the preflight snapshots and original redo identity. `CompensationDoesNotPublishRedo` needs the parent identity and original redo through compensation. `ReportedOutcomes` needs phase-specific write progress and an already-written file prefix. `PreserveSibling` checks the sibling transition directly. The wrapper may choose a representative of the incoming event and of snapshots in phases that overwrite them before reading them. Its successors still check the actual outcome and sibling effect.

Witnesses reach old redo retention after save failure, replacement after success, retention through compensation and restart, and stale refusal after each strict path relation. Restore replay still starts with no record to match its native traces. The modeled restart is synthetic. Path comparisons use component prefixes, without platform-specific alias resolution.

## Kani

The formal workflow runs `cargo kani -p verity-formal` using Kani 0.68.0.

| Harness | Domain | Mutation exposed by the assertion |
|---|---|---|
| `prove_restore_policy_laws` | Two three-byte paths over a, b, slash and backslash | Component equality alone returns false for `/a/` vs. `a/b`. |
| `prove_accept_counts_and_policy_laws`, `prove_tlc_failed_exit_gate`, `checker_status` | Kani checks symbolic counts and both successful TLC stdout shapes on failed exit. The workspace test checks both statuses with successful TLC and full/partial Verus reports | Ignoring the failed status would accept a syntactically valid summary on the failed-exit branch. |
| `prove_provider_url_injection_and_scheme_laws` | Arbitrary inputs through 24 bytes, with a DNS-plus-port and an IPv6-plus-port acceptance assertion | A ten-byte URL cap would reject `https://api.example:443` and `https://[::1]:443`. |
| `prove_json_number_serialization_and_escape_laws`, `prove_json_string_serializer_output`, `json_serializer` | Kani checks symbolic scalar classification and exact string serialization. The workspace test calls the full serializer for escapes, scalars, and array punctuation | Emitting newline for tab, altering the fraction, or changing array punctuation disagrees with the expected serialized output. |

The table identifies discriminating inputs and assertions. It records solver cover witnesses where the harness declares them. The harnesses run against production code. TLAPS and production-code refinement are outside these checks.
