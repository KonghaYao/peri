import AgentKernel.Round

/-! H27.4. A counterexample for the current MQ projection, then a separate
candidate protocol. No extra cold transition is assumed in AgentKernel.Core. -/
namespace H27.Rebuild
open AgentKernel

def keep : Nat → Bool := fun _ => false

def base : Joint.Session := ⟨4, Delivery.empty, Mailbox.empty⟩

def incoming : List Delivery.Event :=
  [.tx 7 (.enqueue ⟨4, 88, 0, .terminal⟩ 1) false, .tx 7 (.receive 4 1 false) true]

def answer : Joint.Answer := ⟨⟨fun _ => none, [], fun _ _ => none⟩, 3, [7], [7]⟩

/-- Same terminal delivery, one ordinary RCRA round, two barrier outcomes. -/
def sample (ok : Bool) : Core.Segment :=
  ⟨1, ⟨.receive, 1, 1⟩, none, Round.events base keep incoming answer ok,
    [(answer.batch, Dispatch.dispatch answer.batch)]⟩

theorem valid (ok : Bool) : Core.Valid 4 keep Delivery.empty (sample ok) := by
  have init := Joint.Trace.start (b := 1) (retire := keep) (base := base)
  have put := Joint.Trace.transaction init (.inl rfl) 7 (.enqueue ⟨4, 88, 0, .terminal⟩ 1) false
  have got := Joint.Trace.transaction put (.inl rfl) 7 (.receive 4 1 false) true
  exact Round.advance got (by decide) answer ok

def count (s : Core.Segment) :=
  Mailbox.confirmations keep Mailbox.empty (Delivery.log 4 Delivery.empty s.events) 7

theorem indistinguishable :
    (sample false).after Delivery.empty = (sample true).after Delivery.empty ∧
    (sample false).control = (sample true).control ∧
    Delivery.hist ((sample false).after Delivery.empty) 7 = 1 ∧
    count (sample false) = 0 ∧ count (sample true) = 1 := ⟨rfl, rfl, rfl, rfl, rfl⟩

theorem cut :
    Core.outstanding 4 7 keep Delivery.empty [sample false] = 1 ∧
    Core.outstanding 4 7 keep Delivery.empty [sample true] = 0 := ⟨rfl, rfl⟩

/-- The projection omits response evidence. This says nothing about a richer
query over the full transcript or a durable causal link to the response. -/
theorem no_detector :
    ¬ ∃ g : Delivery.Store → Bool, ∀ s, Core.Valid 4 keep Delivery.empty s →
      Delivery.hist (s.after Delivery.empty) 7 = 1 →
      (g (s.after Delivery.empty) = true ↔ count s = 0) := by
  rintro ⟨g, must⟩
  have need := (must (sample false) (valid false) rfl).mpr rfl
  have wrong := (must (sample true) (valid true) rfl).mp need
  exact Nat.noConfusion (show 1 = 0 from wrong)

/-- Without rebuilding, retained history excludes even one more hot
confirmation along any valid sequence of cold starts. -/
theorem cold_gap {owner d retire q xs} (chain : Core.Chain owner retire q xs)
    (stored : Delivery.hist q d = 1) :
    Delivery.coldTotals owner d retire q (xs.map Core.Segment.events) = 0 ∧
    Core.outstanding owner d retire q xs = 0 := by
  have bound := (Core.stable chain d).2
  omega

/-! Candidate only. Fix a terminal delivery key within one owner. Install a
pending bit atomically at its first durable handoff. Each attempt starts with
an empty hot mailbox. A serialized transaction rechecks pending and commits
the linked response and clear together. No new handoff for this key. -/
structure Attempt where
  authorized : Bool
  durable : Bool
  number : Nat
  snapshot : List Nat
  projected : List Nat

def fresh (d : Nat) : Mailbox.State := Mailbox.step keep Mailbox.empty (.receive d)

/-- Would this cold attempt be able to cover d if it were still pending? -/
def ready (d : Nat) (a : Attempt) : Bool :=
  let s := fresh d
  let r := Mailbox.receipt s a.number a.snapshot a.projected
  a.authorized && a.durable && Mailbox.confirms (Mailbox.step keep s (.capture r)) (.act r true) d

