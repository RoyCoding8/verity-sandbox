---- MODULE Delegation ----
\* Models runtime delegation lifecycle, active OS lock ownership, cooperative
\* cancellation, background handoff + batched wake delivery, crash recovery,
\* and idempotent cleanup (L01-L05) faithful to
\* crates/verity-core/src/background.rs and
\* crates/verity-runtime/src/delegation/{locks,storage,run}.rs.

EXTENDS Naturals

VARIABLES dir, worktree, ref, activeLock, cleanupLock, result, cleanedUp,
          cancelRequested, cleanupCrashed, runState, wakeQueued, wakeCount,
          wasBackgrounded

vars == <<dir, worktree, ref, activeLock, cleanupLock, result, cleanedUp,
          cancelRequested, cleanupCrashed, runState, wakeQueued, wakeCount,
          wasBackgrounded>>

DirStates == {"None", "Partial", "Committed"}
ResourceStates == {"None", "Present", "Removed"}
ActiveLockStates == {"Free", "Held", "StaleCrash"}
CleanupLockStates == {"Free", "Held"}
ResultStates == {"None", "Completed", "Failed", "Cancelled", "TimedOut"}
RunStates == {"Foreground", "Backgrounded", "CompletedPendingWake", "Notified"}

Init ==
    /\ dir = "None"
    /\ worktree = "None"
    /\ ref = "None"
    /\ activeLock = "Free"
    /\ cleanupLock = "Free"
    /\ result = "None"
    /\ cleanedUp = FALSE
    /\ cancelRequested = FALSE
    /\ cleanupCrashed = FALSE
    /\ runState = "Foreground"
    /\ wakeQueued = FALSE
    /\ wakeCount = 0
    /\ wasBackgrounded = FALSE

\* storage::reserve_task_directory: creates a fresh task directory or reclaims
\* a Partial crashed directory under cleanup.lock after verifying that no
\* active controller holds the OS lock and no result.json has been committed.
ReserveTaskDir ==
    /\ dir \in {"None", "Partial"}
    /\ activeLock # "Held"
    /\ cleanupLock = "Free"
    /\ result = "None"
    /\ dir' = "Partial"
    /\ worktree' = "None"
    /\ ref' = "None"
    /\ activeLock' = "Free"
    /\ cancelRequested' = FALSE
    /\ runState' = "Foreground"
    /\ wakeQueued' = FALSE
    /\ wakeCount' = 0
    /\ wasBackgrounded' = FALSE
    /\ UNCHANGED <<cleanupLock, result, cleanedUp, cleanupCrashed>>

\* locks::ActiveTask::acquire_new: publishes the locked active marker and holds
\* the OS flock for the running delegation controller.
StartController ==
    /\ dir = "Partial"
    /\ activeLock = "Free"
    /\ cleanupLock = "Free"
    /\ result = "None"
    /\ activeLock' = "Held"
    /\ UNCHANGED <<dir, worktree, ref, cleanupLock, result, cleanedUp,
                   cancelRequested, cleanupCrashed, runState, wakeQueued,
                   wakeCount, wasBackgrounded>>

\* run::execute: creates the worker worktree and pins the candidate Git ref
\* while holding the active controller lock.
CreateWorktreeAndRef ==
    /\ dir = "Partial"
    /\ activeLock = "Held"
    /\ worktree = "None"
    /\ ref = "None"
    /\ result = "None"
    /\ worktree' = "Present"
    /\ ref' = "Present"
    /\ UNCHANGED <<dir, activeLock, cleanupLock, result, cleanedUp,
                   cancelRequested, cleanupCrashed, runState, wakeQueued,
                   wakeCount, wasBackgrounded>>

\* background::transition_to_background: one-way foreground-to-background handoff
\* while the controller is actively running and before a result is committed.
BackgroundTask ==
    /\ activeLock = "Held"
    /\ result = "None"
    /\ runState = "Foreground"
    /\ runState' = "Backgrounded"
    /\ wasBackgrounded' = TRUE
    /\ UNCHANGED <<dir, worktree, ref, activeLock, cleanupLock, result,
                   cleanedUp, cancelRequested, cleanupCrashed, wakeQueued,
                   wakeCount>>

