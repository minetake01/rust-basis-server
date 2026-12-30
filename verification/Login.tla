---- MODULE Login ----
\* How logins of one identity are admitted: `Server::admit` and `Server::begin_login` in
\* basis-transport/src/transport/login.rs, after C# `BasisDIDAuthIdentity.TryAdmit`.
EXTENDS Naturals, FiniteSets
\* All connections claim the same DID. Only Owners hold its key.
CONSTANTS Owners, Attackers, Limit, Policy
Conns == Owners \cup Attackers
VARIABLES st, why, seq, clock, handled
vars == <<st, why, seq, clock, handled>>
Adm == {c \in Conns : st[c] = "admitted"}
Pend == {c \in Conns : st[c] = "pending"}
Init == /\ st = [c \in Conns |-> "idle"] /\ why = [c \in Conns |-> "none"]
        /\ seq = [c \in Conns |-> 0] /\ clock = 0 /\ handled = {}
Refuse(c, r) == st' = [st EXCEPT ![c] = "closed"] /\ why' = [why EXCEPT ![c] = r]
Connect(c) ==
  /\ st[c] = "idle"
  /\ IF Policy = "unproven_count" /\ Cardinality(Adm \cup Pend) >= Limit
     THEN Refuse(c, "limit")
     ELSE st' = [st EXCEPT ![c] = "pending"] /\ UNCHANGED why
  /\ UNCHANGED <<seq, clock, handled>>
Oldest == CHOOSE c \in Adm : \A d \in Adm : seq[c] <= seq[d]
GoodSign(c) ==
  /\ st[c] = "pending"
  /\ c \in Owners
  /\ IF Policy = "official" /\ Cardinality(Adm) >= Limit
     THEN /\ st' = [st EXCEPT ![c] = "admitted", ![Oldest] = "closed"]
          /\ why' = [why EXCEPT ![Oldest] = "displaced"]
     ELSE st' = [st EXCEPT ![c] = "admitted"] /\ UNCHANGED why
  /\ clock' = clock + 1
  /\ seq' = [seq EXCEPT ![c] = clock + 1]
  /\ UNCHANGED handled
BadSign(c) == st[c] = "pending" /\ c \in Attackers /\ Refuse(c, "badsig") /\ UNCHANGED <<seq, clock, handled>>
Timeout(c) == st[c] = "pending" /\ Refuse(c, "timeout") /\ UNCHANGED <<seq, clock, handled>>
Leave(c) == st[c] = "admitted" /\ Refuse(c, "left") /\ UNCHANGED <<seq, clock, handled>>
App(c) == /\ st[c] = "admitted"
          /\ handled' = handled \cup {c}
          /\ UNCHANGED <<st, why, seq, clock>>
Next == \E c \in Conns : Connect(c) \/ GoodSign(c) \/ BadSign(c) \/ Timeout(c) \/ Leave(c) \/ App(c)
Spec == Init /\ [][Next]_vars /\ \A c \in Conns : WF_vars(Timeout(c))
TypeOK == /\ st \in [Conns -> {"idle","pending","admitted","closed"}]
          /\ why \in [Conns -> {"none","limit","badsig","timeout","left","displaced"}]
          /\ clock <= Cardinality(Conns) /\ handled \subseteq Conns
AtMostLimit == Cardinality(Adm) <= Limit
OnlyKeyHolders == Adm \subseteq Owners
HandledOnlyKeyHolders == handled \subseteq Owners
OwnerNotLockedOut == \A c \in Owners : why[c] # "limit"
DisplacedAreOldest == \A c, d \in Conns : (why[c] = "displaced" /\ st[d] = "admitted") => seq[c] < seq[d]
DisplacedOnlyWhenFull == [][\A c \in Conns : (why[c] # "displaced" /\ why'[c] = "displaced") => Cardinality(Adm) = Limit]_vars
LoginAdmits == [][\A c \in Conns : (seq'[c] # seq[c]) => (st'[c] = "admitted")]_vars
ReplyByProof == [][\A c \in Conns : (st[c] = "pending" /\ st'[c] = "closed") => why'[c] \in {"badsig","timeout"}]_vars
PendingEnds == \A c \in Conns : (st[c] = "pending") ~> (st[c] # "pending")
LoginNeedsChallenge == [][\A c \in Conns : (seq'[c] # seq[c]) => (st[c] = "pending")]_vars
TimeoutOnlyPending == [][\A c \in Conns : (why[c] # "timeout" /\ why'[c] = "timeout") => (st[c] = "pending")]_vars
\* Reachability witnesses: each must be VIOLATED, otherwise the model cannot take that step.
NeverLeft == \A c \in Conns : why[c] # "left"
NeverBadSig == \A c \in Conns : why[c] # "badsig"
====