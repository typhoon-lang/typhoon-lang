-------------------------------- MODULE Idle --------------------------------
(* How workers without work sleep, and how new work wakes them: idle_wait(),   *)
(* idle_leave(), idle_notify(), idle_wake_one() and idle_wake_all() in         *)
(* crates/runtime/src/scheduler.c, and the loops around them: run_sched_loop() *)
(* and shutdown_sched_loop() for Main, worker_sched_loop() for the others.     *)
(*                                                                             *)
(* Left out: weak memory. Every step here is seen by all at once; the C code   *)
(* uses seq_cst operations and fences to get that. All queues are one, and     *)
(* the look at the I/O backend on every 64th pick is missing: it only helps.   *)
EXTENDS Naturals, FiniteSets

CONSTANTS
    Main,           \* worker 0: it comes and goes, see ty_sched_run()
    Workers,        \* the others
    Producers,      \* each adds one task, or brings the I/O that one waits for
    Nobody,
    SkipLastLook,   \* TRUE brings a bug in: sleep without the second look
    LeaveSearching  \* TRUE brings a bug back: Main leaves the loop without idle_leave()

VARIABLES
    work,       \* tasks in the queues
    ready,      \* finished I/O that nobody has seen yet
    active,     \* tasks that have not ended, active_coros
    down,       \* sched_shutdown_flag
    count, seq, searching, tokens, poller, interrupted,     \* as in `idle`
    kick,       \* the interrupt has reached the backend, and nobody has read it
    asleep,     \* workers waiting on the condition variable
    isSearcher, \* per worker, w->searching
    seen,       \* per worker, the `seq` it read
    back,       \* per thread, what it does after waking somebody
    pc          \* per thread

vars == <<work, ready, active, down, count, seq, searching, tokens, poller, interrupted,
          kick, asleep, isSearcher, seen, back, pc>>
queues == <<work, ready, active, down>>
pool == <<count, seq, searching, tokens, poller, interrupted, kick, asleep>>
mine == <<isSearcher, seen, back>>
Pool == Workers \cup {Main}
All == Pool \cup Producers

Init ==
    /\ work = 0 /\ ready = 0 /\ active = 0 /\ down = FALSE
    /\ count = 0 /\ seq = 0 /\ searching = 0 /\ tokens = 0
    /\ poller = Nobody /\ interrupted = FALSE /\ kick = FALSE /\ asleep = {}
    /\ isSearcher = [w \in Pool |-> FALSE] /\ seen = [w \in Pool |-> 0]
    /\ back = [x \in All |-> "done"]
    /\ pc = [x \in All |-> IF x \in Workers THEN "look" ELSE IF x = Main THEN "away" ELSE "add"]

Goto(x, label) == pc' = [pc EXCEPT ![x] = label]
Call(x, label, then) == Goto(x, label) /\ back' = [back EXCEPT ![x] = then]
Return(x) == Goto(x, back[x])

StopSearching(w) ==
    /\ searching' = IF isSearcher[w] THEN searching - 1 ELSE searching
    /\ isSearcher' = [isSearcher EXCEPT ![w] = FALSE]

------------------------------------------------------------ (* producers *)
Add(p) ==
    /\ pc[p] = "add" /\ ~down /\ active' = active + 1
    /\ \/ work' = work + 1 /\ UNCHANGED ready /\ Call(p, "readCount", "done")
       \/ ready' = ready + 1 /\ UNCHANGED <<work, back>> /\ Goto(p, "done")
    /\ UNCHANGED <<down, pool, isSearcher, seen>>

------------------------------------------------- (* waking, by anybody *)
ReadCount(x) ==
    /\ pc[x] = "readCount" /\ IF count > 0 THEN Goto(x, "claim") ELSE Return(x)
    /\ UNCHANGED <<queues, pool, mine>>

Claim(x) ==     \* the compare-and-swap of `searching` from 0 to 1
    /\ pc[x] = "claim"
    /\ IF searching = 0 THEN searching' = 1 /\ Goto(x, "wake")
                        ELSE UNCHANGED searching /\ Return(x)
    /\ UNCHANGED <<queues, count, seq, tokens, poller, interrupted, kick, asleep, mine>>

