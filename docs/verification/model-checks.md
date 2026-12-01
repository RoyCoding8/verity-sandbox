# Model and harness checks

The formal workflow installs checksum-pinned `tla2tools` 1.7.4. Commands below use `TLC_JAR` as its absolute path. Each induction wrapper runs one original `Next` step, then stops further expansion. Reachability checks establish the base case. The induction checks start from states allowed by the strengthening, including states outside the reachable set.

| Model directory | Reachability command | Induction command | Bound |
|---|---|---|---|
| `formal/tla/session` | `java -jar "$TLC_JAR" -workers 1 -config Session.cfg Session.tla` | `java -jar "$TLC_JAR" -workers 1 -config Inductive.cfg SessionInduction.tla` | Two session IDs, generations 0–2, two attempts, a FIFO of capacity two, and one outstanding request |
| `formal/tla/approval` | `java -jar "$TLC_JAR" -workers 1 -config Competing.cfg Approval.tla` and `RepeatTask.cfg` | `java -jar "$TLC_JAR" -workers 1 -config Inductive.cfg ApprovalInduction.tla` | Two attempts, two branches, three evidence verdicts, six abstract OIDs, one external action, and `UseExpectedOid = TRUE` |
| `formal/tla/restore` | `java -jar "$TLC_JAR" -workers 1 -config Restore.cfg Restore.tla` | `java -jar "$TLC_JAR" -workers 1 -config Inductive.cfg RestoreInduction.tla` | Two affected file positions, one sibling, two session identities, zero or one old redo record, at most one crash, and `SkipStaleCheck = FALSE` |
| `formal/tla/restore` journal | `java -jar "$TLC_JAR" -workers 1 -config RestoreJournal.cfg RestoreJournal.tla` | No separate induction check | Two affected file positions, one sibling, repeated crashes during recovery, edits while stopped, and journal corruption |

## Session v3

- `NoStaleApply` records the incoming generation and the UI generation at application. The ordered queue carries a workspace event before any ordinary event from its generation. The late-callback witness reaches and drops an old event.
- `NoStaleExecute` records the requested and selected generation in one modeled backend action. The witness issues under A, then processes the request after promotion. The backend returns the stale result.
- `ShownIsConfirmed` relates the UI session and all queued snapshots to the confirmed session history indexed by generation. Disconnect (either from a failed switch without a live prior child or a connected-state `exited` child crash) retains that identity, clears active run and dialog state, and marks the snapshot read-only.
- `FailedSwitchKeepsState` uses the generation and phase carried by the ordered failure event. A live prior child yields the previous connected snapshot. A failed replacement without a live child yields the previously confirmed snapshot in the disconnected phase.
- `IdleMeansSettled` distinguishes run start, turn end, settle and idle display. The witness reaches turn end while the UI remains busy. The model treats the current run as the run installed by the ordered stream.
- Literal `NoOrphanDialog` fails while the child is already blocked and the dialog event is in transit. `NoOrphanDialogWithDelivery` permits that interval. It checks ownership on answer and requires each blocking dialog to be visible or queued for the same owner.

`SessionLiveness.tla` can start watching any emitted blocking dialog. `DialogEventuallyVisibleOrCancelled` requires the watched event to reach the UI under its owner or a workspace transition to cancel the dialog. The watcher follows the event's FIFO position, even if the backend clears its blocking flag after an answer. Each watch is optional, so TLC checks the obligation for every possible choice of dialog. The `NotBlockingDialogQueued` witness reaches a watched event while the backend is blocked and its dialog is invisible.

`DialogLiveness.cfg` uses session IDs A and B, generations 0 through 2, attempt IDs 1 and 2, a FIFO of capacity two, and one outstanding request. It assumes weak fairness of `Receive \/ EndAttempt` while the FIFO is nonempty. If the FIFO stays nonempty, one of these actions must eventually run. `Receive` consumes the FIFO head. `EndAttempt` emits a confirmation or either failure outcome when the backend is switching and the FIFO has room. An empty FIFO allows a visible dialog to wait indefinitely for an answer. CI checks the same property under `Spec`, which allows the FIFO to stall indefinitely, and requires a TLC temporal violation.

The model contains no clock. In production, a workspace RPC deadline shuts down an unresponsive transport and attempt cleanup sends cancellation to outstanding routed dialogs. The UI's optional `timeoutMs` countdown starts when a dialog becomes active.

The strengthening relates the backend state to the result of consuming the pending stream from the UI state. It constrains request provenance and the confirmed history. Receipt predicates record completed actions, so the induction wrapper picks a representative incoming receipt. TLC checks the actual next receipt. Pi and filesystem confirmation, the atomic supervisor selection and generation check, and the stream sender's ordering are model assumptions. The snapshot identity abstracts all transcript data.

## Approval

`ReviewedEvidence` needs the phase-specific evidence, digest, observed ref, and created merge identity. `PreservesRefUpdates` saves the expected and actual pre-write ref for both integration paths. Disabling expected-OID CAS in `LostUpdate.cfg` exposes a counterexample. `RepeatHasNoWrite` requires both that an already-merged result has no ref write and that an accepted included candidate returns already-merged after the ancestry decision. The repeated-task config reaches that result. `StableCheckoutEffects` needs the checkout history from routing and symbolic HEAD observation. Its condition allows external checkout movement outside the guarantee.

