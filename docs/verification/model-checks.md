# Model and harness checks

The formal workflow installs checksum-pinned `tla2tools` 1.7.4. Commands below use `TLC_JAR` as its absolute path. Each induction wrapper runs one original `Next` step, then stops further expansion. Reachability checks establish the base case. The induction checks start from states allowed by the strengthening, including states outside the reachable set.

| Model directory | Reachability command | Induction command | Bound |
|---|---|---|---|
| `formal/tla/session` | `java -jar "$TLC_JAR" -workers 1 -config Session.cfg Session.tla` | `java -jar "$TLC_JAR" -workers 1 -config Inductive.cfg SessionInduction.tla` | Two session identities, generations 0–2, attempt IDs 1–3, one ordinary envelope, and one interrupted error |
| `formal/tla/approval` | `java -jar "$TLC_JAR" -workers 1 -config Competing.cfg Approval.tla` and `RepeatTask.cfg` | `java -jar "$TLC_JAR" -workers 1 -config Inductive.cfg ApprovalInduction.tla` | Two attempts, two branches, three evidence verdicts, six abstract OIDs, one external action, and `UseExpectedOid = TRUE` |
| `formal/tla/restore` | `java -jar "$TLC_JAR" -workers 1 -config Restore.cfg Restore.tla` | `java -jar "$TLC_JAR" -workers 1 -config Inductive.cfg RestoreInduction.tla` | Two affected file positions, one sibling, two session identities, zero or one old redo record, at most one crash, and `SkipStaleCheck = FALSE` |

## Session

- `NoStaleApply` uses the generation of the last applied envelope as a history variable. The strengthening relates the shown and backend generations and bounds queued message provenance. Switch replies and reset events install their snapshots atomically in the UI. The base model applies a replacement child's event while still displaying the previous generation.
- `ShownIsConfirmed` allows the previous confirmed workspace while the success reply or reset is in flight. `LiteralShownIsConfirmed` fails after Pi confirms and before the UI receives the snapshot. This is an ambiguity in the protocol text. The base also shows a disk session after Pi startup fails, even when no success is in flight.
- `FailedSwitchKeepsState` needs the previous workspace fixed from attempt start through failure and a matching backend/UI snapshot until confirmation. The base publishes the project and hydrates the fallback disk session despite the failed Pi startup.
- `IdleMeansSettled` needs the UI idle bit to agree with the run phase. A run starts with the UI marked busy. The model orders turn and settle within one workspace and gates new runs on observed settle. A restart installs a fresh idle run snapshot. The base makes the UI idle on `turn_end` while Pi is still running.
- `DialogBelongsToAttempt` needs every open dialog to belong to the one pending staged attempt. The response and delivery recipient carry that attempt identity. Rejection or abandonment closes the dialog. The base staged attempt can fail while its forwarded dialog remains open.

The witnesses exercise stale and future envelopes, rejection, turn end while busy, dialog answer and cancellation, reset, and an old interrupted error after reset. Session identities stand for the confirmed workspace and transcript. The transport models a single staged mutation and bounded buffering. Production serialization, delivery ordering, and cancellation need separate evidence.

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
| `prove_accept_counts_and_policy_laws` | Both process statuses, arbitrary count inputs, successful summaries with symbolic single-digit counts | Ignoring the failed status would accept a syntactically valid summary on the failed-exit branch. |
| `prove_provider_url_injection_and_scheme_laws` | Arbitrary inputs through 24 bytes, with a DNS-plus-port and an IPv6-plus-port acceptance assertion | A ten-byte URL cap would reject `https://api.example:443` and `https://[::1]:443`. |
| `prove_json_number_serialization_and_escape_laws`, `prove_json_serializer_output` | Symbolic scalar classification and sampled production serialization of escapes, scalars and array punctuation | Emitting newline for tab, altering the fraction, or changing array punctuation disagrees with the expected serialized output. |

The table identifies discriminating inputs and assertions. It records solver cover witnesses where the harness declares them. The harnesses run against production code. TLAPS and production-code refinement are outside these checks.
