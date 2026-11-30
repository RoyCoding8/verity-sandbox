---- MODULE CurrentSession ----
EXTENDS Naturals

\* fb1d18f project activation publishes the registry before bootstrap. On
\* spawn failure bootstrap returns a disk session as a successful reply.
\* Pi events reach the reducer without a workspace tag; turn_end clears streaming.
VARIABLES s
Init ==
    s = [pi |-> "A", backend |-> "A", shown |-> "A", phase |-> "idle",
         generation |-> 0, shownGeneration |-> 0, queued |-> 2, applied |-> 2,
         running |-> FALSE, idle |-> TRUE, restart |-> FALSE, dialog |-> FALSE]

QueueEvent ==
    /\ s.queued = 2
    /\ s' = [s EXCEPT !.queued = s.generation]

BeginProjectSwitch ==
    /\ s.phase = "idle" /\ ~s.running /\ s.generation = 0 /\ ~s.restart
    /\ s' = [s EXCEPT !.phase = "pending", !.backend = "B"]

PiConfirms ==
    /\ s.phase = "pending"
    /\ s' = [s EXCEPT !.pi = "B", !.phase = "confirmed", !.generation = 1]

PiSpawnFails ==
    /\ s.phase = "pending"
    /\ s' = [s EXCEPT !.phase = "failed", !.shown = "B"]

DeliverSwitch ==
    /\ s.phase = "confirmed"
    /\ s' = [s EXCEPT !.shown = "B", !.shownGeneration = 1, !.phase = "idle",
             !.applied = 2]

DeliverEvent ==
    /\ s.queued # 2
    /\ s' = [s EXCEPT !.applied = s.queued, !.queued = 2]

StartRun ==
    /\ s.phase = "idle" /\ ~s.running
    /\ s' = [s EXCEPT !.running = TRUE, !.idle = FALSE]

TurnEnd ==
    /\ s.running /\ ~s.idle
    /\ s' = [s EXCEPT !.idle = TRUE]

Settle ==
    /\ s.running
    /\ s' = [s EXCEPT !.running = FALSE, !.idle = TRUE]

BeginStaged ==
    /\ s.phase = "idle" /\ ~s.running
    /\ s' = [s EXCEPT !.phase = "staging"]

RejectStaged ==
    /\ s.phase = "staging" /\ s.dialog
    /\ s' = [s EXCEPT !.phase = "stageFailed"]

StagedDialog ==
    /\ s.phase = "staging" /\ ~s.dialog
    /\ s' = [s EXCEPT !.dialog = TRUE]

ReplaceSupervisor ==
    /\ s.phase = "idle" /\ ~s.restart
    /\ s' = [s EXCEPT !.pi = "B", !.restart = TRUE, !.generation = 1]

Next == BeginStaged \/ RejectStaged \/ StagedDialog \/ ReplaceSupervisor \/ QueueEvent \/ BeginProjectSwitch \/ PiConfirms \/ PiSpawnFails
        \/ DeliverSwitch \/ DeliverEvent \/ StartRun \/ TurnEnd \/ Settle

NoStaleApply == s.applied \in {2, s.shownGeneration}
ShownIsConfirmed == s.restart \/ s.shown = s.pi \/ (s.phase = "confirmed" /\ s.shown = "A")
FailedSwitchKeepsState == s.phase = "failed" => s.backend = "A" /\ s.shown = "A"
IdleMeansSettled == s.idle => ~s.running
DialogBelongsToAttempt == s.dialog => s.phase # "stageFailed"
RestartKeepsShownConfirmed == s.restart => s.shown = s.pi
====
