-------------------------------- MODULE Idle --------------------------------
(* How workers without work sleep, and how new work wakes them: idle_wait(),   *)
(* idle_leave(), idle_notify(), idle_wake_one() and idle_wake_all() in         *)
(* crates/runtime/src/scheduler.c, and the loops around them: run_sched_loop() *)
(* for Main, worker_sched_loop() for the others.                               *)
(* Also how the last worker to become idle finds out that the remaining tasks  *)
(* wait for each other: all_tasks_wait().                                      *)
(*                                                                             *)
(* Left out: weak memory. Every step here is seen by all at once; the C code   *)
(* uses seq_cst operations and fences to get that. The look at the I/O backend *)
(* on every 64th pick is missing: it only helps. All queues are one, so a      *)
(* worker may leave any task to the searcher here, not only one that is alone. *)
EXTENDS Naturals, FiniteSets

CONSTANTS
    Main,           \* worker 0: it comes and goes, see ty_sched_run()
    Workers,        \* the others
    Producers,      \* each adds one task, or brings the I/O that one waits for
    Nobody,
    SkipLastLook,   \* TRUE brings a bug in: sleep without the second look
    LeaveAnyway,    \* TRUE brings a bug in: leave a task to the searcher when there is none
    SkipLeft,       \* TRUE brings a bug in: do not look whether a worker left meanwhile
    WakerCounts,    \* TRUE brings a bug in: who wakes a task takes it out of `ioWaits`, later
    LeaveSearching  \* TRUE brings a bug back: Main leaves the loop without idle_leave()

VARIABLES
    work,       \* tasks in the queues
    ready,      \* finished I/O that nobody has seen yet
    active,     \* tasks that have not ended, active_coros
    stuck,      \* of those, how many wait for each other
    ioWaits,    \* tasks that wait for I/O
    sawLeave,   \* per worker, somebody stopped being idle since it read `left`
    reported,   \* somebody said that all tasks wait
    down,       \* sched_shutdown_flag
    count, seq, searching, tokens, poller, interrupted,     \* as in `idle`
    kick,       \* the interrupt has reached the backend, and nobody has read it
    asleep,     \* workers waiting on the condition variable
    isSearcher, \* per worker, w->searching
    polled,     \* workers that put tasks in their own queue while they were the poller
    seen,       \* per worker, the `seq` it read
    back,       \* per thread, what it does after waking somebody
    pc          \* per thread

vars == <<work, ready, active, stuck, ioWaits, sawLeave, reported, down, count, seq, searching, tokens, poller, interrupted,
          kick, asleep, isSearcher, polled, seen, back, pc>>
stuckVars == <<stuck, ioWaits, sawLeave, reported>>
queues == <<work, ready, active, down, stuckVars>>
pool == <<count, seq, searching, tokens, poller, interrupted, kick, asleep>>
mine == <<isSearcher, polled, seen, back>>
Pool == Workers \cup {Main}
All == Pool \cup Producers

Init ==
    /\ work = 0 /\ ready = 0 /\ stuck \in {0, 1} /\ active = stuck /\ down = FALSE
    /\ ioWaits = Cardinality(Producers) /\ sawLeave = [w \in Pool |-> FALSE] /\ reported = FALSE
    /\ count = 0 /\ seq = 0 /\ searching = 0 /\ tokens = 0
    /\ poller = Nobody /\ interrupted = FALSE /\ kick = FALSE /\ asleep = {}
    /\ isSearcher = [w \in Pool |-> FALSE] /\ polled = {} /\ seen = [w \in Pool |-> 0]
    /\ back = [x \in All |-> "done"]
    /\ pc = [x \in All |-> IF x \in Workers THEN "look" ELSE IF x = Main THEN "away" ELSE "add"]

Goto(x, label) == pc' = [pc EXCEPT ![x] = label]
Call(x, label, then) == Goto(x, label) /\ back' = [back EXCEPT ![x] = then]
Return(x) == Goto(x, back[x])

StopSearching(w) ==
    /\ searching' = IF isSearcher[w] THEN searching - 1 ELSE searching
    /\ isSearcher' = [isSearcher EXCEPT ![w] = FALSE]

------------------------------------------------------------ (* producers *)
\* What a task waits for outside the program. Its task counts in `ioWaits` until it
\* runs: the poller puts it in a queue, or another thread does.
Added == IF WakerCounts THEN "countLate" ELSE "done"
Add(p) ==
    /\ pc[p] = "add" /\ ~down /\ active' = active + 1
    /\ \/ work' = work + 1 /\ UNCHANGED ready /\ Call(p, "readCount", Added)
       \/ ready' = ready + 1 /\ UNCHANGED <<work, back>> /\ Goto(p, Added)
    /\ UNCHANGED <<stuckVars, down, pool, isSearcher, polled, seen>>

CountLate(p) ==
    /\ pc[p] = "countLate" /\ ioWaits' = ioWaits - 1 /\ Goto(p, "done")
    /\ UNCHANGED <<work, ready, active, stuck, sawLeave, reported, down, pool, mine>>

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

