------------------------------- MODULE Accept -------------------------------
(* Tasks that wait for a connection on one listener, while another task may    *)
(* close it: ty_io_run() in ty_io_backend.c with kq_submit() and kq_poll() in  *)
(* ty_io_kqueue.c. ty_io_uring.c does the same with a duplicate of the listener*)
(* for each task.                                                              *)
(*                                                                             *)
(* Who is woken looks at the listener once more, so the last one to leave frees*)
(* it: listener_free() in ty_net.c.                                            *)
(*                                                                             *)
(* Left out: a new listener that gets the number of a closed one, and a task   *)
(* that calls accept() on a listener that has been freed.                      *)
EXTENDS Naturals, FiniteSets

CONSTANTS
    Tasks,          \* each wants one connection
    Clients,        \* how many connections arrive
    OneSlot,        \* TRUE brings a bug back: the kernel keeps one waiter per listener
    CloseForgets,   \* TRUE brings a bug back: closing drops the waiters silently
    FreeAtClose     \* TRUE brings a bug back: who closes it frees it at once

VARIABLES
    pending,    \* connections in the listen queue
    coming,     \* connections still to arrive
    open,       \* the listener
    armed,      \* tasks the kernel will report
    fired,      \* tasks the kernel has reported; the poller is about to accept
    pc,         \* per task: "try", "arm", "parked", "won" or "lost", "left"
    closer,     \* "maybe": somebody may still close the listener; "closed", "left"
    uses,       \* 1, and 1 for each task in accept()
    freed

vars == <<pending, coming, open, armed, fired, pc, closer, uses, freed>>
memory == <<uses, freed>>

Init ==
    /\ pending = 0 /\ coming = Clients /\ open = TRUE /\ armed = {} /\ fired = {}
    /\ pc = [t \in Tasks |-> "try"] /\ closer = "maybe"
    /\ uses = 1 + Cardinality(Tasks) /\ freed = FALSE

Arrive ==
    /\ open /\ coming > 0 /\ coming' = coming - 1 /\ pending' = pending + 1
    /\ UNCHANGED <<open, armed, fired, pc, closer, memory>>

Try(t) ==       \* accept() before waiting
    /\ pc[t] = "try"
    /\ pc' = [pc EXCEPT ![t] = IF ~open THEN "lost" ELSE IF pending > 0 THEN "won" ELSE "arm"]
    /\ pending' = IF open /\ pending > 0 THEN pending - 1 ELSE pending
    /\ UNCHANGED <<coming, open, armed, fired, closer, memory>>

Register(t) == armed' = IF OneSlot THEN {t} ELSE armed \cup {t}

Arm(t) ==       \* by now a connection may be there: the kernel then reports at once
    /\ pc[t] = "arm"
    /\ IF open THEN Register(t) /\ pc' = [pc EXCEPT ![t] = "parked"]
               ELSE UNCHANGED armed /\ pc' = [pc EXCEPT ![t] = "lost"]
    /\ UNCHANGED <<pending, coming, open, fired, closer, memory>>

Report(t) ==    \* once per registration
    /\ t \in armed /\ (pending > 0 \/ ~open)
    /\ armed' = armed \ {t} /\ fired' = fired \cup {t}
    /\ UNCHANGED <<pending, coming, open, pc, closer, memory>>

Finish(t) ==    \* the poller; another task may have taken the connection
    /\ t \in fired /\ fired' = fired \ {t}
    /\ IF ~open THEN pc' = [pc EXCEPT ![t] = "lost"] /\ UNCHANGED <<armed, pending>>
       ELSE IF pending > 0 THEN pending' = pending - 1 /\ pc' = [pc EXCEPT ![t] = "won"] /\ UNCHANGED armed
       ELSE Register(t) /\ UNCHANGED <<pending, pc>>
    /\ UNCHANGED <<coming, open, closer, memory>>

Close ==
    /\ closer = "maybe" /\ closer' = "closed" /\ open' = FALSE /\ pending' = 0
    /\ armed' = IF CloseForgets THEN {} ELSE armed
    /\ UNCHANGED <<coming, fired, pc, memory>>

Release == uses' = uses - 1 /\ freed' = (freed \/ uses = 1)

Leave(t) ==     \* looks at the listener for the last time
    /\ pc[t] \in {"won", "lost"} /\ pc' = [pc EXCEPT ![t] = "left"] /\ Release
    /\ UNCHANGED <<pending, coming, open, armed, fired, closer>>

LeaveCloser ==
    /\ closer = "closed" /\ closer' = "left"
    /\ IF FreeAtClose THEN freed' = TRUE /\ UNCHANGED uses ELSE Release
    /\ UNCHANGED <<pending, coming, open, armed, fired, pc>>

Task(t) == Try(t) \/ Arm(t) \/ Report(t) \/ Finish(t) \/ Leave(t)
Next == Arrive \/ Close \/ LeaveCloser \/ \E t \in Tasks : Task(t)
Spec == Init /\ [][Next]_vars /\ WF_vars(Arrive) /\ WF_vars(LeaveCloser) /\ \A t \in Tasks : WF_vars(Task(t))

\* A parked task is always known to the kernel or to the poller.
Known == \A t \in Tasks : pc[t] = "parked" => t \in armed \cup fired
\* Nobody in accept() finds the listener gone, and the last one out does not forget it.
Alive == freed => \A t \in Tasks : pc[t] = "left"
Freed == closer = "left" /\ (\A t \in Tasks : pc[t] = "left") => freed
Safe == Known /\ Alive /\ Freed

\* No connection waits for ever while a task waits for one, and none outlives the listener.
Served == <>[]((pending = 0 /\ open) \/ \A t \in Tasks : pc[t] = "left")
=============================================================================
