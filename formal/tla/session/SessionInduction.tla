---- MODULE SessionInduction ----
EXTENDS Session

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
       \E cancelled \in IF dialog = 0 THEN BOOLEAN ELSE {FALSE},
          interrupted \in (0..(pi.gen - 1)) \cup {None}:
          /\ s = [pi |-> pi, backend |-> pi, shown |-> shown, phase |-> phase,
                   run |-> run, queued |-> queued, applied |-> applied, previous |-> previous,
                   uiIdle |-> (run = "idle"), kind |-> kind, attempt |-> attempt,
                   dialog |-> dialog, answered |-> answered, recipient |-> answered,
                   cancelled |-> cancelled, interrupted |-> interrupted]
          /\ TypeOK /\ IndInv

IndNext == ~checked /\ Next /\ checked' = TRUE
====
