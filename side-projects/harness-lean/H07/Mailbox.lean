import Init

/-! H07.2. A single mailbox, after canonical delivery. A receipt is checked as
a batch. Ordinary deliveries retain a tombstone. For retired monitor alerts,
H07.Delivery derives the bound from the upstream MQ and durable history. See Mailbox.md for the abstraction. -/

namespace H07.Mailbox

inductive Phase where
  | missing
  | ready
  | flight (attempt : Nat)
  | blocked
  | suspended
  | covered
  deriving DecidableEq, Repr

def Phase.live : Phase → Bool
  | .missing | .covered => false
  | _ => true

structure Entry where
  phase : Phase
  raw : Bool  -- original entry in the active transcript, not a mailbox reference
  deriving DecidableEq, Repr

abbrev State := Nat → Entry

def empty : State := fun _ => ⟨.missing, false⟩

structure Receipt where
  attempt : Nat
  ids : List Nat

/-- Request IDs serve diagnostics. Coverage checks the attempt and the live phase. -/
def Receipt.valid (r : Receipt) (s : State) : Bool :=
  r.ids.all fun d => !(s d).phase.live || decide ((s d).phase = .flight r.attempt)

/-- Snapshot membership, actual projection and a second liveness check at capture. -/
def receipt (s : State) (attempt : Nat) (snapshot projected : List Nat) : Receipt :=
  ⟨attempt, snapshot.filter fun d => projected.contains d && (s d).phase.live⟩

inductive Event where
  | receive (d : Nat)
  | capture (r : Receipt)
  | act (r : Receipt) (committed : Bool)
  | full
  | block
  | suspend
  | resume

/-- One bit per delivery, including for a receipt with repeated IDs. -/
def confirms (s : State) (e : Event) (d : Nat) : Bool :=
  match e with
  | .act r ok => ok && r.valid s && r.ids.contains d && (s d).phase.live
  | _ => false

/-- Ignore duplicate or conflicting receipts at the level of mailbox ownership.
A failed barrier's blocking effect can be represented by an additional block event. -/
def step (retire : Nat → Bool) (s : State) (e : Event) : State := fun d =>
  let x := s d
  match e with
  | .receive key =>
      if key = d ∧ x.phase = .missing then ⟨.ready, true⟩ else x
  | .capture r =>
      if d ∈ r.ids ∧ x.phase.live then { x with phase := .flight r.attempt } else x
  | .act r ok =>
      if confirms s (.act r ok) d then
        { x with phase := if retire d then .missing else .covered }
      else x
  | .full => { x with raw := x.raw && x.phase.live }
  | .block =>
      match x.phase with
      | .ready | .flight _ => { x with phase := .blocked }
      | _ => x
  | .suspend => if x.phase.live then { x with phase := .suspended } else x
  | .resume =>
      match x.phase with
      | .blocked | .suspended => { x with phase := .ready }
      | _ => x

def confirmations (retire : Nat → Bool) (s : State) (events : List Event) (d : Nat) : Nat :=
  match events with
  | [] => 0
  | e :: es => (confirms s e d).toNat + confirmations retire (step retire s e) es d

