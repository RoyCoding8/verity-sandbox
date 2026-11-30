---- MODULE Session ----
EXTENDS Naturals, Sequences

CONSTANTS MaxGeneration, MaxAttempt, Capacity
VARIABLES ui, backend, stream, request, receipt

Generations == 0..MaxGeneration
Attempts == 0..MaxAttempt
Phases == {"connected", "switching", "disconnected"}
Runs == {"idle", "running", "turnEnded", "settled"}

\* Each generation names its immutable confirmed snapshot. Different
\* generations may represent the same session ID with different snapshots.
View(gen, phase, attempt) ==
    [gen |-> gen, phase |-> phase, attempt |-> attempt, run |-> "idle",
     idle |-> TRUE, readOnly |-> phase # "connected", dialog |-> FALSE]

Valid(view) ==
    /\ (view.phase = "connected") <=> ~view.readOnly
    /\ view.phase # "switching" \/ view.attempt > 0
    /\ view.phase # "disconnected" \/ (~view.dialog /\ view.run = "idle")
    /\ view.idle <=> view.run = "idle"

Views ==
    {v \in [gen: Generations, phase: Phases, attempt: Attempts, run: Runs,
            idle: BOOLEAN, readOnly: BOOLEAN, dialog: BOOLEAN]: Valid(v)}

NoOwner == <<"none", 0>>
Owner(view) == IF view.phase = "switching" THEN <<"attempt", view.attempt>>
               ELSE <<"child", view.gen>>
Owners == {NoOwner} \cup {<<"attempt", a>>: a \in Attempts} \cup {<<"child", g>>: g \in Generations}
NoRequest == [gen |-> MaxGeneration + 1, owner |-> NoOwner]
Requests == [gen: Generations, owner: Owners] \cup {NoRequest}

Receipt(kind, tag, expected, owner, recipient) ==
    [kind |-> kind, tag |-> tag, expected |-> expected,
     owner |-> owner, recipient |-> recipient]
EmptyReceipt == Receipt("none", 0, 0, NoOwner, NoOwner)

Init ==
    /\ ui = View(0, "connected", 0)
    /\ backend = ui
    /\ stream = <<>>
    /\ request = NoRequest
    /\ receipt = EmptyReceipt

Event(kind, reason, view) == [kind |-> kind, reason |-> reason, view |-> view]
Workspace(reason, view) == Event("workspace", reason, view)
Ordinary(reason, view) == Event("ordinary", reason, view)

WorkspaceEvents(v) ==
    (IF v.phase # "switching" /\ v.attempt < MaxAttempt
     THEN {Workspace("begin", [v EXCEPT !.phase = "switching", !.attempt = @ + 1,
                                !.readOnly = TRUE, !.dialog = FALSE])}
     ELSE {}) \cup
    (IF v.phase = "switching"
     THEN {Workspace("failedAlive", [v EXCEPT !.phase = "connected",
                                    !.readOnly = FALSE, !.dialog = FALSE]),
           Workspace("failedDead", View(v.gen, "disconnected", v.attempt))} \cup
          (IF v.gen < MaxGeneration
           THEN {Workspace("confirmed", View(v.gen + 1, "connected", v.attempt))}
           ELSE {})
     ELSE {})

OrdinaryEvents(v) ==
    (IF v.phase # "disconnected" /\ ~v.dialog
     THEN {Ordinary("dialog", [v EXCEPT !.dialog = TRUE])} ELSE {}) \cup
    (IF v.dialog THEN {Ordinary("answer", [v EXCEPT !.dialog = FALSE])} ELSE {}) \cup
    (IF v.phase = "connected"
     THEN CASE v.run = "idle" -> {Ordinary("start", [v EXCEPT !.run = "running", !.idle = FALSE])}
            [] v.run = "running" -> {Ordinary("turn", [v EXCEPT !.run = "turnEnded"]),
                                    Ordinary("settle", [v EXCEPT !.run = "settled"])}
            [] v.run = "turnEnded" -> {Ordinary("settle", [v EXCEPT !.run = "settled"])}
            [] OTHER -> {Ordinary("idle", [v EXCEPT !.run = "idle", !.idle = TRUE])}
     ELSE {})

Events(v) ==
    WorkspaceEvents(v) \cup OrdinaryEvents(v) \cup
    {Event("late", "old-child", [v EXCEPT !.gen = g]): g \in 0..(v.gen - 1)}

After(v, e) ==
    IF e.kind = "workspace" \/ e.view.gen = v.gen THEN e.view ELSE v

\* The old callback and the new child's work share this sender. A queued
\* workspace snapshot therefore precedes the new child's ordinary messages.
Emit ==
    /\ Len(stream) < Capacity
    /\ \E e \in Events(backend):
       /\ e.reason \notin {"answer", "start"}
       /\ stream' = Append(stream, e)
       /\ backend' = After(backend, e)
       /\ UNCHANGED <<ui, request, receipt>>

Receive ==
    /\ Len(stream) > 0
    /\ LET e == Head(stream) IN
       /\ ui' = After(ui, e)
       /\ receipt' = IF e.kind # "workspace" /\ e.view.gen = ui.gen
                     THEN Receipt("applied", e.view.gen, ui.gen, NoOwner, NoOwner)
                     ELSE IF e.kind = "late"
                          THEN Receipt("dropped", e.view.gen, ui.gen, NoOwner, NoOwner)
                          ELSE Receipt(e.reason, e.view.gen, ui.gen, NoOwner, NoOwner)
    /\ stream' = Tail(stream)
    /\ UNCHANGED <<backend, request>>

Issue(owner) ==
    /\ request = NoRequest
    /\ IF owner = NoOwner THEN ui.phase = "connected" ELSE ui.dialog /\ owner = Owner(ui)
    /\ request' = [gen |-> ui.gen, owner |-> owner]
    /\ UNCHANGED <<ui, backend, stream, receipt>>

Execute ==
    /\ request # NoRequest
    /\ IF request.gen # backend.gen
       THEN /\ receipt' = Receipt("stale", request.gen, backend.gen, NoOwner, NoOwner)
            /\ UNCHANGED <<backend, stream>>
       ELSE IF (request.owner # NoOwner /\ backend.dialog /\ request.owner = Owner(backend))
               \/ (request.owner = NoOwner /\ backend.phase = "connected" /\ backend.run = "idle")
            THEN /\ Len(stream) < Capacity
                 /\ \E e \in OrdinaryEvents(backend):
                    /\ e.reason = IF request.owner = NoOwner THEN "start" ELSE "answer"
                    /\ backend' = After(backend, e)
                    /\ stream' = Append(stream, e)
                    /\ receipt' = Receipt("executed", request.gen, backend.gen, request.owner,
                                           IF request.owner = NoOwner THEN NoOwner ELSE Owner(backend))
            ELSE /\ receipt' = Receipt("unavailable", request.gen, backend.gen, NoOwner, NoOwner)
                 /\ UNCHANGED <<backend, stream>>
    /\ request' = NoRequest
    /\ UNCHANGED ui

Next == Emit \/ Receive \/ (\E owner \in Owners: Issue(owner)) \/ Execute

RECURSIVE Streams(_, _), Frontier(_, _)
Streams(v, n) ==
    IF n = 0 THEN {<<>>}
    ELSE {<<>>} \cup UNION
         {{<<e>> \o rest: rest \in Streams(After(v, e), n - 1)}: e \in Events(v)}

Frontier(v, queue) ==
    IF queue = <<>> THEN v ELSE Frontier(After(v, Head(queue)), Tail(queue))

TypeOK ==
    /\ ui \in Views /\ backend \in Views
    /\ request \in Requests
    /\ Len(stream) <= Capacity

NoStaleApply == receipt.kind = "applied" => receipt.tag = receipt.expected
NoStaleExecute == receipt.kind = "executed" => receipt.tag = receipt.expected
ShownIsConfirmed ==
    /\ ui.gen <= backend.gen
    /\ (ui.phase = "disconnected" => ui.readOnly)
FailedSwitchKeepsState ==
    /\ (receipt.kind = "failedAlive" => ui.phase = "connected" /\ ui.gen = receipt.expected)
    /\ (receipt.kind = "failedDead" =>
        ui.phase = "disconnected" /\ ui.readOnly /\ ui.gen = receipt.expected)
IdleMeansSettled == ui.idle => ui.run \in {"idle", "settled"}
DialogAnswerMatches == receipt.kind = "executed" => receipt.owner = receipt.recipient
DialogVisible == ui.dialog /\ Owner(ui) = Owner(backend)
NoOrphanDialog == DialogAnswerMatches /\ (backend.dialog => DialogVisible)
DialogInTransit ==
    \E index \in DOMAIN stream:
        LET event == stream[index] IN
        event.reason = "dialog" /\ Owner(event.view) = Owner(backend)
NoOrphanDialogWithDelivery ==
    DialogAnswerMatches /\ (backend.dialog => DialogVisible \/ DialogInTransit)

IndInv ==
    /\ NoStaleApply /\ NoStaleExecute /\ ShownIsConfirmed /\ FailedSwitchKeepsState
    /\ IdleMeansSettled /\ NoOrphanDialogWithDelivery
    /\ stream \in Streams(ui, Capacity)
    /\ backend = Frontier(ui, stream)
    /\ request = NoRequest \/ request.gen <= ui.gen

StaleEventDropped == receipt.kind = "dropped"
StaleRequestRefused == receipt.kind = "stale"
PromotedDialogQueued ==
    /\ Len(stream) = 2 /\ stream[1].reason = "confirmed"
    /\ stream[2].reason = "dialog" /\ stream[2].view.gen = stream[1].view.gen
DisconnectedReadOnly == receipt.kind = "failedDead" /\ ui.readOnly
AliveFailureRetained == receipt.kind = "failedAlive"
StagedAnswer == receipt.kind = "executed" /\ receipt.owner[1] = "attempt"
StagedDialogCancelled ==
    /\ Len(stream) > 0 /\ ui.dialog /\ ui.phase = "switching"
    /\ Head(stream).kind = "workspace" /\ ~backend.dialog
TurnEndedBusy == ui.run = "turnEnded" /\ ~ui.idle

NotStaleEventDropped == ~StaleEventDropped
NotStaleRequestRefused == ~StaleRequestRefused
NotPromotedDialogQueued == ~PromotedDialogQueued
NotDisconnectedReadOnly == ~DisconnectedReadOnly
NotAliveFailureRetained == ~AliveFailureRetained
NotStagedAnswer == ~StagedAnswer
NotStagedDialogCancelled == ~StagedDialogCancelled
NotTurnEndedBusy == ~TurnEndedBusy
====
