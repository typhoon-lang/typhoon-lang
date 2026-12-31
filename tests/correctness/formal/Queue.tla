------------------------------- MODULE Queue --------------------------------
(* Sending, receiving and closing: chan_put(), chan_take(), chan_park() and    *)
(* ty_chan_close() in crates/runtime/src/scheduler.c. What happens with the    *)
(* channel's lock held is one step; waking somebody comes after it. That a     *)
(* wake-up is never lost is shown in Park.                                     *)
EXTENDS Naturals, Sequences, FiniteSets

CONSTANTS
    Senders, Receivers,
    Each,       \* values per sender
    Cap,        \* 0: a sender waits for its receiver
    NoMoveUp    \* TRUE brings a bug in: a waiting sender does not get the freed slot

VARIABLES
    buf, sendq, recvq, closed,  \* the channel; sendq holds <<sender, value>>
    sent,       \* per sender: values it has offered
    ok,         \* values whose sender was told that they were taken
    got,        \* per receiver: what it received, in order
    order,      \* all values, in the order in which they were taken
    wakes,      \* tasks that somebody is about to wake
    pc          \* per task: "go", "parked", "end"

vars == <<buf, sendq, recvq, closed, sent, ok, got, order, wakes, pc>>
Tasks == Senders \cup Receivers
Value(s) == <<s, sent[s] + 1>>
Set(q) == {q[i] : i \in 1..Len(q)}

Init ==
    /\ buf = <<>> /\ sendq = <<>> /\ recvq = <<>> /\ closed = FALSE
    /\ sent = [s \in Senders |-> 0] /\ ok = {} /\ got = [r \in Receivers |-> <<>>]
    /\ order = <<>> /\ wakes = {} /\ pc = [x \in Tasks |-> "go"]

Goto(x, label) == pc' = [pc EXCEPT ![x] = label]
Give(r, v) == got' = [got EXCEPT ![r] = Append(@, v)]

Send(s) ==
    /\ pc[s] = "go"
    /\ IF sent[s] = Each \/ closed
       THEN Goto(s, "end") /\ UNCHANGED <<buf, sendq, recvq, sent, ok, got, order, wakes>>
       ELSE /\ sent' = [sent EXCEPT ![s] = @ + 1]
            /\ IF recvq # <<>>
               THEN /\ Give(Head(recvq), Value(s)) /\ order' = Append(order, Value(s))
                    /\ recvq' = Tail(recvq) /\ wakes' = wakes \cup {Head(recvq)}
                    /\ ok' = ok \cup {Value(s)} /\ UNCHANGED <<buf, sendq, pc>>
               ELSE IF Len(buf) < Cap
               THEN buf' = Append(buf, Value(s)) /\ ok' = ok \cup {Value(s)}
                    /\ UNCHANGED <<sendq, recvq, got, order, wakes, pc>>
               ELSE sendq' = Append(sendq, <<s, Value(s)>>) /\ Goto(s, "parked")
                    /\ UNCHANGED <<buf, recvq, ok, got, order, wakes>>
    /\ UNCHANGED closed

Receive(r) ==
    /\ pc[r] = "go"
    /\ IF buf = <<>> /\ sendq = <<>>
       THEN /\ IF closed THEN Goto(r, "end") /\ UNCHANGED recvq
                         ELSE Goto(r, "parked") /\ recvq' = Append(recvq, r)
            /\ UNCHANGED <<buf, sendq, ok, got, order, wakes>>
       ELSE LET oldest == IF buf # <<>> THEN Head(buf) ELSE Head(sendq)[2]
                rest == IF buf # <<>> THEN Tail(buf) ELSE <<>>
                up == sendq # <<>> /\ ~(NoMoveUp /\ buf # <<>>)
            IN  /\ Give(r, oldest) /\ order' = Append(order, oldest)
                /\ buf' = IF up /\ buf # <<>> THEN Append(rest, Head(sendq)[2]) ELSE rest
                /\ sendq' = IF up THEN Tail(sendq) ELSE sendq
                /\ ok' = IF up THEN ok \cup {Head(sendq)[2]} ELSE ok
                /\ wakes' = IF up THEN wakes \cup {Head(sendq)[1]} ELSE wakes
                /\ UNCHANGED <<recvq, pc>>
    /\ UNCHANGED <<closed, sent>>

Close ==
    /\ ~closed /\ closed' = TRUE /\ sendq' = <<>> /\ recvq' = <<>>
    /\ wakes' = wakes \cup {x[1] : x \in Set(sendq)} \cup Set(recvq)
    /\ UNCHANGED <<buf, sent, ok, got, order, pc>>

Wake(x) ==
    /\ x \in wakes /\ wakes' = wakes \ {x} /\ Goto(x, "go")
    /\ UNCHANGED <<buf, sendq, recvq, closed, sent, ok, got, order>>

Task(x) == Wake(x) \/ (x \in Senders /\ Send(x)) \/ (x \in Receivers /\ Receive(x))
Next == Close \/ \E x \in Tasks : Task(x)
Spec == Init /\ [][Next]_vars /\ \A x \in Tasks : WF_vars(Task(x))

NobodyWaitsForNothing ==
    /\ recvq # <<>> => buf = <<>> /\ sendq = <<>>
    /\ sendq # <<>> => Len(buf) = Cap
\* A value that was taken is in the channel or with one receiver, and no other is.
NoneLostOrCopied ==
    /\ ok = Set(buf) \cup Set(order) /\ Len(order) = Cardinality(Set(order))
    /\ Set(buf) \cap Set(order) = {}
InOrder == \A i, j \in 1..Len(order) : i < j /\ order[i][1] = order[j][1] => order[i][2] < order[j][2]
ParkedIsKnown == \A x \in Tasks : pc[x] = "parked" =>
    x \in wakes \cup Set(recvq) \cup {y[1] : y \in Set(sendq)}
Safe == NobodyWaitsForNothing /\ NoneLostOrCopied /\ InOrder /\ ParkedIsKnown

\* After a close everybody gets to the end; without one, every value arrives.
Ends == <>[](\/ \A x \in Tasks : pc[x] = "end"
             \/ ~closed /\ Len(order) = Each * Cardinality(Senders))
=============================================================================