\* storage::cancel: writes cancel-requested while the controller is active.
RequestCancel ==
    /\ activeLock = "Held"
    /\ ~cancelRequested
    /\ cancelRequested' = TRUE
    /\ UNCHANGED <<dir, worktree, ref, activeLock, cleanupLock, result,
                   cleanedUp, cleanupCrashed, runState, wakeQueued, wakeCount,
                   wasBackgrounded>>

\* run::delegate_with_options + locks::ActiveTask::drop: atomically commits
\* result.json (honoring cooperative cancel-requested) and drops the active lock.
\* Foreground tasks notify inline; backgrounded tasks enqueue a completion wake.
FinishController ==
    /\ dir = "Partial"
    /\ activeLock = "Held"
    /\ result = "None"
    /\ dir' = "Committed"
    /\ activeLock' = "Free"
    /\ result' \in IF cancelRequested THEN {"Cancelled"} ELSE {"Completed", "Failed", "TimedOut"}
    /\ runState' = IF runState = "Backgrounded" THEN "CompletedPendingWake" ELSE "Notified"
    /\ wakeQueued' = (runState = "Backgrounded")
    /\ wakeCount' = IF runState = "Backgrounded" THEN wakeCount ELSE wakeCount + 1
    /\ UNCHANGED <<worktree, ref, cleanupLock, cleanedUp, cancelRequested,
                   cleanupCrashed, wasBackgrounded>>

\* background::WakeQueue::drain_batch: delivers a queued completion wake to the
\* parent exactly once and transitions the task to Notified.
DrainWakeBatch ==
    /\ runState = "CompletedPendingWake"
    /\ wakeQueued = TRUE
    /\ runState' = "Notified"
    /\ wakeQueued' = FALSE
    /\ wakeCount' = wakeCount + 1
    /\ UNCHANGED <<dir, worktree, ref, activeLock, cleanupLock, result,
                   cleanedUp, cancelRequested, cleanupCrashed, wasBackgrounded>>

\* Abrupt controller crash: OS releases the flock while leaving the stale
\* active marker file and any partial directory, worktree, or ref on disk.
ControllerCrash ==
    /\ activeLock = "Held"
    /\ activeLock' = "StaleCrash"
    /\ UNCHANGED <<dir, worktree, ref, cleanupLock, result, cleanedUp,
                   cancelRequested, cleanupCrashed, runState, wakeQueued,
                   wakeCount, wasBackgrounded>>

