------------------------------- MODULE Watch -------------------------------
(* How a task waits for a socket on Linux and macOS: socket_run(), slot_wait() *)
(* and ty_io_ready() in crates/runtime/src/ty_io_backend.c. The system tells   *)
(* of each change only once, and the task may be anywhere when it does. News   *)
(* must never be lost, or the task would sleep beside data that has arrived.   *)
(*                                                                             *)
(* Left out: the writer, which has a slot of its own and works the same.       *)
EXTENDS Naturals

CONSTANTS
    Chunks,             \* that arrive, one at a time
    Strays,             \* news about a closed socket that had the same number
    NoLook,             \* TRUE brings a bug in: go to sleep whatever the slot says
    ClearLate           \* TRUE brings a bug in: clear the slot after trying, not before

VARIABLES
    toCome, data,       \* chunks; data: those that wait in the socket
    got,                \* chunks that the task has read
    watched,            \* the system tells of changes
    news,               \* the system has something to tell
    strays,
    slot,               \* "none", "ready" or "task"
    task                \* what it does next

vars == <<toCome, data, got, watched, news, strays, slot, task>>

Init ==
    /\ toCome = Chunks /\ data = 0 /\ got = 0 /\ watched = FALSE /\ news = FALSE
    /\ strays = Strays /\ slot = "none" /\ task = "try"

Arrive ==
    /\ toCome > 0 /\ toCome' = toCome - 1 /\ data' = data + 1 /\ news' = watched
    /\ UNCHANGED <<got, watched, strays, slot, task>>

\* ty_io_ready(): an exchange, and only then the wake-up.
Ready ==
    /\ slot' = "ready"
    /\ task' = IF slot = "task" THEN "woken" ELSE task
Poll ==
    /\ news /\ news' = FALSE /\ Ready
    /\ UNCHANGED <<toCome, data, got, watched, strays>>
Stray ==
    /\ strays > 0 /\ strays' = strays - 1 /\ Ready
    /\ UNCHANGED <<toCome, data, got, watched, news>>

Try ==
    /\ task = "try"
    /\ IF data > 0
       THEN /\ got' = got + data /\ data' = 0
            /\ task' = IF got' = Chunks THEN "done" ELSE "try"
       ELSE /\ task' = (IF ~watched THEN "watch" ELSE IF ClearLate THEN "clear" ELSE "look")
            /\ UNCHANGED <<got, data>>
    /\ UNCHANGED <<toCome, watched, news, strays, slot>>
\* The system tells at once of what is there already.
Watch ==
    /\ task = "watch" /\ watched' = TRUE /\ news' = (data > 0) /\ task' = "look"
    /\ UNCHANGED <<toCome, data, got, strays, slot>>
Look ==
    /\ task = "look"
    /\ IF slot = "ready" /\ ~NoLook THEN slot' = "none" /\ task' = "try"
                                    ELSE slot' = slot /\ task' = "sleep"
    /\ UNCHANGED <<toCome, data, got, watched, news, strays>>
\* slot_wait(), when the task no longer runs.
Sleep ==
    /\ task = "sleep"
    /\ IF slot = "ready" /\ ~NoLook THEN slot' = slot /\ task' = "woken"
                                    ELSE slot' = "task" /\ task' = "asleep"
    /\ UNCHANGED <<toCome, data, got, watched, news, strays>>
Woken ==
    /\ task = "woken" /\ task' = "try" /\ slot' = IF ClearLate THEN slot ELSE "none"
    /\ UNCHANGED <<toCome, data, got, watched, news, strays>>
Clear ==
    /\ task = "clear" /\ task' = "look" /\ slot' = "none"
    /\ UNCHANGED <<toCome, data, got, watched, news, strays>>

Next == Arrive \/ Poll \/ Stray \/ Try \/ Watch \/ Look \/ Sleep \/ Woken \/ Clear
Spec == Init /\ [][Next]_vars /\ WF_vars(Next)

\* Nobody has a pointer to a task that does not wait.
Safe == slot = "task" <=> task = "asleep"
Ends == <>(task = "done")
=============================================================================
