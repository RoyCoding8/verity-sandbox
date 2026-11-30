---- MODULE ApprovalInduction ----
EXTENDS Approval

FreshMap == [a \in Attempts |-> Fresh]

\* TLC checks each conjunct on its own projection. Other attempts keep the
\* tracked record, checkout branch, and checkout history fixed. Their writes
\* can change refs and trees, which TypeOK permits at every step.
VARIABLES tracked, checked
IndState == <<State, tracked, checked>>

IndInit ==
    /\ checked = FALSE
    /\ tracked \in Attempts
    /\ mode \in Modes
    /\ attempts \in {[FreshMap EXCEPT ![tracked] = t]: t \in AttemptShapes(tracked)}
    /\ environmentAction \in {"none", "advance", "switch", "edit"}
    /\ branch \in Branches
    /\ away \in IF branch = "target" THEN {FALSE} ELSE BOOLEAN
    /\ IndInvFor(tracked)
    /\ refs \in [Branches -> Oids]
    /\ LET head == refs[branch]
           other == IF head = "base" THEN "external" ELSE "base"
           clean == <<head, "clean">>
           affected == <<head, "affected">>
           unrelated == <<head, "unrelated">>
           offHead == <<other, "clean">>
           options == IF attempts[tracked].phase = "merge"
                      THEN {<<clean, clean>>, <<affected, clean>>, <<clean, affected>>,
                            <<offHead, clean>>, <<clean, offHead>>, <<unrelated, unrelated>>}
                      ELSE {<<clean, clean>>, <<affected, clean>>}
       IN \E pair \in options: index = pair[1] /\ disk = pair[2]
    /\ handoffs \in {[ [a \in Attempts |-> NoRecord] EXCEPT ![Slot(tracked)] = r]: r \in Records}
    /\ published = {}
    /\ event = Event("env", "initial", <<>>)
    /\ TypeOK

IndNext == ~checked /\ Next /\ checked' = TRUE /\ UNCHANGED tracked
IndCheck == TypeOK /\ IndInvFor(tracked)
====