def Eligible (d : Nat) (a : Attempt) : Prop :=
  a.authorized = true ∧ a.durable = true ∧ d ∈ a.snapshot ∧ d ∈ a.projected

theorem ready_iff (d a) : ready d a = true ↔ Eligible d a := by
  have cover := Mailbox.fresh_commit keep (fresh d) a.number a.snapshot a.projected d
  have live : (fresh d d).phase.live = true := by
    simp [fresh, Mailbox.step, Mailbox.empty, Mailbox.Phase.live]
  simp only [ready, Bool.and_eq_true, cover, live, and_true, Eligible, and_assoc]

def ack (d : Nat) (due : Bool) (a : Attempt) := due && ready d a

def remain (d : Nat) (due : Bool) (a : Attempt) := due && !ready d a

def pending (d : Nat) (due : Bool) (xs : List Attempt) := xs.foldl (remain d) due

def wins (d : Nat) : Bool → List Attempt → Nat
  | _, [] => 0
  | due, a :: xs => (ack d due a).toNat + wins d (remain d due a) xs

theorem balance (d due xs) :
    wins d due xs + (pending d due xs).toNat = due.toNat := by
  induction xs generalizing due with
  | nil => simp [wins, pending]
  | cons a xs ih =>
    change (ack d due a).toNat + wins d (remain d due a) xs +
      (pending d (remain d due a) xs).toNat = due.toNat
    rw [Nat.add_assoc, ih]
    cases due <;> cases h : ready d a <;> simp [ack, remain, h]

theorem at_most_one (d due xs) : wins d due xs ≤ 1 := by
  have b := balance d due xs
  cases due <;> simp at b <;> omega

theorem still_due (d due xs) :
    pending d due xs = true ↔ due = true ∧ ∀ a ∈ xs, ¬ Eligible d a := by
  induction xs generalizing due with
  | nil => simp [pending]
  | cons a xs ih =>
    change pending d (remain d due a) xs = true ↔ _
    rw [ih]
    simp [remain, ← ready_iff, and_assoc]

theorem once_iff (d xs) : wins d true xs = 1 ↔ ∃ a ∈ xs, Eligible d a := by
  have b := balance d true xs
  have p : pending d true xs = true ↔ ¬ ∃ a ∈ xs, Eligible d a := by
    simp [still_due]
  rw [← Classical.not_not (a := ∃ a ∈ xs, Eligible d a), ← p]
  cases h : pending d true xs <;> simp [h] at b ⊢ <;> omega

/-- A single usable opportunity suffices even with an arbitrary prefix of
failures and arbitrary retries after it. No bound on the number of calls. -/
theorem eventually_once (d : Nat) (stream : Nat → Attempt) (i : Nat)
    (ok : Eligible d (stream i)) :
    ∀ n > i, wins d true ((List.range n).map stream) = 1 := by
  intro n lt
  exact (once_iff _ _).mpr ⟨stream i, List.mem_map.mpr ⟨i, List.mem_range.mpr lt, rfl⟩, ok⟩

/-- Apply the proposed durable marker at the original handoff, *before* the
two runs diverge. The first barrier and all later restarts share one credit. -/
def first (ok : Bool) : Attempt :=
  ⟨true, ok, answer.attempt, answer.snapshot, answer.projected⟩

theorem repaired (ok : Bool) (xs : List Attempt) :
    let due := remain 7 true (first ok)
    count (sample ok) + wins 7 due xs + (pending 7 due xs).toNat = 1 := by
  intro due
  rw [Nat.add_assoc, balance]
  cases ok <;> rfl

/-- Without atomicity, a crash can leave an old true bit after a committed
response, or a premature false bit after a failed response. -/
theorem split_cut :
    count (sample true) + wins 7 true [first true] = 2 ∧
    count (sample false) + wins 7 false [first true] = 0 ∧
    wins 7 true [first true, first true] = 1 := ⟨rfl, rfl, rfl⟩

end H27.Rebuild