`Competing.cfg` and `RepeatTask.cfg` check `TypeOK`, `IndInv`, and all four safety invariants across all reachable two-attempt states (establishing the induction base case and full two-attempt reachability). `ApprovalInduction.tla` is a bounded single-attempt projection: it fixes the non-tracked attempt to `Fresh`, enumerates representative `refs`, `index`/`disk`, and `handoffs` choices read by the tracked attempt, and verifies one `Next` step preserves `TypeOK` and `IndInvFor(tracked)`. It does not enumerate arbitrary unreachable two-attempt combinations; the two-attempt interaction relies on `Competing.cfg` and `RepeatTask.cfg` plus the argument that the other attempt leaves the tracked attempt record, checkout branch, and checkout-history flag unchanged while modifying only `refs`, `index`, or `disk` within `TypeOK`.

## Restore

`ApplyRequiresFreshness` needs sampled files and path-overlap status tied to preflight, the selected redo record, and its owner. `RefusalsRetainFilesAndMetadata` needs the preflight snapshots and original redo identity. `CompensationDoesNotPublishRedo` needs the parent identity and original redo through compensation. `ReportedOutcomes` needs phase-specific write progress and an already-written file prefix. `PreserveSibling` checks the sibling transition directly. The wrapper may choose a representative of the incoming event and of snapshots in phases that overwrite them before reading them. Its successors still check the actual outcome and sibling effect.

Witnesses reach old redo retention after save failure, replacement after success, retention through compensation and restart, and stale refusal after each strict path relation. Restore replay starts with no record to match its native traces. The earlier metadata restart traces remain synthetic. Path comparisons use component prefixes, without platform-specific alias resolution.

`RestoreJournal.tla` checks interruption during file application separately from the Pi and redo metadata protocol. The journal records a completed prefix and at most one prepared atomic mutation. Reopening can continue from either side of that mutation, including after another recovery crash. Changed affected files or a corrupt journal refuse recovery; unrelated sibling edits remain untouched. `ReadyComplete`, `PiAccessSafe`, and `RunningMatchesJournal` check accepted states, and `PreserveEdits` checks that recovery retains edits made while stopped. This model assumes atomic filesystem mutations and journal replacement. It does not establish power-loss durability, concurrent-writer safety, or production-code refinement.

The fast `tla-restore` CI job runs `RestoreJournal.tla` directly with `RestoreJournal.cfg`, and `python3 formal/tla/restore/check_traces.py "$TLC_JAR"` additionally runs the journal model and replays eleven native traces, including three actual child-process exits before successful reopening through the desktop Pi startup entry point, prompt, Bash, and refused startup. Negative replay rejects mixed and refused startup access. Native tests additionally cover project switching, capture-error refusal before prompt dispatch, both sides of each restore and redo mutation, directory transitions, changed files and symlink ancestors, corrupt journals, ignored siblings, and untouched mtimes.

Ignore-input recovery and Windows read-only replacement and deletion with ignored hard links have native boundary tests; the model does not prove those operations. Versioned ignore witnesses freeze preflight settings, named-entry observations, and external rule dependencies. The journal's authenticated identities account for its own directory and link changes. Tests cover nested creation and pruning, Windows Unicode aliases, Linux `..` reachability, file/directory and symlink transitions, and refusal after external input edits. An original external referent remains guarded after its managed link is replaced. A referent introduced solely by a newly restored symlink is an output of the plan, rather than a preflight input whose bytes are frozen.

Recovery refuses missing, legacy, or unknown ignore-witness versions and preserves their journal bytes. It also refuses staging marked as potentially owned by an interrupted Git subprocess. Automatic completion is not promised for these cases. Windows junctions were tested; native Windows file symlinks and case-sensitive NTFS directories were unavailable in the local environment. Symlink transitions were tested on Linux.

## Kani

The formal workflow runs `cargo kani -p verity-formal` using Kani 0.68.0.

| Harness | Domain | Mutation exposed by the assertion |
|---|---|---|
| `prove_restore_policy_laws` | Two three-byte paths over a, b, slash and backslash | Component equality alone returns false for `/a/` vs. `a/b`. |
| `prove_accept_counts_and_policy_laws` | Kani checks symbolic counts (`executed`, `failed`, `skipped`, `success`) for `accept_counts_core`. `verity_core::check_policy::tests` covers failed-exit TLC and full/partial Verus reports | Ignoring the failed status would accept a syntactically valid summary on the failed-exit branch. |
| `prove_provider_url_injection_and_scheme_laws`, `prove_sign_in_with_full_authorities` | Arbitrary inputs through 17 bytes and a symbolic leading port byte on full DNS and IPv6 authorities | A ten-byte URL cap would reject `https://api.example:443` and `https://[::1]:443`. |
| `prove_json_number_serialization_and_escape_laws` | Kani checks exact symbolic scalar classification (`classify_json_number`, `classify_json_escape`). `verity_core::json::tests` calls the full serializer for escapes, scalars (`-0.0`, `12.5`, non-finite), and array punctuation | Emitting newline for tab, altering the fraction, or changing array punctuation disagrees with the expected serialized output. |

The table identifies discriminating inputs and assertions. It records solver cover witnesses where the harness declares them. The harnesses run against production code. TLAPS and production-code refinement are outside these checks.