Wake(x) ==      \* with the lock held
    /\ pc[x] = "wake"
    /\ IF tokens < Cardinality(asleep)
       THEN tokens' = tokens + 1 /\ UNCHANGED <<searching, seq, interrupted, kick>>
       ELSE IF poller \notin {Nobody, x} /\ ~interrupted
       THEN interrupted' = TRUE /\ kick' = TRUE /\ UNCHANGED <<searching, seq, tokens>>
       ELSE searching' = searching - 1 /\ seq' = seq + 1 /\ UNCHANGED <<tokens, interrupted, kick>>
    /\ Return(x)
    /\ UNCHANGED <<queues, count, poller, asleep, mine>>

WakeAll(w) ==   \* with the lock held
    /\ pc[w] = "wakeAll" /\ seq' = seq + 1
    /\ IF poller # Nobody /\ ~interrupted
       THEN interrupted' = TRUE /\ kick' = TRUE /\ searching' = searching + 1
       ELSE UNCHANGED <<interrupted, kick, searching>>
    /\ Return(w)
    /\ UNCHANGED <<queues, count, tokens, poller, asleep, mine>>

------------------------------------------------------------- (* workers *)
Take(w) == work > 0 /\ work' = work - 1 /\ Call(w, "leave", "run")

\* The top of the loop. On shutdown a worker finishes only its own queue.
Look(w) ==
    /\ pc[w] = "look"
    /\ IF w = Main
       THEN IF active = 0 THEN UNCHANGED <<work, back>> /\ Goto(w, "stop")
            ELSE Take(w) \/ (work = 0 /\ UNCHANGED <<work, back>> /\ Goto(w, "announce"))
       ELSE \/ Take(w)
            \/ (work = 0 \/ down) /\ UNCHANGED <<work, back>> /\ Goto(w, IF down THEN "stop" ELSE "announce")
    /\ UNCHANGED <<ready, active, down, pool, isSearcher, seen>>

Leave(w) ==
    /\ pc[w] = "leave" /\ StopSearching(w) /\ Goto(w, "leaveCount")
    /\ UNCHANGED <<queues, count, seq, tokens, poller, interrupted, kick, asleep, seen, back>>

LeaveCount(w) ==
    /\ pc[w] = "leaveCount"
    /\ IF count > 0 /\ searching = 0 THEN Goto(w, "leaveLook") ELSE Return(w)
    /\ UNCHANGED <<queues, pool, mine>>

LeaveLook(w) ==
    /\ pc[w] = "leaveLook"
    /\ IF poller = Nobody \/ work > 0 THEN Goto(w, "claim") ELSE Return(w)
    /\ UNCHANGED <<queues, pool, mine>>

Run(w) ==       \* the task ends; the last one tells everybody
    /\ pc[w] = "run" /\ active' = active - 1
    /\ IF active = 1 THEN Call(w, "wakeAll", "look") ELSE Goto(w, "look") /\ UNCHANGED back
    /\ UNCHANGED <<work, ready, down, pool, isSearcher, seen>>

Announce(w) ==
    /\ pc[w] = "announce" /\ StopSearching(w) /\ Goto(w, "countIn")
    /\ UNCHANGED <<queues, count, seq, tokens, poller, interrupted, kick, asleep, seen, back>>

CountIn(w) ==
    /\ pc[w] = "countIn" /\ count' = count + 1 /\ Goto(w, "readSeq")
    /\ UNCHANGED <<queues, seq, searching, tokens, poller, interrupted, kick, asleep, mine>>

ReadSeq(w) ==
    /\ pc[w] = "readSeq" /\ seen' = [seen EXCEPT ![w] = seq] /\ Goto(w, "lastLook")
    /\ UNCHANGED <<queues, pool, isSearcher, back>>

LastLook(w) ==
    /\ pc[w] = "lastLook"
    /\ Goto(w, IF (IF w = Main THEN active = 0 ELSE down) \/ (work > 0 /\ ~SkipLastLook)
               THEN "countOut" ELSE "lock")
    /\ UNCHANGED <<queues, pool, mine>>

Sleep(w) ==     \* with the lock held
    /\ pc[w] = "lock"
    /\ IF seq # seen[w] THEN Goto(w, "countOut") /\ UNCHANGED <<asleep, poller>>
       ELSE IF poller = Nobody THEN Goto(w, "polling") /\ poller' = w /\ UNCHANGED asleep
       ELSE Goto(w, "asleep") /\ asleep' = asleep \cup {w} /\ UNCHANGED poller
    /\ UNCHANGED <<queues, count, seq, searching, tokens, interrupted, kick, mine>>

