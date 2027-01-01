------------------------------- MODULE Deque --------------------------------
(* The queue of a worker, from which the others steal: deque_push(),           *)
(* deque_pop(), deque_steal() and deque_grow() in crates/runtime/src/          *)
(* scheduler.c. The owner's writes reach the thieves later, but in order, as   *)
(* on x86: `delayed` holds them.                                               *)
(*                                                                             *)
(* Left out: ARM, where they may also arrive out of order, and freeing the old *)
(* arrays: the C code never does.                                              *)
EXTENDS Integers, Sequences

CONSTANTS
    Thieves, Items,
    Cap,        \* length of the first array, a power of 2
    NoFence     \* TRUE brings a bug in: pop reads top before the others see bottom

VARIABLES
    top, bottom, array,     \* what the thieves see; array: which one is in use
    slots,      \* slots[a][i]: array a holds Cap * 2^(a-1) items, 0 is none
    delayed,    \* the owner's writes on their way: <<"bottom", n>>, <<"array", a>>, <<"slot", a, i, v>>
    b, a, own,  \* the owner's own view of bottom, array and its slots
    next,       \* the next item to push
    t,          \* the owner's copy of top
    pc,         \* of the owner
    th,         \* per thief: what it does next, and what it has read
    taken       \* how often each item was taken

vars == <<top, bottom, array, slots, delayed, b, a, own, next, t, pc, th, taken>>
Size(n) == Cap * (2 ^ (n - 1))
Arrays == 1..3
At(i, n) == i % Size(n)
None == [pc |-> "top", t |-> 0, b |-> 0, a |-> 1, v |-> 0]

Init ==
    /\ top = 0 /\ bottom = 0 /\ array = 1 /\ delayed = <<>>
    /\ slots = [n \in Arrays |-> [i \in 0..(Size(n) - 1) |-> 0]]
    /\ b = 0 /\ a = 1 /\ own = slots[1] /\ next = 1 /\ t = 0 /\ pc = "idle"
    /\ th = [x \in Thieves |-> None] /\ taken = [i \in 0..Items |-> 0]

Took(v) == taken' = [taken EXCEPT ![v] = @ + 1]

Arrive ==       \* the oldest write reaches the memory
    /\ delayed # <<>> /\ delayed' = Tail(delayed)
    /\ LET w == Head(delayed) IN
       /\ bottom' = IF w[1] = "bottom" THEN w[2] ELSE bottom
       /\ array' = IF w[1] = "array" THEN w[2] ELSE array
       /\ slots' = IF w[1] = "slot" THEN [slots EXCEPT ![w[2]][w[3]] = w[4]] ELSE slots
    /\ UNCHANGED <<top, b, a, own, next, t, pc, th, taken>>

--------------------------------------------------------------- (* owner *)
PushReadTop ==
    /\ pc = "idle" /\ next <= Items /\ t' = top /\ pc' = "push"
    /\ UNCHANGED <<top, bottom, array, slots, delayed, b, a, own, next, th, taken>>

Push ==
    /\ pc = "push" /\ pc' = "idle" /\ next' = next + 1 /\ b' = b + 1
    /\ LET full == b - t >= Size(a) - 1
           n == IF full THEN a + 1 ELSE a
           old == IF full THEN [i \in 0..(Size(n) - 1) |->
                        IF \E k \in t..(b - 1) : At(k, n) = i
                        THEN own[At(CHOOSE k \in t..(b - 1) : At(k, n) = i, a)] ELSE 0]
                  ELSE own
           copies == IF full THEN [k \in 1..(b - t) |-> <<"slot", n, At(t + k - 1, n), own[At(t + k - 1, a)]>>]
                             ELSE <<>>
       IN /\ a' = n /\ own' = [old EXCEPT ![At(b, n)] = next]
          /\ delayed' = delayed \o copies \o (IF full THEN <<<<"array", n>>>> ELSE <<>>)
                        \o <<<<"slot", n, At(b, n), next>>, <<"bottom", b + 1>>>>
    /\ UNCHANGED <<top, bottom, array, slots, t, th, taken>>

Pop ==
    /\ pc = "idle" /\ pc' = "fence" /\ b' = b - 1
    /\ delayed' = Append(delayed, <<"bottom", b - 1>>)
    /\ UNCHANGED <<top, bottom, array, slots, a, own, next, t, th, taken>>

PopReadTop ==   \* after the fence: every write has arrived
    /\ pc = "fence" /\ (delayed = <<>> \/ NoFence) /\ t' = top /\ pc' = "pop"
    /\ UNCHANGED <<top, bottom, array, slots, delayed, b, a, own, next, th, taken>>

PopEmpty ==     \* and nothing left to push: the owner is done
    /\ pc = "pop" /\ t > b /\ b' = b + 1 /\ delayed' = Append(delayed, <<"bottom", b + 1>>)
    /\ pc' = IF next > Items THEN "done" ELSE "idle"
    /\ UNCHANGED <<top, bottom, array, slots, a, own, next, t, th, taken>>

PopTake ==
    /\ pc = "pop" /\ t < b /\ Took(own[At(b, a)]) /\ pc' = "idle"
    /\ UNCHANGED <<top, bottom, array, slots, delayed, b, a, own, next, t, th>>

PopLast ==      \* compare-and-swap of top: it waits for the writes too
    /\ pc = "pop" /\ t = b /\ delayed = <<>>
    /\ IF top = t THEN top' = t + 1 /\ Took(own[At(b, a)]) ELSE UNCHANGED <<top, taken>>
    /\ b' = b + 1 /\ delayed' = <<<<"bottom", b + 1>>>> /\ pc' = "idle"
    /\ UNCHANGED <<bottom, array, slots, a, own, next, t, th>>

-------------------------------------------------------------- (* thieves *)
Thief(x) ==
    LET me == th[x]
        Set(r) == th' = [th EXCEPT ![x] = r]
    IN  /\ CASE me.pc = "top"    -> Set([me EXCEPT !.pc = "bottom", !.t = top]) /\ UNCHANGED <<top, taken>>
             [] me.pc = "bottom" -> Set(IF me.t >= bottom THEN None ELSE [me EXCEPT !.pc = "array"])
                                    /\ UNCHANGED <<top, taken>>
             [] me.pc = "array"  -> Set([me EXCEPT !.pc = "slot", !.a = array]) /\ UNCHANGED <<top, taken>>
             [] me.pc = "slot"   -> Set([me EXCEPT !.pc = "swap", !.v = slots[me.a][At(me.t, me.a)]])
                                    /\ UNCHANGED <<top, taken>>
             [] me.pc = "swap"   -> /\ Set(None)
                                    /\ IF top = me.t THEN top' = top + 1 /\ Took(me.v)
                                                     ELSE UNCHANGED <<top, taken>>
        /\ UNCHANGED <<bottom, array, slots, delayed, b, a, own, next, t, pc>>

Next == Arrive \/ PushReadTop \/ Push \/ Pop \/ PopReadTop \/ PopEmpty \/ PopTake \/ PopLast
        \/ \E x \in Thieves : Thief(x)
Spec == Init /\ [][Next]_vars

TakenOnce == taken[0] = 0 /\ \A i \in 1..Items : taken[i] <= 1
NoneLost == pc = "done" => \A i \in 1..Items : taken[i] = 1
Safe == TakenOnce /\ NoneLost
=============================================================================