\* storage::cleanup (entry): acquires cleanup.lock, confirms controller_active
\* is false and result.json exists and is not yet cleaned_up.
CleanupAcquire ==
    /\ dir = "Committed"
    /\ result # "None"
    /\ activeLock # "Held"
    /\ cleanupLock = "Free"
    /\ ~cleanedUp
    /\ (worktree # "None" \/ ref # "None")
    /\ cleanupLock' = "Held"
    /\ UNCHANGED <<dir, worktree, ref, activeLock, result, cleanedUp,
                   cancelRequested, cleanupCrashed, runState, wakeQueued,
                   wakeCount, wasBackgrounded>>

\* storage::cleanup: removes the worker worktree if still present.
CleanupRemoveWorktree ==
    /\ cleanupLock = "Held"
    /\ activeLock # "Held"
    /\ worktree = "Present"
    /\ worktree' = "Removed"
    /\ UNCHANGED <<dir, ref, activeLock, cleanupLock, result, cleanedUp,
                   cancelRequested, cleanupCrashed, runState, wakeQueued,
                   wakeCount, wasBackgrounded>>

\* storage::cleanup: deletes the candidate Git ref after worktree removal
\* (or on retry when the worktree was already removed before a crash).
CleanupDeleteRef ==
    /\ cleanupLock = "Held"
    /\ activeLock # "Held"
    /\ worktree # "Present"
    /\ ref = "Present"
    /\ ref' = "Removed"
    /\ UNCHANGED <<dir, worktree, activeLock, cleanupLock, result, cleanedUp,
                   cancelRequested, cleanupCrashed, runState, wakeQueued,
                   wakeCount, wasBackgrounded>>

\* storage::cleanup (exit): atomically marks cleaned_up = true, removes any
\* stale active marker, and releases cleanup.lock.
CleanupMarkDone ==
    /\ cleanupLock = "Held"
    /\ activeLock # "Held"
    /\ worktree # "Present"
    /\ ref # "Present"
    /\ cleanedUp' = TRUE
    /\ cleanupLock' = "Free"
    /\ activeLock' = "Free"
    /\ UNCHANGED <<dir, worktree, ref, result, cancelRequested, cleanupCrashed,
                   runState, wakeQueued, wakeCount, wasBackgrounded>>

\* Abrupt cleanup crash: OS releases cleanup.lock before cleanedUp = TRUE.
\* Records cleanupCrashed when the crash occurs after worktree removal and
\* before candidate ref deletion.
CleanupCrash ==
    /\ cleanupLock = "Held"
    /\ ~cleanedUp
    /\ cleanupLock' = "Free"
    /\ cleanupCrashed' = (cleanupCrashed \/ (worktree = "Removed" /\ ref = "Present"))
    /\ UNCHANGED <<dir, worktree, ref, activeLock, result, cleanedUp,
                   cancelRequested, runState, wakeQueued, wakeCount,
                   wasBackgrounded>>

Next ==
    \/ ReserveTaskDir
    \/ StartController
    \/ CreateWorktreeAndRef
    \/ BackgroundTask
    \/ RequestCancel
    \/ FinishController
    \/ DrainWakeBatch
    \/ ControllerCrash
    \/ CleanupAcquire
    \/ CleanupRemoveWorktree
    \/ CleanupDeleteRef
    \/ CleanupMarkDone
    \/ CleanupCrash

Spec == Init /\ [][Next]_vars

TypeOK ==
    /\ dir \in DirStates
    /\ worktree \in ResourceStates
    /\ ref \in ResourceStates
    /\ activeLock \in ActiveLockStates
    /\ cleanupLock \in CleanupLockStates
    /\ result \in ResultStates
    /\ cleanedUp \in BOOLEAN
    /\ cancelRequested \in BOOLEAN
    /\ cleanupCrashed \in BOOLEAN
    /\ runState \in RunStates
    /\ wakeQueued \in BOOLEAN
    /\ wakeCount \in 0..2
    /\ wasBackgrounded \in BOOLEAN

\* L01/L02: Cleanup never acquires or removes worktree/ref while activeLock is Held.
NoCleanupWhileActive ==
    activeLock = "Held" =>
        /\ cleanupLock = "Free"
        /\ worktree # "Removed"
        /\ ref # "Removed"
        /\ ~cleanedUp

\* L03: Once marked cleanedUp, neither the worker worktree nor candidate ref remains Present.
CleanedUpImpliesGone ==
    cleanedUp => (worktree # "Present" /\ ref # "Present")

\* L04: Once a task result is committed, ReserveTaskDir cannot reclaim or overwrite it.
NoReuseOfCommittedTask ==
    result # "None" => (dir = "Committed" /\ activeLock # "Held")

\* L05: At-most-once completion notification to the parent across foreground and background paths.
AtMostOnceNotification ==
    wakeCount <= 1

\* L05: No lost completion — every committed result is either pending in the wake queue
\* (with 0 notifications so far) or already notified exactly once.
NoLostCompletion ==
    result # "None" =>
        \/ (runState = "CompletedPendingWake" /\ wakeQueued /\ wakeCount = 0)
        \/ (runState = "Notified" /\ ~wakeQueued /\ wakeCount = 1)

ResultImmutable ==
    [][result # "None" => result' = result]_vars

\* Reachability witnesses (expected to be violated via check-witnesses.sh):
\* 1. After a mid-cleanup crash (worktree removed, ref still present), a subsequent
\*    cleanup retry completes idempotently with cleanedUp = TRUE.
NotIdempotentCleanupAfterCrash ==
    ~(cleanupCrashed /\ cleanedUp)

\* 2. A backgrounded task can complete, enqueue a wake, and deliver that wake once.
NotBackgroundedWakeDelivered ==
    ~(wasBackgrounded /\ result # "None" /\ runState = "Notified" /\ wakeCount = 1)

====
