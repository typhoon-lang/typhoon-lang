-------------------------------- MODULE Idle --------------------------------
(* How workers without work sleep, and how new work wakes them: idle_wait(),   *)
(* idle_leave(), idle_notify() and idle_wake_one() in                          *)
(* crates/runtime/src/scheduler.c.                                             *)
(*                                                                             *)
(* Left out: the worker that sleeps in the I/O backend instead of on the       *)
(* condition variable, shutdown, and weak memory. Every step here is seen by   *)
(* all at once; the C code uses seq_cst operations and fences to get that.     *)
EXTENDS Naturals, FiniteSets

CONSTANTS
    Workers,
    Producers,      \* threads that add one piece of work each
    SkipLastLook    \* TRUE brings a bug in: sleep without the second look

VARIABLES
    work,       \* pieces of work in the queues
    count, seq, searching, tokens,      \* as in `idle`
    asleep,     \* workers waiting on the condition variable
    isSearcher, \* per worker, w->searching
    seen,       \* per worker, the `seq` it read
    pc          \* per worker and producer

vars == <<work, count, seq, searching, tokens, asleep, isSearcher, seen, pc>>
All == Workers \cup Producers

Init ==
    /\ work = 0 /\ count = 0 /\ seq = 0 /\ searching = 0 /\ tokens = 0
    /\ asleep = {}
    /\ isSearcher = [w \in Workers |-> FALSE] /\ seen = [w \in Workers |-> 0]
    /\ pc = [x \in All |-> IF x \in Workers THEN "look" ELSE "add"]

Goto(x, label) == pc' = [pc EXCEPT ![x] = label]
\* What a thread does after idle_wake_one().
After(x) == IF x \in Workers THEN "run" ELSE "done"

StopSearching(w) ==
    /\ searching' = IF isSearcher[w] THEN searching - 1 ELSE searching
    /\ isSearcher' = [isSearcher EXCEPT ![w] = FALSE]

------------------------------------------------------------ (* producers *)
Add(p) ==
    /\ pc[p] = "add" /\ work' = work + 1 /\ Goto(p, "readCount")
    /\ UNCHANGED <<count, seq, searching, tokens, asleep, isSearcher, seen>>

------------------------------------------------- (* waking, by anybody *)
ReadCount(x) ==
    /\ pc[x] = "readCount" /\ Goto(x, IF count > 0 THEN "claim" ELSE After(x))
    /\ UNCHANGED <<work, count, seq, searching, tokens, asleep, isSearcher, seen>>

Claim(x) ==     \* the compare-and-swap of `searching` from 0 to 1
    /\ pc[x] = "claim"
    /\ IF searching = 0
       THEN searching' = 1 /\ Goto(x, "wake")
       ELSE UNCHANGED searching /\ Goto(x, After(x))
    /\ UNCHANGED <<work, count, seq, tokens, asleep, isSearcher, seen>>

Wake(x) ==      \* with the lock held
    /\ pc[x] = "wake"
    /\ IF tokens < Cardinality(asleep)
       THEN tokens' = tokens + 1 /\ UNCHANGED <<searching, seq>>
       ELSE searching' = searching - 1 /\ seq' = seq + 1 /\ UNCHANGED tokens
    /\ Goto(x, After(x))
    /\ UNCHANGED <<work, count, asleep, isSearcher, seen>>

------------------------------------------------------------- (* workers *)
Look(w) ==
    /\ pc[w] = "look"
    /\ IF work > 0 THEN work' = work - 1 /\ Goto(w, "leave")
                   ELSE UNCHANGED work /\ Goto(w, "announce")
    /\ UNCHANGED <<count, seq, searching, tokens, asleep, isSearcher, seen>>

Leave(w) ==
    /\ pc[w] = "leave" /\ StopSearching(w) /\ Goto(w, "leaveLook")
    /\ UNCHANGED <<work, count, seq, tokens, asleep, seen>>

LeaveLook(w) ==
    /\ pc[w] = "leaveLook" /\ Goto(w, IF work > 0 THEN "readCount" ELSE "run")
    /\ UNCHANGED <<work, count, seq, searching, tokens, asleep, isSearcher, seen>>

Run(w) ==
    /\ pc[w] = "run" /\ Goto(w, "look")
    /\ UNCHANGED <<work, count, seq, searching, tokens, asleep, isSearcher, seen>>

Announce(w) ==
    /\ pc[w] = "announce" /\ StopSearching(w) /\ Goto(w, "countIn")
    /\ UNCHANGED <<work, count, seq, tokens, asleep, seen>>

CountIn(w) ==
    /\ pc[w] = "countIn" /\ count' = count + 1 /\ Goto(w, "readSeq")
    /\ UNCHANGED <<work, seq, searching, tokens, asleep, isSearcher, seen>>

ReadSeq(w) ==
    /\ pc[w] = "readSeq" /\ seen' = [seen EXCEPT ![w] = seq] /\ Goto(w, "lastLook")
    /\ UNCHANGED <<work, count, seq, searching, tokens, asleep, isSearcher>>

LastLook(w) ==
    /\ pc[w] = "lastLook"
    /\ Goto(w, IF work > 0 /\ ~SkipLastLook THEN "countOut" ELSE "lock")
    /\ UNCHANGED <<work, count, seq, searching, tokens, asleep, isSearcher, seen>>

Sleep(w) ==     \* with the lock held
    /\ pc[w] = "lock"
    /\ IF seq # seen[w] THEN Goto(w, "countOut") /\ UNCHANGED asleep
                        ELSE Goto(w, "asleep") /\ asleep' = asleep \cup {w}
    /\ UNCHANGED <<work, count, seq, searching, tokens, isSearcher, seen>>

Awake(w) ==     \* with the lock held again
    /\ pc[w] = "asleep" /\ (tokens > 0 \/ seq # seen[w])
    /\ asleep' = asleep \ {w}
    /\ IF tokens > 0
       THEN tokens' = tokens - 1 /\ isSearcher' = [isSearcher EXCEPT ![w] = TRUE]
       ELSE UNCHANGED <<tokens, isSearcher>>
    /\ Goto(w, "countOut")
    /\ UNCHANGED <<work, count, seq, searching, seen>>

CountOut(w) ==
    /\ pc[w] = "countOut" /\ count' = count - 1 /\ Goto(w, "look")
    /\ UNCHANGED <<work, seq, searching, tokens, asleep, isSearcher, seen>>

Step(x) ==
    \/ ReadCount(x) \/ Claim(x) \/ Wake(x)
    \/ x \in Producers /\ Add(x)
    \/ x \in Workers /\ (\/ Look(x) \/ Leave(x) \/ LeaveLook(x) \/ Run(x)
                         \/ Announce(x) \/ CountIn(x) \/ ReadSeq(x)
                         \/ LastLook(x) \/ Sleep(x) \/ Awake(x) \/ CountOut(x))
Next == \E x \in All : Step(x)
Spec == Init /\ [][Next]_vars /\ \A x \in All : WF_vars(Step(x))

\* Work never waits while every worker sleeps and nobody is about to wake one.
NoForgottenWork ==
    ~ (/\ work > 0 /\ tokens = 0
       /\ \A w \in Workers : pc[w] = "asleep" /\ seq = seen[w]
       /\ \A p \in Producers : pc[p] = "done")
AtMostOneSearcher == searching \in 0..1
Safe == NoForgottenWork /\ AtMostOneSearcher

\* All work is taken in the end.
AllTaken == <>[](work = 0 /\ \A p \in Producers : pc[p] = "done")
=============================================================================
