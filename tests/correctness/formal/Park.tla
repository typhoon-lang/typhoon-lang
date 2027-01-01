-------------------------------- MODULE Park --------------------------------
(* How a coroutine goes to sleep and is woken: worker_resume_coro() and        *)
(* sched_enqueue_wake() in crates/runtime/src/scheduler.c.                     *)
(*                                                                             *)
(* A coroutine tells somebody "wake me", and only then leaves its stack. The   *)
(* waker may be faster. If it queues the coroutine at once, another worker     *)
(* runs on a stack that is still in use. So a waker that finds PARKING only    *)
(* marks it RUNNABLE, and the worker queues it after it has left the stack.    *)
(*                                                                             *)
(* For a channel it asks before it leaves its stack: chan_park(). For I/O its  *)
(* worker asks for it, afterwards: ty_io_park(). That may fail, and then nobody*)
(* else will wake it.                                                          *)
EXTENDS Naturals, FiniteSets

CONSTANTS
    Workers,
    Rounds,        \* how often the coroutine sleeps before it ends
    EnqueueEarly,  \* TRUE brings the bug back: queue it although it is PARKING
    DropFailure    \* TRUE brings a bug in: a failed submit wakes nobody

VARIABLES
    state,      \* the coroutine's state, as in CoroState
    queued,     \* how many times it is on a run queue
    onStack,    \* workers that are on its stack now
    armed,      \* somebody has been asked to wake it, and has not started
    waker,      \* "none", "first" or "second": the waker's next compare-and-swap
    pc,         \* per worker: what it does next
    left,       \* sleeps still to come
    io          \* it sleeps for I/O, and that is not submitted yet

vars == <<state, queued, onStack, armed, waker, pc, left, io>>

Init ==
    /\ state = "RUNNABLE" /\ queued = 1 /\ onStack = {}
    /\ armed = FALSE /\ waker = "none"
    /\ pc = [w \in Workers |-> "look"] /\ left = Rounds /\ io = FALSE

Take(w) ==
    /\ pc[w] = "look" /\ queued > 0
    /\ queued' = queued - 1
    /\ onStack' = onStack \cup {w}
    /\ state' = "RUNNING"
    /\ pc' = [pc EXCEPT ![w] = "run"]
    /\ UNCHANGED <<armed, waker, left, io>>

End(w) ==
    /\ pc[w] = "run" /\ left = 0
    /\ state' = "DONE" /\ onStack' = onStack \ {w}
    /\ pc' = [pc EXCEPT ![w] = "look"]
    /\ UNCHANGED <<queued, armed, waker, left, io>>

MarkParking(w) ==
    /\ pc[w] = "run" /\ left > 0
    /\ left' = left - 1 /\ state' = "PARKING"
    /\ \/ pc' = [pc EXCEPT ![w] = "arm"] /\ UNCHANGED io
       \/ pc' = [pc EXCEPT ![w] = "switch"] /\ io' = TRUE
    /\ UNCHANGED <<queued, onStack, armed, waker>>

Arm(w) ==
    /\ pc[w] = "arm" /\ armed' = TRUE
    /\ pc' = [pc EXCEPT ![w] = "switch"]
    /\ UNCHANGED <<state, queued, onStack, waker, left, io>>

LeaveStack(w) ==
    /\ pc[w] = "switch" /\ onStack' = onStack \ {w}
    /\ pc' = [pc EXCEPT ![w] = "publish"]
    /\ UNCHANGED <<state, queued, armed, waker, left, io>>

Publish(w) ==
    /\ pc[w] = "publish"
    /\ IF state = "PARKING"
       THEN state' = "BLOCKED" /\ UNCHANGED queued
       ELSE /\ UNCHANGED state
            /\ queued' = IF EnqueueEarly THEN queued ELSE queued + 1
    /\ pc' = [pc EXCEPT ![w] = IF io THEN "submit" ELSE "look"]
    /\ UNCHANGED <<onStack, armed, waker, left, io>>

Submit(w) ==    \* when it fails, this worker is the waker
    /\ pc[w] = "submit" /\ io' = FALSE
    /\ armed' \in (IF DropFailure THEN {TRUE, FALSE} ELSE {TRUE})
    /\ pc' = [pc EXCEPT ![w] = "look"]
    /\ UNCHANGED <<state, queued, onStack, waker, left>>

WakeStart ==
    /\ armed /\ waker = "none"
    /\ armed' = FALSE /\ waker' = "first"
    /\ UNCHANGED <<state, queued, onStack, pc, left, io>>

WakeParking ==
    /\ waker = "first"
    /\ IF state = "PARKING"
       THEN /\ state' = "RUNNABLE" /\ waker' = "none"
            /\ queued' = IF EnqueueEarly THEN queued + 1 ELSE queued
       ELSE waker' = "second" /\ UNCHANGED <<state, queued>>
    /\ UNCHANGED <<onStack, armed, pc, left, io>>

WakeBlocked ==
    /\ waker = "second" /\ waker' = "none"
    /\ IF state = "BLOCKED"
       THEN state' = "RUNNABLE" /\ queued' = queued + 1
       ELSE UNCHANGED <<state, queued>>
    /\ UNCHANGED <<onStack, armed, pc, left, io>>

Worker(w) == Take(w) \/ End(w) \/ MarkParking(w) \/ Arm(w) \/ LeaveStack(w) \/ Publish(w) \/ Submit(w)
Waker == WakeStart \/ WakeParking \/ WakeBlocked
Next == Waker \/ \E w \in Workers : Worker(w)
Spec == Init /\ [][Next]_vars /\ WF_vars(Waker) /\ \A w \in Workers : WF_vars(Worker(w))

OneWorkerOnTheStack == Cardinality(onStack) <= 1
QueuedAtMostOnce == queued <= 1
NotQueuedWhileOnTheStack == queued > 0 => onStack = {}
Safe == OneWorkerOnTheStack /\ QueuedAtMostOnce /\ NotQueuedWhileOnTheStack

\* No wake-up is lost: the coroutine always gets to its end.
Ends == <>(state = "DONE")
=============================================================================