Awake(w) ==     \* with the lock held again
    /\ pc[w] = "asleep" /\ (tokens > 0 \/ seq # seen[w])
    /\ asleep' = asleep \ {w}
    /\ IF tokens > 0
       THEN tokens' = tokens - 1 /\ isSearcher' = [isSearcher EXCEPT ![w] = TRUE]
       ELSE UNCHANGED <<tokens, isSearcher>>
    /\ Goto(w, "countOut")
    /\ UNCHANGED <<queues, count, seq, searching, poller, interrupted, kick, seen, back>>

Poll(w) ==      \* blocked in the backend until there is something
    /\ pc[w] = "polling" /\ (ready > 0 \/ kick)
    /\ kick' = FALSE /\ work' = work + ready /\ ready' = 0
    /\ IF ready > 0 THEN Call(w, "readCount", "polled") ELSE Goto(w, "polled") /\ UNCHANGED back
    /\ UNCHANGED <<active, down, count, seq, searching, tokens, poller, interrupted, asleep, isSearcher, seen>>

Polled(w) ==    \* with the lock held
    /\ pc[w] = "polled" /\ poller' = Nobody /\ interrupted' = FALSE
    /\ isSearcher' = [isSearcher EXCEPT ![w] = interrupted] /\ Goto(w, "countOut")
    /\ UNCHANGED <<queues, count, seq, searching, tokens, kick, asleep, seen, back>>

CountOut(w) ==
    /\ pc[w] = "countOut" /\ count' = count - 1 /\ Goto(w, "look")
    /\ UNCHANGED <<queues, seq, searching, tokens, poller, interrupted, kick, asleep, mine>>

Stop(w) ==      \* out of the loop
    /\ pc[w] = "stop"
    /\ IF w = Main
       THEN /\ UNCHANGED <<searching, isSearcher>>
            /\ Call(w, IF LeaveSearching \/ down THEN "stopped" ELSE "leave", IF down THEN "gone" ELSE "away")
       ELSE StopSearching(w) /\ Call(w, "wakeAll", "gone")
    /\ UNCHANGED <<queues, count, seq, tokens, poller, interrupted, kick, asleep, seen>>

Stopped(w) == pc[w] = "stopped" /\ Return(w) /\ UNCHANGED <<queues, pool, mine>>

---------------------------------------- (* the program, on Main's thread *)
RunAgain ==
    /\ pc[Main] = "away" /\ ~down /\ active > 0 /\ Goto(Main, "look")
    /\ UNCHANGED <<queues, pool, mine>>

Shutdown ==
    /\ pc[Main] = "away" /\ ~down /\ \A p \in Producers : pc[p] = "done"
    /\ down' = TRUE /\ Call(Main, "wakeAll", "look")
    /\ UNCHANGED <<work, ready, active, pool, isSearcher, seen>>

Step(x) ==
    \/ ReadCount(x) \/ Claim(x) \/ Wake(x)
    \/ x \in Producers /\ Add(x)
    \/ x \in Pool /\ (\/ Look(x) \/ Leave(x) \/ LeaveCount(x) \/ LeaveLook(x) \/ Run(x)
                      \/ Announce(x) \/ CountIn(x) \/ ReadSeq(x) \/ LastLook(x) \/ Sleep(x)
                      \/ Awake(x) \/ Poll(x) \/ Polled(x) \/ CountOut(x) \/ Stop(x) \/ Stopped(x) \/ WakeAll(x))
Next == RunAgain \/ Shutdown \/ \E x \in All : Step(x)
\* Main need not come back, nor shut down: the others must manage without it.
Spec == Init /\ [][Next]_vars /\ \A x \in All : WF_vars(Step(x))

Asleep(w) == (pc[w] = "asleep" /\ seq = seen[w] /\ tokens = 0) \/ (pc[w] = "polling" /\ ~kick)
\* Work never waits while every worker sleeps and nobody is about to wake one.
NoForgottenWork ==
    ~ (/\ work > 0
       /\ \A w \in Workers : Asleep(w)
       /\ pc[Main] = "away" \/ Asleep(Main)
       /\ \A p \in Producers : pc[p] = "done")
CountsAreRight ==
    /\ count \in 0..Cardinality(Pool) /\ tokens \in 0..Cardinality(asleep) /\ active >= work + ready
    /\ poller = Nobody => ~interrupted
Safe == NoForgottenWork /\ CountsAreRight

\* All work is done in the end, and shutdown always gets to its end.
AllDone == <>[](active = 0) /\ (down ~> \A w \in Pool : pc[w] = "gone")
=============================================================================
