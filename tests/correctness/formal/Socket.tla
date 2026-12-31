------------------------------- MODULE Socket -------------------------------
(* Who may use a socket's descriptor, and when it is closed: Socket__split(),  *)
(* ReadSocket__into_chan(), the reader task, ReadSocket__close(),              *)
(* WriteSocket__close(), Socket__close() and socket_unref() in                 *)
(* crates/runtime/src/ty_net.c. The two halves belong to different tasks.      *)
(*                                                                             *)
(* Left out: data. The other side may send, stop sending, or do nothing.       *)
EXTENDS Naturals

CONSTANTS
    Room,               \* chunks that fit in the channel
    Chunks,             \* chunks that the other side sends at most
    UncountedReader     \* TRUE brings a bug in: the reader does not count as a user

VARIABLES
    halves, refs,       \* half_count and refs of the TySocket
    fd,                 \* how often it was closed
    ended,              \* reads return 0: ty_sock_stop_reads(), or the other side is done
    incoming,           \* chunks that wait in the socket
    toCome,
    chan, chanClosed,   \* chunks in the channel
    read, write,        \* the tasks that own the halves
    reader              \* the reader task

vars == <<halves, refs, fd, ended, incoming, toCome, chan, chanClosed, read, write, reader>>

Init ==
    /\ halves = 2 /\ refs = 1 /\ fd = 0 /\ ended = FALSE /\ incoming = 0 /\ toCome = Chunks
    /\ chan = 0 /\ chanClosed = FALSE /\ read = "start" /\ write = "write" /\ reader = "none"

PeerSends ==
    /\ toCome > 0 /\ ~ended /\ toCome' = toCome - 1 /\ incoming' = incoming + 1
    /\ UNCHANGED <<halves, refs, fd, ended, chan, chanClosed, read, write, reader>>
PeerEnds ==
    /\ ~ended /\ ended' = TRUE /\ UNCHANGED <<halves, refs, fd, incoming, toCome, chan, chanClosed, read, write, reader>>

Unref == refs' = refs - 1 /\ fd' = IF refs = 1 THEN fd + 1 ELSE fd

IntoChan ==
    /\ read = "start" /\ read' = "receive" /\ reader' = "read"
    /\ refs' = IF UncountedReader THEN refs ELSE refs + 1
    /\ UNCHANGED <<halves, fd, ended, incoming, toCome, chan, chanClosed, write>>
Receive ==      \* until it has enough
    /\ read = "receive" /\ chan > 0 /\ chan' = chan - 1
    /\ UNCHANGED <<halves, refs, fd, ended, incoming, toCome, chanClosed, read, write, reader>>
ReadHalfDone ==
    /\ read \in {"start", "receive"} /\ read' = "close"
    /\ UNCHANGED <<halves, refs, fd, ended, incoming, toCome, chan, chanClosed, write, reader>>
ShutdownSend == \* uses the descriptor before it gives its half back
    /\ write = "write" /\ write' = "close"
    /\ UNCHANGED <<halves, refs, fd, ended, incoming, toCome, chan, chanClosed, read, reader>>

\* The last half to close ends the reader's waits, then drops the program's use.
GiveBack(who, other) ==
    /\ halves' = halves - 1 /\ who' = IF halves = 1 THEN "stopReads" ELSE "end"
    /\ UNCHANGED <<refs, fd, ended, incoming, toCome, chan, chanClosed, other, reader>>
StopReads(who, other) ==
    /\ who' = "closeChan" /\ ended' = (ended \/ reader # "none")
    /\ UNCHANGED <<halves, refs, fd, incoming, toCome, chan, chanClosed, other, reader>>
CloseChan(who, other) ==
    /\ who' = "unref" /\ chanClosed' = (chanClosed \/ reader # "none")
    /\ UNCHANGED <<halves, refs, fd, ended, incoming, toCome, chan, other, reader>>
Drop(who, other) ==
    /\ who' = "end" /\ Unref
    /\ UNCHANGED <<halves, ended, incoming, toCome, chan, chanClosed, other, reader>>
Half(who, other) ==
    CASE who = "close"     -> GiveBack(who, other)
      [] who = "stopReads" -> StopReads(who, other)
      [] who = "closeChan" -> CloseChan(who, other)
      [] who = "unref"     -> Drop(who, other)
      [] OTHER             -> FALSE

ReaderReads ==  \* waits while there is nothing
    /\ reader = "read" /\ (incoming > 0 \/ ended)
    /\ IF incoming > 0 THEN incoming' = incoming - 1 /\ reader' = "send"
                       ELSE UNCHANGED incoming /\ reader' = "finish"
    /\ UNCHANGED <<halves, refs, fd, ended, toCome, chan, chanClosed, read, write>>
ReaderSends ==  \* waits while the channel is full
    /\ reader = "send" /\ (chan < Room \/ chanClosed)
    /\ IF chanClosed THEN UNCHANGED chan /\ reader' = "finish" ELSE chan' = chan + 1 /\ reader' = "read"
    /\ UNCHANGED <<halves, refs, fd, ended, incoming, toCome, chanClosed, read, write>>
ReaderEnds ==
    /\ reader = "finish" /\ reader' = "end" /\ chanClosed' = TRUE
    /\ IF UncountedReader THEN UNCHANGED <<refs, fd>> ELSE Unref
    /\ UNCHANGED <<halves, ended, incoming, toCome, chan, read, write>>

ReadTask == IntoChan \/ Receive \/ ReadHalfDone \/ Half(read, write)
WriteTask == ShutdownSend \/ Half(write, read)
ReaderTask == ReaderReads \/ ReaderSends \/ ReaderEnds
Next == PeerSends \/ PeerEnds \/ ReadTask \/ WriteTask \/ ReaderTask
\* The other side owes us nothing. Our tasks do close their halves in the end.
Spec == Init /\ [][Next]_vars /\ WF_vars(ReadHalfDone) /\ WF_vars(Half(read, write))
             /\ WF_vars(WriteTask) /\ WF_vars(ReaderTask)

UsesDescriptor ==
    \/ reader \in {"read", "send"} \/ write \in {"write", "stopReads"} \/ read \in {"start", "stopReads"}
Safe == fd <= 1 /\ (UsesDescriptor => fd = 0)

\* Everything ends, and the descriptor is closed.
Ends == <>[](read = "end" /\ write = "end" /\ reader \in {"none", "end"} /\ fd = 1)
=============================================================================
