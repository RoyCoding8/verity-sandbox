---- MODULE SessionInduction ----
EXTENDS Session

VARIABLE checked

IndInit ==
    /\ checked = FALSE
    /\ ui \in Views
    /\ stream \in Streams(ui, Capacity)
    /\ backend = Frontier(ui, stream)
    /\ confirmed \in [Generations -> Sessions]
    /\ request \in {r \in Requests: r = NoRequest \/ r.gen <= ui.gen}
    \* Every receipt predicate is history-only. Updates check actual receipts.
    /\ receipt = EmptyReceipt
    /\ TypeOK /\ IndInv

IndNext == ~checked /\ Next /\ checked' = TRUE
====
