------------------------------- MODULE Socket -------------------------------
(* Who may use a socket's descriptor, and when it is closed: Socket__split(),  *)
(* Socket__read(), Socket__write(), ReadSocket__close(), WriteSocket__close()  *)
(* and Socket__close() in crates/runtime/src/ty_net.c. The two halves belong   *)
(* to different tasks.                                                         *)
(*                                                                             *)
(* Left out: data. The other side may send, close, or do nothing.              *)
EXTENDS Naturals

CONSTANTS
    Chunks,             \* chunks that the other side sends at most
    CloseWithHalf       \* TRUE brings a bug in: the first half to close closes the descriptor

VARIABLES
    halves,             \* half_count of the TySocket
    fd,                 \* how often it was closed
    peerClosed,         \* reads return 0
    incoming,           \* chunks that wait in the socket
    toCome,
    sentEnd,            \* the other side sees that we are done writing
    read, write         \* what the tasks that own the halves are doing

vars == <<halves, fd, peerClosed, incoming, toCome, sentEnd, read, write>>

Init ==
    /\ halves = 2 /\ fd = 0 /\ peerClosed = FALSE /\ incoming = 0 /\ toCome = Chunks
    /\ sentEnd = FALSE /\ read = "idle" /\ write = "idle"

PeerSends ==
    /\ toCome > 0 /\ ~peerClosed /\ toCome' = toCome - 1 /\ incoming' = incoming + 1
    /\ UNCHANGED <<halves, fd, peerClosed, sentEnd, read, write>>
\* At any time, or because it waits for us to be done.
PeerCloses ==
    /\ ~peerClosed /\ peerClosed' = TRUE
    /\ UNCHANGED <<halves, fd, incoming, toCome, sentEnd, read, write>>

StartRead ==
    /\ read = "idle" /\ read' = "wait"
    /\ UNCHANGED <<halves, fd, peerClosed, incoming, toCome, sentEnd, write>>
ReadReturns ==  \* waits while there is nothing
    /\ read = "wait" /\ (incoming > 0 \/ peerClosed)
    /\ IF incoming > 0 THEN incoming' = incoming - 1 /\ read' = "idle"
                       ELSE UNCHANGED incoming /\ read' = "close"
    /\ UNCHANGED <<halves, fd, peerClosed, toCome, sentEnd, write>>
StopReading ==  \* has enough, although the other side has not closed
    /\ read = "idle" /\ read' = "close"
    /\ UNCHANGED <<halves, fd, peerClosed, incoming, toCome, sentEnd, write>>

StartWrite ==
    /\ write = "idle" /\ write' = "busy"
    /\ UNCHANGED <<halves, fd, peerClosed, incoming, toCome, sentEnd, read>>
WriteReturns ==
    /\ write = "busy" /\ write' = "idle"
    /\ UNCHANGED <<halves, fd, peerClosed, incoming, toCome, sentEnd, read>>
ShutdownSend == \* uses the descriptor before it gives its half back
    /\ write = "idle" /\ write' = "close" /\ sentEnd' = TRUE
    /\ UNCHANGED <<halves, fd, peerClosed, incoming, toCome, read>>

GiveBack(who, other) ==
    /\ who = "close" /\ halves' = halves - 1
    /\ who' = IF halves = 1 \/ CloseWithHalf THEN "closeSocket" ELSE "end"
    /\ UNCHANGED <<fd, peerClosed, incoming, toCome, sentEnd, other>>
CloseSocket(who, other) ==
    /\ who = "closeSocket" /\ fd' = fd + 1 /\ who' = "end"
    /\ UNCHANGED <<halves, peerClosed, incoming, toCome, sentEnd, other>>
Half(who, other) == GiveBack(who, other) \/ CloseSocket(who, other)

Next ==
    \/ PeerSends \/ PeerCloses \/ StartRead \/ ReadReturns \/ StopReading
    \/ StartWrite \/ WriteReturns \/ ShutdownSend \/ Half(read, write) \/ Half(write, read)
\* The other side closes once we are done writing. Our tasks close in the end.
Spec == Init /\ [][Next]_vars /\ WF_vars(sentEnd /\ PeerCloses) /\ WF_vars(ReadReturns)
             /\ SF_vars(StopReading) /\ WF_vars(WriteReturns) /\ SF_vars(ShutdownSend)
             /\ WF_vars(Half(read, write)) /\ WF_vars(Half(write, read))

UsesDescriptor == read \in {"idle", "wait"} \/ write \in {"idle", "busy"}
Safe == fd <= 1 /\ (UsesDescriptor => fd = 0)

\* Nobody waits forever, and the descriptor is closed.
Ends == <>[](read = "end" /\ write = "end" /\ fd = 1)
=============================================================================
