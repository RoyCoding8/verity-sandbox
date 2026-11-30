---- MODULE Session ----
EXTENDS Naturals

CONSTANT MaxGeneration
VARIABLE s

Generations == 0..MaxGeneration
None == MaxGeneration + 1
Sessions == {"A", "B"}
Phases == {"ready", "pending", "confirmed", "failed"}
SwitchKinds == {"switch", "restart"}
Attempts == 0..(MaxGeneration + 1)
Runs == {"idle", "running", "turnEnded", "settled"}
Workspaces == [gen: Generations, id: Sessions]
Envelopes == [gen: Generations, kind: {"event", "reply"}]
Empty == [gen |-> None, kind |-> "empty"]

TypeOK ==
    s \in [pi: Workspaces, backend: Workspaces, shown: Workspaces,
           phase: Phases, run: Runs, queued: Envelopes \cup {Empty},
           applied: Generations \cup {None}, previous: Workspaces,
           uiIdle: BOOLEAN, kind: SwitchKinds, attempt: Attempts,
           dialog: Attempts, answered: Attempts, recipient: Attempts]

Init ==
    LET first == [gen |-> 0, id |-> "A"] IN
    s = [pi |-> first, backend |-> first, shown |-> first, phase |-> "ready",
         run |-> "idle", queued |-> Empty, applied |-> None, previous |-> first, uiIdle |-> TRUE, kind |-> "switch",
         attempt |-> 0, dialog |-> 0, answered |-> 0, recipient |-> 0]

Begin(kind) ==
    /\ s.phase = "ready" /\ (kind = "restart" \/ s.uiIdle)
    /\ s.backend.gen < MaxGeneration /\ s.attempt < MaxGeneration + 1
    /\ s' = [s EXCEPT !.phase = "pending", !.previous = s.shown,
             !.kind = kind, !.attempt = @ + 1]

Confirm(id) ==
    /\ s.phase = "pending" /\ s.dialog = 0
    /\ LET confirmed == [gen |-> s.backend.gen + 1, id |-> id] IN
       s' = [s EXCEPT !.pi = confirmed, !.backend = confirmed, !.phase = "confirmed"]

Reject ==
    /\ s.phase = "pending"
    /\ s' = [s EXCEPT !.phase = "failed", !.dialog = 0]

Install(kind) ==
    /\ s.phase = "confirmed" /\ s.kind = kind
    /\ s' = [s EXCEPT !.shown = s.backend, !.phase = "ready", !.applied = s.backend.gen,
             !.run = "idle", !.uiIdle = TRUE]

DeliverFailure ==
    /\ s.phase = "failed"
    /\ s' = [s EXCEPT !.phase = "ready", !.applied = s.backend.gen]

OpenDialog ==
    /\ s.phase = "pending" /\ s.kind = "switch" /\ s.dialog = 0
    /\ s' = [s EXCEPT !.dialog = s.attempt]

AnswerDialog(attempt) ==
    /\ attempt # 0 /\ s.dialog = attempt /\ s.attempt = attempt
    /\ s.phase = "pending"
    /\ s' = [s EXCEPT !.dialog = 0, !.answered = attempt, !.recipient = s.attempt]

Produce(kind) ==
    /\ s.queued = Empty
    /\ s' = [s EXCEPT !.queued = [gen |-> s.backend.gen, kind |-> kind]]

Deliver ==
    /\ s.queued # Empty
    /\ s' = [s EXCEPT !.queued = Empty,
             !.applied = IF s.queued.gen = s.shown.gen THEN s.queued.gen ELSE s.applied]

\* Run start is gated on UI readiness. Turn and settle notifications from
\* one run are ordered, and a new run cannot start before the UI sees settle.
RunStep(from, to) ==
    /\ s.phase = "ready" /\ s.run = from
    /\ s' = [s EXCEPT !.run = to, !.uiIdle = (to = "idle")]

Next ==
    \/ (\E kind \in SwitchKinds: Begin(kind) \/ Install(kind))
    \/ (\E id \in Sessions: Confirm(id)) \/ Reject \/ DeliverFailure
    \/ OpenDialog \/ (\E attempt \in Attempts: AnswerDialog(attempt))
    \/ (\E kind \in {"event", "reply"}: Produce(kind)) \/ Deliver
    \/ RunStep("idle", "running") \/ RunStep("running", "turnEnded")
    \/ (\E active \in {"running", "turnEnded"}: RunStep(active, "settled"))
    \/ RunStep("settled", "idle")

