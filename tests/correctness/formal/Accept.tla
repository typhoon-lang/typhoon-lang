------------------------------- MODULE Accept -------------------------------
(* Tasks that wait for a connection on one listener, while another task may    *)
(* close it: ty_io_submit() in ty_io_backend.c with kq_submit() and kq_poll()  *)
(* in ty_io_kqueue.c. accept_submit() and accept_poll() in ty_io_uring.c do    *)
(* the same with a duplicate of the listener for each task.                    *)
(*                                                                             *)
(* Left out: a new listener that gets the number of a closed one.              *)
EXTENDS Naturals

CONSTANTS
    Tasks,          \* each wants one connection
    Clients,        \* how many connections arrive
    OneSlot,        \* TRUE brings a bug back: the kernel keeps one waiter per listener
    CloseForgets    \* TRUE brings a bug back: closing drops the waiters silently

VARIABLES
    pending,    \* connections in the listen queue
    coming,     \* connections still to arrive
    open,       \* the listener
    armed,      \* tasks the kernel will report
    fired,      \* tasks the kernel has reported; the poller is about to accept
    pc,         \* per task: "try", "arm", "parked", "got" or "error"
    closer      \* "maybe": somebody may still close the listener

vars == <<pending, coming, open, armed, fired, pc, closer>>

Init ==
    /\ pending = 0 /\ coming = Clients /\ open = TRUE /\ armed = {} /\ fired = {}
    /\ pc = [t \in Tasks |-> "try"] /\ closer = "maybe"

Arrive ==
    /\ open /\ coming > 0 /\ coming' = coming - 1 /\ pending' = pending + 1
    /\ UNCHANGED <<open, armed, fired, pc, closer>>

Try(t) ==       \* accept() before waiting
    /\ pc[t] = "try"
    /\ pc' = [pc EXCEPT ![t] = IF ~open THEN "error" ELSE IF pending > 0 THEN "got" ELSE "arm"]
    /\ pending' = IF open /\ pending > 0 THEN pending - 1 ELSE pending
    /\ UNCHANGED <<coming, open, armed, fired, closer>>

Register(t) == armed' = IF OneSlot THEN {t} ELSE armed \cup {t}

Arm(t) ==       \* by now a connection may be there: the kernel then reports at once
    /\ pc[t] = "arm"
    /\ IF open THEN Register(t) /\ pc' = [pc EXCEPT ![t] = "parked"]
               ELSE UNCHANGED armed /\ pc' = [pc EXCEPT ![t] = "error"]
    /\ UNCHANGED <<pending, coming, open, fired, closer>>

Report(t) ==    \* once per registration
    /\ t \in armed /\ (pending > 0 \/ ~open)
    /\ armed' = armed \ {t} /\ fired' = fired \cup {t}
    /\ UNCHANGED <<pending, coming, open, pc, closer>>

Finish(t) ==    \* the poller; another task may have taken the connection
    /\ t \in fired /\ fired' = fired \ {t}
    /\ IF ~open THEN pc' = [pc EXCEPT ![t] = "error"] /\ UNCHANGED <<armed, pending>>
       ELSE IF pending > 0 THEN pending' = pending - 1 /\ pc' = [pc EXCEPT ![t] = "got"] /\ UNCHANGED armed
       ELSE Register(t) /\ UNCHANGED <<pending, pc>>
    /\ UNCHANGED <<coming, open, closer>>

Close ==
    /\ closer = "maybe" /\ closer' = "done" /\ open' = FALSE /\ pending' = 0
    /\ armed' = IF CloseForgets THEN {} ELSE armed
    /\ UNCHANGED <<coming, fired, pc>>

Task(t) == Try(t) \/ Arm(t) \/ Report(t) \/ Finish(t)
Next == Arrive \/ Close \/ \E t \in Tasks : Task(t)
Spec == Init /\ [][Next]_vars /\ WF_vars(Arrive) /\ \A t \in Tasks : WF_vars(Task(t))

\* A parked task is always known to the kernel or to the poller.
Safe == \A t \in Tasks : pc[t] = "parked" => t \in armed \cup fired

\* No connection waits for ever while a task waits for one, and none outlives the listener.
Served == <>[]((pending = 0 /\ open) \/ \A t \in Tasks : pc[t] \in {"got", "error"})
=============================================================================
