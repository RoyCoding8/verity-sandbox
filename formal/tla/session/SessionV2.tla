---- MODULE SessionV2 ----
VARIABLE s

Init ==
    s = [backend |-> "A", shown |-> "A", live |-> TRUE, phase |-> "ready",
         pending |-> FALSE, blocked |-> FALSE, visible |-> FALSE, ran |-> "none"]

IssueFromA ==
    /\ s.shown = "A" /\ ~s.pending
    /\ s' = [s EXCEPT !.pending = TRUE]

PromoteB ==
    /\ s.backend = "A" /\ s.live /\ s.phase = "ready"
    /\ s' = [s EXCEPT !.backend = "B", !.phase = "replyPending"]

DeliverSwitchReply ==
    /\ s.phase = "replyPending"
    /\ s' = [s EXCEPT !.shown = "B", !.phase = "ready"]

PromotedChildDialog ==
    /\ s.backend = "B" /\ s.live /\ ~s.blocked
    /\ s' = [s EXCEPT !.blocked = TRUE, !.visible = (s.shown = "B")]

RunWithoutFence ==
    /\ s.pending /\ s.live
    /\ s' = [s EXCEPT !.pending = FALSE, !.ran = s.backend]

ReplacementFails ==
    /\ s.phase = "ready" /\ s.live
    /\ s' = [s EXCEPT !.live = FALSE, !.phase = "failed"]

Next == IssueFromA \/ PromoteB \/ DeliverSwitchReply \/ PromotedChildDialog
        \/ RunWithoutFence \/ ReplacementFails

NoOrphanDialog == s.blocked => s.visible
NoStaleExecute == s.ran # "B"
ShownIsConfirmed == s.live
====