NoStaleApply == s.applied \in {None, s.shown.gen}
ShownIsConfirmed ==
    s.shown = s.pi \/
        (s.phase = "confirmed" /\ s.shown = s.previous /\ s.applied # s.pi.gen)
LiteralShownIsConfirmed == s.shown = s.pi
FailedSwitchKeepsState == s.phase = "failed" => s.backend = s.previous /\ s.shown = s.previous
UiIdle == s.uiIdle
PiSettled == s.run \in {"idle", "settled"}
IdleMeansSettled == UiIdle => PiSettled

DialogBelongsToAttempt ==
    /\ s.answered = s.recipient
    /\ (s.dialog # 0 => s.phase = "pending" /\ s.kind = "switch" /\ s.dialog = s.attempt)

IndInv ==
    /\ DialogBelongsToAttempt
    /\ (s.uiIdle <=> s.run = "idle")
    /\ (s.phase # "ready" => s.attempt # 0)
    /\ NoStaleApply /\ ShownIsConfirmed /\ FailedSwitchKeepsState /\ IdleMeansSettled
    /\ s.backend = s.pi
    /\ s.phase # "ready" => s.previous = s.shown /\ (s.kind = "switch" => s.run = "idle")
    /\ IF s.phase = "confirmed"
       THEN s.backend.gen = s.shown.gen + 1
       ELSE s.backend = s.shown
    /\ s.phase = "pending" => s.backend.gen < MaxGeneration
    /\ s.previous.gen <= s.shown.gen
    /\ s.queued = Empty \/ s.queued.gen <= s.backend.gen

VARIABLE checked
IndInit ==
    /\ checked = FALSE
    /\ \E shown \in Workspaces, phase \in Phases, kind \in SwitchKinds:
       \E pi \in IF phase = "confirmed"
                 THEN {w \in Workspaces: w.gen = shown.gen + 1} ELSE {shown}:
       \E previous \in IF phase = "ready" THEN {w \in Workspaces: w.gen <= shown.gen} ELSE {shown}:
       \E run \in IF phase # "ready" /\ kind = "switch" THEN {"idle"} ELSE Runs:
       \E attempt \in IF phase = "ready" THEN Attempts ELSE Attempts \ {0}:
       \E queued \in {e \in Envelopes: e.gen <= pi.gen} \cup {Empty},
          applied \in {None, shown.gen}, answered \in Attempts:
       \E dialog \in IF phase = "pending" /\ kind = "switch" THEN {0, attempt} ELSE {0}:
          /\ s = [pi |-> pi, backend |-> pi, shown |-> shown, phase |-> phase,
                   run |-> run, queued |-> queued, applied |-> applied, previous |-> previous,
                   uiIdle |-> (run = "idle"), kind |-> kind, attempt |-> attempt,
                   dialog |-> dialog, answered |-> answered, recipient |-> answered]
          /\ TypeOK /\ IndInv

IndNext == ~checked /\ Next /\ checked'

DropOldEvent == s.queued.kind = "event" /\ s.queued.gen < s.shown.gen
DropOldReply == s.queued.kind = "reply" /\ s.queued.gen < s.shown.gen
DropFutureEvent == s.queued.kind = "event" /\ s.queued.gen > s.shown.gen
FailedSwitch == s.phase = "failed"
TurnEndedBusy == s.run = "turnEnded" /\ ~UiIdle
DialogAnswered == s.answered # 0
DialogCancelled == s.phase = "failed" /\ s.kind = "switch" /\ s.dialog = 0
ResetQueued == s.phase = "confirmed" /\ s.kind = "restart"
OldErrorAfterReset == s.phase = "ready" /\ s.kind = "restart" /\ DropOldReply
NotDropOldEvent == ~DropOldEvent
NotDropOldReply == ~DropOldReply
NotDropFutureEvent == ~DropFutureEvent
NotFailedSwitch == ~FailedSwitch
NotTurnEndedBusy == ~TurnEndedBusy
NotDialogAnswered == ~DialogAnswered
NotDialogCancelled == ~DialogCancelled
NotResetQueued == ~ResetQueued
NotOldErrorAfterReset == ~OldErrorAfterReset

====