\* Another worker is the searcher, or all others are idle: then the task is that of
\* a poller, which is about to take it. What is in its own queue a worker never leaves.
MayLeave(w) ==
    /\ w \notin polled /\ ~isSearcher[w]
    /\ searching > 0 \/ (count = Cardinality(Pool) - 1 /\ polled # {})

\* Out of work, and nobody searches: w does. It may find a task that came meanwhile.
Search(w) ==
    /\ pc[w] = "look" /\ ~isSearcher[w] /\ searching = 0 /\ count < Cardinality(Pool) - 1
    /\ IF w = Main THEN active > 0 ELSE ~down
    /\ searching' = 1 /\ isSearcher' = [isSearcher EXCEPT ![w] = TRUE]
    /\ UNCHANGED <<queues, count, seq, tokens, poller, interrupted, kick, asleep, polled, seen, back, pc>>

\* The top of the loop. On shutdown a worker finishes only its own queue.
Look(w) ==
    /\ pc[w] = "look"
    /\ IF w = Main
       THEN IF active = 0 THEN UNCHANGED <<work, back>> /\ Goto(w, "stop")
            ELSE Take(w) \/ ((work = 0 \/ MayLeave(w)) /\ UNCHANGED <<work, back>> /\ Goto(w, "announce"))
       ELSE \/ Take(w)
            \/ (work = 0 \/ down \/ MayLeave(w)) /\ UNCHANGED <<work, back>> /\ Goto(w, IF down THEN "stop" ELSE "announce")
    /\ polled' = polled \ {w}
    /\ UNCHANGED <<ready, active, stuckVars, down, pool, isSearcher, seen>>

Leave(w) ==
    /\ pc[w] = "leave" /\ StopSearching(w) /\ Goto(w, "leaveCount")
    /\ UNCHANGED <<queues, count, seq, tokens, poller, interrupted, kick, asleep, polled, seen, back>>

LeaveCount(w) ==
    /\ pc[w] = "leaveCount"
    /\ IF count > 0 /\ searching = 0 THEN Goto(w, "leaveLook") ELSE Return(w)
    /\ UNCHANGED <<queues, pool, mine>>

LeaveLook(w) ==
    /\ pc[w] = "leaveLook"
    /\ IF poller = Nobody \/ work > 0 THEN Goto(w, "claim") ELSE Return(w)
    /\ UNCHANGED <<queues, pool, mine>>

Resume(w) ==    \* the tasks that shutdown wakes did not wait for I/O
    /\ pc[w] = "run" /\ ioWaits' = (IF down \/ WakerCounts THEN ioWaits ELSE ioWaits - 1) /\ Goto(w, "end")
    /\ UNCHANGED <<work, ready, active, stuck, sawLeave, reported, down, pool, mine>>

Run(w) ==       \* the task ends; the last one tells everybody
    /\ pc[w] = "end" /\ active' = active - 1
    /\ IF active = 1 THEN Call(w, "wakeAll", "look") ELSE Goto(w, "look") /\ UNCHANGED back
    /\ UNCHANGED <<work, ready, stuckVars, down, pool, isSearcher, polled, seen>>

Announce(w) ==
    /\ pc[w] = "announce" /\ StopSearching(w) /\ Goto(w, "countIn")
    /\ UNCHANGED <<queues, count, seq, tokens, poller, interrupted, kick, asleep, polled, seen, back>>

CountIn(w) ==
    /\ pc[w] = "countIn" /\ count' = count + 1 /\ Goto(w, "readSeq")
    /\ UNCHANGED <<queues, seq, searching, tokens, poller, interrupted, kick, asleep, mine>>

ReadSeq(w) ==
    /\ pc[w] = "readSeq" /\ seen' = [seen EXCEPT ![w] = seq] /\ Goto(w, "lastLook")
    /\ UNCHANGED <<queues, pool, isSearcher, polled, back>>

LastLook(w) ==
    /\ pc[w] = "lastLook"
    /\ Goto(w, IF (IF w = Main THEN active = 0 ELSE down) \/ (work > 0 /\ ~SkipLastLook /\ searching = 0 /\ ~LeaveAnyway)
               THEN "countOut" ELSE "readLeft")
    /\ UNCHANGED <<queues, pool, mine>>

\* all_tasks_wait(): one look at a time, and others can act in between.
ReadLeft(w) ==
    /\ pc[w] = "readLeft" /\ sawLeave' = [sawLeave EXCEPT ![w] = FALSE] /\ Goto(w, "allIdle")
    /\ UNCHANGED <<work, ready, active, stuck, ioWaits, reported, down, pool, mine>>

Check(w, here, holds, next) ==
    /\ pc[w] = here /\ Goto(w, IF holds THEN next ELSE "lock")
    /\ sawLeave' = [sawLeave EXCEPT ![w] = @ /\ holds /\ next # "report"] \* not needed any more
    /\ UNCHANGED <<work, ready, active, stuck, ioWaits, reported, down, pool, mine>>
AllTasksWait(w) ==
    \/ Check(w, "allIdle", count = Cardinality(Pool), "noIo")
    \/ Check(w, "noIo", ioWaits = 0, "noWork")
    \/ Check(w, "noWork", work = 0 /\ active > 0 /\ ~down, "nobodyLeft")
    \/ Check(w, "nobodyLeft", ~sawLeave[w] \/ SkipLeft, "report")

Report(w) ==
    /\ pc[w] = "report" /\ reported' = TRUE /\ Goto(w, "lock")
    /\ UNCHANGED <<work, ready, active, stuck, ioWaits, sawLeave, down, pool, mine>>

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
    /\ UNCHANGED <<queues, count, seq, searching, poller, interrupted, kick, polled, seen, back>>

Poll(w) ==      \* blocked in the backend until there is something
    /\ pc[w] = "polling" /\ (ready > 0 \/ kick)
    /\ kick' = FALSE /\ work' = work + ready /\ ready' = 0
    /\ polled' = IF ready > 0 THEN polled \cup {w} ELSE polled
    /\ Goto(w, "polled") \* wakes nobody: it takes one itself, and then looks at the rest
    /\ UNCHANGED <<active, stuckVars, down, count, seq, searching, tokens, poller, interrupted, asleep, isSearcher, seen, back>>

Polled(w) ==    \* with the lock held
    /\ pc[w] = "polled" /\ poller' = Nobody /\ interrupted' = FALSE
    /\ isSearcher' = [isSearcher EXCEPT ![w] = interrupted] /\ Goto(w, "countOut")
    /\ UNCHANGED <<queues, count, seq, searching, tokens, kick, asleep, polled, seen, back>>

Checking == {"allIdle", "noIo", "noWork", "nobodyLeft"}
Left(w) ==
    /\ pc[w] = "left" /\ Goto(w, "look")
    /\ sawLeave' = [x \in Pool |-> sawLeave[x] \/ pc[x] \in Checking]
    /\ UNCHANGED <<work, ready, active, stuck, ioWaits, reported, down, pool, mine>>

CountOut(w) ==
    /\ pc[w] = "countOut" /\ count' = count - 1 /\ Goto(w, "left")
    /\ UNCHANGED <<queues, seq, searching, tokens, poller, interrupted, kick, asleep, mine>>

Stop(w) ==      \* out of the loop
    /\ pc[w] = "stop"
    /\ IF w = Main
       THEN /\ UNCHANGED <<searching, isSearcher>>
            /\ Call(w, IF LeaveSearching \/ down THEN "stopped" ELSE "leave", IF down THEN "gone" ELSE "away")
       ELSE StopSearching(w) /\ Call(w, "wakeAll", "gone")
    /\ UNCHANGED <<queues, count, seq, tokens, poller, interrupted, kick, asleep, polled, seen>>

Stopped(w) == pc[w] = "stopped" /\ Return(w) /\ UNCHANGED <<queues, pool, mine>>

---------------------------------------- (* the program, on Main's thread *)
RunAgain ==
    /\ pc[Main] = "away" /\ ~down /\ active > 0 /\ Goto(Main, "look")
    /\ UNCHANGED <<queues, pool, mine>>

Shutdown ==
    /\ pc[Main] = "away" /\ ~down /\ \A p \in Producers : pc[p] = "done"
    /\ down' = TRUE /\ Call(Main, "wakeAll", "look")
    /\ work' = work + stuck /\ stuck' = 0 \* it closes every channel
    /\ UNCHANGED <<ready, active, ioWaits, sawLeave, reported, pool, isSearcher, polled, seen>>

Step(x) ==
    \/ ReadCount(x) \/ Claim(x) \/ Wake(x)
    \/ x \in Producers /\ (Add(x) \/ CountLate(x))
    \/ x \in Pool /\ (\/ Look(x) \/ Search(x) \/ Leave(x) \/ LeaveCount(x) \/ LeaveLook(x) \/ Resume(x) \/ Run(x)
                      \/ Announce(x) \/ CountIn(x) \/ ReadSeq(x) \/ LastLook(x) \/ Sleep(x)
                      \/ ReadLeft(x) \/ AllTasksWait(x) \/ Report(x) \/ Left(x)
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
    /\ count \in 0..Cardinality(Pool) /\ tokens \in 0..Cardinality(asleep) /\ active >= work + ready + stuck
    /\ poller = Nobody => ~interrupted
\* When somebody says so, no other task is left, and none can come.
ReportIsTrue == reported => stuck = active /\ \A p \in Producers : pc[p] # "add"
Safe == NoForgottenWork /\ CountsAreRight /\ ReportIsTrue

\* All work is done in the end, and shutdown always gets to its end.
\* Tasks that wait for each other are reported, if Main is there too.
AllDone ==
    /\ <>[](active = stuck) /\ (down ~> \A w \in Pool : pc[w] = "gone")
    /\ (stuck = 1 /\ pc[Main] = "look") ~> (reported \/ down)
=============================================================================
