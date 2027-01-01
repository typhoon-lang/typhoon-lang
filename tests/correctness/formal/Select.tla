------------------------------- MODULE Select -------------------------------
(* Waiting on several channels: ty_chan_select(), select_park() and            *)
(* chan_wake_watchers() in crates/runtime/src/scheduler.c, with the            *)
(* ty_chan_try_recv() that the compiler puts after them. What happens with a   *)
(* channel's lock held is one step. Two tasks may select on the same channels, *)
(* so what one saw can be gone when it takes it.                               *)
EXTENDS Naturals, FiniteSets

CONSTANTS
    Selects, Channels,
    Each,           \* values sent to each channel before it is closed
    NoSecondLook,   \* TRUE brings a bug in: a task parks without looking again
    NoFlag          \* TRUE brings a bug in: each channel wakes the task

VARIABLES
    n,          \* per channel: values in it or with a sender that waits
    sent, closed,
    left,       \* per task: the channels it has not seen closed
    todo,       \* per task: the channels that its loop still has to visit
    watching,   \* per task: the channels that know it
    ready,      \* per task: it saw something while it added itself
    woken, queued,  \* the flag in struct Select; how often it was put on a run queue
    got,        \* per task: number of values
    pc          \* "look", "take", "add", "decide", "parked", "remove", "end"

vars == <<n, sent, closed, left, todo, watching, ready, woken, queued, got, pc>>
Ready(c) == n[c] > 0 \/ closed[c]

Init ==
    /\ n = [c \in Channels |-> 0] /\ sent = n /\ closed = [c \in Channels |-> FALSE]
    /\ left = [s \in Selects |-> Channels] /\ todo = left
    /\ watching = [s \in Selects |-> {}] /\ ready = [s \in Selects |-> FALSE]
    /\ woken = ready /\ queued = [s \in Selects |-> 0] /\ got = queued
    /\ pc = [s \in Selects |-> "look"]

WakeWatchers(c) ==
    LET wake == {s \in Selects : c \in watching[s] /\ (NoFlag \/ ~woken[s])}
    IN  /\ woken' = [s \in Selects |-> woken[s] \/ s \in wake]
        /\ queued' = [s \in Selects |-> queued[s] + IF s \in wake THEN 1 ELSE 0]

Send(c) ==
    /\ sent[c] < Each /\ sent' = [sent EXCEPT ![c] = @ + 1] /\ n' = [n EXCEPT ![c] = @ + 1]
    /\ WakeWatchers(c) /\ UNCHANGED <<closed, left, todo, watching, ready, got, pc>>

Close(c) ==
    /\ sent[c] = Each /\ ~closed[c] /\ closed' = [closed EXCEPT ![c] = TRUE]
    /\ WakeWatchers(c) /\ UNCHANGED <<n, sent, left, todo, watching, ready, got, pc>>

Goto(s, label, channels) == pc' = [pc EXCEPT ![s] = label] /\ todo' = [todo EXCEPT ![s] = channels]

Look(s) ==
    /\ pc[s] = "look"
    /\ IF todo[s] = {}
       THEN Goto(s, "add", left[s]) /\ woken' = [woken EXCEPT ![s] = FALSE] /\ ready' = [ready EXCEPT ![s] = FALSE]
       ELSE /\ \E c \in todo[s] : IF Ready(c) THEN Goto(s, "take", {c}) ELSE Goto(s, "look", todo[s] \ {c})
            /\ UNCHANGED <<woken, ready>>
    /\ UNCHANGED <<n, sent, closed, left, watching, queued, got>>

Take(s) ==
    /\ pc[s] = "take"
    /\ \E c \in todo[s] :
        LET gone == n[c] = 0 /\ closed[c]
            rest == IF gone THEN left[s] \ {c} ELSE left[s]
        IN  /\ n' = [n EXCEPT ![c] = IF @ > 0 THEN @ - 1 ELSE 0]
            /\ got' = [got EXCEPT ![s] = IF n[c] > 0 THEN @ + 1 ELSE @]
            /\ left' = [left EXCEPT ![s] = rest]
            /\ Goto(s, IF rest = {} THEN "end" ELSE "look", rest)
    /\ UNCHANGED <<sent, closed, watching, ready, woken, queued>>

Add(s) ==
    /\ pc[s] = "add"
    /\ IF todo[s] = {}
       THEN Goto(s, "decide", {}) /\ UNCHANGED <<watching, ready>>
       ELSE \E c \in todo[s] :
            /\ watching' = [watching EXCEPT ![s] = @ \cup {c}]
            /\ ready' = [ready EXCEPT ![s] = @ \/ (Ready(c) /\ ~NoSecondLook)]
            /\ Goto(s, "add", todo[s] \ {c})
    /\ UNCHANGED <<n, sent, closed, left, woken, queued, got>>

\* If somebody has set the flag, the task is on its way to a run queue and must leave the stack.
Decide(s) ==
    /\ pc[s] = "decide"
    /\ IF ready[s] /\ ~woken[s]
       THEN woken' = [woken EXCEPT ![s] = TRUE] /\ Goto(s, "remove", left[s])
       ELSE Goto(s, "parked", {}) /\ UNCHANGED woken
    /\ UNCHANGED <<n, sent, closed, left, watching, ready, queued, got>>

Run(s) ==
    /\ pc[s] = "parked" /\ queued[s] > 0 /\ queued' = [queued EXCEPT ![s] = @ - 1]
    /\ Goto(s, "remove", left[s])
    /\ UNCHANGED <<n, sent, closed, left, watching, ready, woken, got>>

Remove(s) ==
    /\ pc[s] = "remove"
    /\ IF todo[s] = {}
       THEN Goto(s, "look", left[s]) /\ UNCHANGED watching
       ELSE \E c \in todo[s] : watching' = [watching EXCEPT ![s] = @ \ {c}] /\ Goto(s, "remove", todo[s] \ {c})
    /\ UNCHANGED <<n, sent, closed, left, ready, woken, queued, got>>

Task(s) == Look(s) \/ Take(s) \/ Add(s) \/ Decide(s) \/ Run(s) \/ Remove(s)
Other(c) == Send(c) \/ Close(c)
Next == (\E s \in Selects : Task(s)) \/ (\E c \in Channels : Other(c))
Spec == Init /\ [][Next]_vars /\ (\A s \in Selects : WF_vars(Task(s))) /\ (\A c \in Channels : WF_vars(Other(c)))

\* A task on a run queue has left its stack or is about to, and is there once.
QueuedOnce == \A s \in Selects : queued[s] <= 1 /\ (queued[s] = 1 => pc[s] \in {"add", "decide", "parked"})
NotForgotten == \A s \in Selects : pc[s] = "parked" /\ queued[s] = 0 => \A c \in left[s] : ~Ready(c)
\* The list of a channel points into the task's memory, which goes after "remove".
NoneLeftBehind == \A s \in Selects : pc[s] \in {"look", "take", "end"} => watching[s] = {}
Safe == QueuedOnce /\ NotForgotten /\ NoneLeftBehind

AllGot == \A s \in Selects : pc[s] = "end"
Ends == <>[]AllGot
=============================================================================