theorem valid_iff (r : Receipt) (s : State) :
    r.valid s = true ↔
    ∀ d ∈ r.ids, (s d).phase.live = true → (s d).phase = .flight r.attempt := by
  simp only [Receipt.valid, List.all_eq_true, Bool.or_eq_true, Bool.not_eq_true', decide_eq_true_eq]
  constructor
  · intro h d mem live
    exact (h d mem).resolve_left (by simp [live])
  · intro h d mem
    cases live : (s d).phase.live with
    | false => exact Or.inl rfl
    | true => exact Or.inr (h d mem live)

theorem stale_rejects_all (retire : Nat → Bool) (s : State) (r : Receipt) (ok : Bool)
    (d : Nat) (mem : d ∈ r.ids) (live : (s d).phase.live = true)
    (stale : (s d).phase ≠ .flight r.attempt) :
    step retire s (.act r ok) = s := by
  have bad : r.valid s ≠ true := fun h => stale ((valid_iff r s).mp h d mem live)
  funext k
  simp [step, confirms, bad]

theorem requires_projection (start current : State) (a : Nat) (snapshot projected : List Nat)
    (ok : Bool) (d : Nat)
    (hit : confirms current (.act (receipt start a snapshot projected) ok) d = true) :
    ok = true ∧ d ∈ snapshot ∧ d ∈ projected ∧
    (start d).phase.live = true ∧ (current d).phase = .flight a := by
  simp only [confirms, Bool.and_eq_true, List.contains_iff_mem] at hit
  obtain ⟨⟨⟨committed, valid⟩, mem⟩, live⟩ := hit
  have same := (valid_iff _ _).mp valid d mem live
  simp [receipt] at mem
  exact ⟨committed, mem.1, mem.2.1, mem.2.2, same⟩

/-- A fresh, committed response covers every included ID and no other ID. -/
theorem fresh_commit (retire : Nat → Bool) (s : State) (a : Nat)
    (snapshot projected : List Nat) (d : Nat) :
    let r := receipt s a snapshot projected
    confirms (step retire s (.capture r)) (.act r true) d = true ↔
      d ∈ snapshot ∧ d ∈ projected ∧ (s d).phase.live = true := by
  intro r
  have valid : r.valid (step retire s (.capture r)) = true := by
    apply (valid_iff _ _).mpr
    intro k mem _
    have live := (List.mem_filter.mp mem).2
    simp [step, mem, (Bool.and_eq_true_iff.mp live).2]
  have inc : d ∈ r.ids ↔ d ∈ snapshot ∧ d ∈ projected ∧ (s d).phase.live = true := by
    simp [r, receipt]
  rw [← inc]
  simp [confirms, valid]
  intro mem
  simp [step, mem, (inc.mp mem).2.2]
  rfl

/-- New canonical admissions, excluding duplicates while the ID is still recorded. -/
def admits (s : State) (e : Event) (d : Nat) : Bool :=
  match e with
  | .receive key => decide (key = d ∧ (s d).phase = .missing)
  | _ => false

def admissions (retire : Nat → Bool) (s : State) (events : List Event) (d : Nat) : Nat :=
  match events with
  | [] => 0
  | e :: es => (admits s e d).toNat + admissions retire (step retire s e) es d

theorem step_balance (retire : Nat → Bool) (s : State) (e : Event) (d : Nat) :
    (confirms s e d).toNat + (step retire s e d).phase.live.toNat =
    (s d).phase.live.toNat + (admits s e d).toNat := by
  cases e with
  | receive key =>
    by_cases h : key = d ∧ (s d).phase = .missing
    · simp [confirms, step, admits, h.1, h.2, Phase.live]
    · simp [confirms, step, admits, h]
  | capture r =>
    by_cases h : d ∈ r.ids ∧ (s d).phase.live = true
    · simp [confirms, step, admits, h.1, h.2] <;> rfl
    · simp [confirms, step, admits, h]
  | act r ok =>
    cases hit : confirms s (.act r ok) d with
    | false => simp [step, admits, hit]
    | true =>
      have live : (s d).phase.live = true := (Bool.and_eq_true_iff.mp hit).2
      cases flag : retire d <;> simp [step, admits, hit, flag, live] <;> rfl
  | full => simp [step, confirms, admits]
  | block | suspend | resume =>
    cases p : (s d).phase <;> simp [step, admits, confirms, p, Phase.live]

/-- Every admitted responsibility is either still protected or has been confirmed. -/
theorem balance (retire : Nat → Bool) (s : State) (events : List Event) (d : Nat) :
    confirmations retire s events d + (events.foldl (step retire) s d).phase.live.toNat =
    (s d).phase.live.toNat + admissions retire s events d := by
  induction events generalizing s with
  | nil => simp [confirmations, admissions]
  | cons e es ih =>
    simp only [confirmations, admissions, List.foldl_cons]
    have one := step_balance retire s e d
    have rest := ih (step retire s e)
    omega

/-- H07.Delivery derives the upstream bound from the queue and history.
It allows repeated arrival messages that do not recreate a responsibility. -/
theorem single_admission (retire : Nat → Bool) (events : List Event) (d : Nat)
    (once : admissions retire empty events d ≤ 1) :
    confirmations retire empty events d ≤ 1 := by
  have law := balance retire empty events d
  simp [empty, Phase.live] at law
  omega

def handoffs (events : List Event) : List Nat :=
  events.filterMap fun e => match e with
  | .receive d => some d
  | _ => none

theorem admissions_le_handoffs (retire : Nat → Bool) (s : State) (events : List Event)
    (d : Nat) : admissions retire s events d ≤ (handoffs events).count d := by
  induction events generalizing s with
  | nil => simp [admissions]
  | cons e es ih =>
    have rest := ih (step retire s e)
    rw [admissions]
    cases e with
    | receive key =>
      simp only [handoffs, List.filterMap_cons, List.count_cons, admits] at *
      by_cases eq : key = d
      · by_cases free : (s d).phase = .missing <;> simp [eq, free] at * <;> omega
      · simpa [eq] using rest
    | _ => simpa [admits, handoffs] using rest

theorem unique_handoff (retire : Nat → Bool) (events : List Event) (d : Nat)
    (unique : (handoffs events).count d ≤ 1) :
    confirmations retire empty events d ≤ 1 :=
  single_admission _ _ _ (Nat.le_trans (admissions_le_handoffs _ _ _ _) unique)

theorem covered_absorbs (retire : Nat → Bool) (s : State) (events : List Event) (d : Nat)
    (done : (s d).phase = .covered) : confirmations retire s events d = 0 := by
  induction events generalizing s with
  | nil => rfl
  | cons e es ih =>
    have stay : (step retire s e d).phase = .covered := by
      cases e <;> simp [step, done, confirms, Phase.live]
    have miss : confirms s e d = false := by
      cases e <;> simp [confirms, done, Phase.live]
    simp [confirmations, miss, ih _ stay]

/-- Ordinary deliveries require no upstream uniqueness assumption on receive events. -/
theorem retained_at_most_once (retire : Nat → Bool) (s : State) (events : List Event)
    (d : Nat) (kept : retire d = false) : confirmations retire s events d ≤ 1 := by
  induction events generalizing s with
  | nil => simp [confirmations]
  | cons e es ih =>
    cases hit : confirms s e d with
    | false => simpa [confirmations, hit] using ih (step retire s e)
    | true =>
      have done : (step retire s e d).phase = .covered := by
        cases e <;> first | cases hit | simp [step, hit, kept]
      simp [confirmations, hit, covered_absorbs _ _ es d done]

def Protected (s : State) (d : Nat) : Prop :=
  (s d).phase.live = true ∧ (s d).raw = true

theorem protect_step (retire : Nat → Bool) (s : State) (d : Nat) (e : Event)
    (initial : Protected s d) (no : confirms s e d = false) :
    Protected (step retire s e) d := by
  obtain ⟨live, raw⟩ := initial
  constructor
  · have law := step_balance retire s e d
    cases p : (step retire s e d).phase.live
    · simp [p, no, live] at law
      omega
    · rfl
  · cases e with
    | receive key =>
      simp [step, raw]
      split <;> simp [raw]
    | capture r =>
      simp [step, raw]
      split <;> simp [raw]
    | act => simp [step, no, raw]
    | full => simp [step, live, raw]
    | suspend => simp [step, live, raw]
    | block | resume => cases p : (s d).phase <;> simp [step, p, raw]

/-- Failure, re-capture, suspension, Full and handling other deliveries may interleave. -/
theorem survives (retire : Nat → Bool) (s : State) (d : Nat) (events : List Event)
    (initial : Protected s d) (no : confirmations retire s events d = 0) :
    Protected (events.foldl (step retire) s) d := by
  induction events generalizing s with
  | nil => exact initial
  | cons e es ih =>
    rw [confirmations, Nat.add_eq_zero_iff] at no
    have miss : confirms s e d = false := by
      cases h : confirms s e d
      · rfl
      · simp [h] at no
    exact ih _ (protect_step retire s d e initial miss) no.2

/-- A positive witness with duplicate IDs, an omitted projection, a failed barrier,
suspension, a stale receipt and successful retry in one run. -/
theorem retry_and_replay :
    let old : Receipt := ⟨3, [7, 7]⟩
    let fresh : Receipt := ⟨4, [7]⟩
    let ts := [Event.receive 7, .receive 8, .capture old, .act old false,
      .block, .full, .suspend, .resume, .capture fresh, .act old true, .act fresh true,
      .receive 7, .act fresh true, .full]
    let keep := fun _ : Nat => false
    confirmations keep empty ts 7 = 1 ∧
    confirmations keep empty ts 8 = 0 ∧
    ts.foldl (step keep) empty 8 = ⟨.ready, true⟩ := by
  decide

/-- Without MQ deduplication a retired monitor ID can be handed off again. -/
theorem retirement_requires_dedup :
    ¬ ∀ ts : List Event, confirmations (fun _ => true) empty ts 7 ≤ 1 := by
  intro all
  have bad := all [.receive 7, .capture ⟨1, [7]⟩, .act ⟨1, [7]⟩ true,
    .receive 7, .capture ⟨2, [7]⟩, .act ⟨2, [7]⟩ true]
  change 2 ≤ 1 at bad
  omega

end H07.Mailbox
