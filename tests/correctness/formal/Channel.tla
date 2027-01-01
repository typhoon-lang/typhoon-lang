------------------------------ MODULE Channel -------------------------------
(* When a channel is freed: chan_retain() and ty_chan_release() in             *)
(* crates/runtime/src/scheduler.c. Every task that holds the channel and every *)
(* unread message that carries it counts as one use. The last one frees it.    *)
(*                                                                             *)
(* Left out: two channels that carry each other. Those are freed only when the *)
(* program ends.                                                               *)
EXTENDS Naturals, FiniteSets

CONSTANTS
    Tasks, MaxSends,
    CountLate   \* TRUE brings a bug in: hand it over first, count it after

VARIABLES
    refs,       \* ch->refs
    holds,      \* tasks that can use the channel
    ended,      \* tasks that will not run again
    messages,   \* unread messages that carry the channel
    uncounted,  \* uses handed over but not counted yet (only with CountLate)
    freeing,    \* tasks that took refs to 0 and have not freed it yet
    frees,      \* how often it was freed
    sends

vars == <<refs, holds, ended, messages, uncounted, freeing, frees, sends>>
First == CHOOSE t \in Tasks : TRUE

Init ==
    /\ refs = 1 /\ holds = {First} /\ ended = {} /\ messages = 0
    /\ uncounted = {} /\ freeing = {} /\ frees = 0 /\ sends = 0

\* t counts a use for somebody else. Late: it only notes that it must.
Count(t) ==
    IF CountLate THEN uncounted' = uncounted \cup {t} /\ UNCHANGED refs
                 ELSE refs' = refs + 1 /\ UNCHANGED uncounted

CountNow(t) ==
    /\ t \in uncounted /\ uncounted' = uncounted \ {t} /\ refs' = refs + 1
    /\ UNCHANGED <<holds, ended, messages, freeing, frees, sends>>

Start(t, new) ==        \* conc { ... } that uses the channel
    /\ t \in holds \ uncounted /\ new \notin holds \cup ended
    /\ Count(t) /\ holds' = holds \cup {new}
    /\ UNCHANGED <<ended, messages, freeing, frees, sends>>

Send(t) ==              \* the channel travels inside a message
    /\ t \in holds \ uncounted /\ sends < MaxSends /\ sends' = sends + 1
    /\ Count(t) /\ messages' = messages + 1
    /\ UNCHANGED <<holds, ended, freeing, frees>>

Receive(t) ==           \* the message's use becomes the task's
    /\ t \notin holds \cup ended /\ messages > 0
    /\ messages' = messages - 1 /\ holds' = holds \cup {t}
    /\ UNCHANGED <<refs, ended, uncounted, freeing, frees, sends>>

Release(t) ==           \* t ends
    /\ t \in holds \ uncounted
    /\ holds' = holds \ {t} /\ ended' = ended \cup {t} /\ refs' = refs - 1
    /\ freeing' = IF refs = 1 THEN freeing \cup {t} ELSE freeing
    /\ UNCHANGED <<messages, uncounted, frees, sends>>

Free(t) ==
    /\ t \in freeing /\ freeing' = freeing \ {t} /\ frees' = frees + 1
    /\ UNCHANGED <<refs, holds, ended, messages, uncounted, sends>>

\* Whoever owns the queue the message waits in ends without reading it.
DropMessage(t) ==
    /\ t \notin holds \cup ended /\ messages > 0
    /\ messages' = messages - 1 /\ ended' = ended \cup {t} /\ refs' = refs - 1
    /\ freeing' = IF refs = 1 THEN freeing \cup {t} ELSE freeing
    /\ UNCHANGED <<holds, uncounted, frees, sends>>

Next == \E t \in Tasks :
    \/ CountNow(t) \/ Send(t) \/ Receive(t) \/ Release(t) \/ Free(t) \/ DropMessage(t)
    \/ \E new \in Tasks : Start(t, new)
Spec == Init /\ [][Next]_vars

NeverUsedAfterFree == frees > 0 => holds = {} /\ messages = 0
FreedOnce == frees + Cardinality(freeing) <= 1
\* No leak: with no use left, it is freed or about to be.
NoLeak == (holds = {} /\ messages = 0) => frees + Cardinality(freeing) = 1
Safe == NeverUsedAfterFree /\ FreedOnce /\ NoLeak
=============================================================================
