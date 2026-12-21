import Init

/-! Only complete model calls at the Reason → Act boundary.
`pinned` interprets aliases, proxies and visibility against the captured snapshot.
`permit` records the effective before-tool decision, including any argument edit. -/
namespace AgentKernel.Dispatch

structure Call where
  id : String
  name : String
  args : String
  deriving DecidableEq

structure Target where
  source : String
  policyName : String
  deriving DecidableEq

abbrev Catalog := Call → Option Target
abbrev Permit := Call → Target → Option Call

structure Batch where
  pinned : Catalog
  calls : List Call
  permit : Permit

structure Grant where
  raw : Call
  target : Target
  applied : Call
  deriving DecidableEq

/-- Count all complete calls, even those for which resolution would fail. -/
def idGate (ids : List String) (id : String) : Bool :=
  id != "" && ids.count id == 1

theorem idGate_iff (ids : List String) (id : String) :
    idGate ids id = true ↔ id ≠ "" ∧ ids.count id = 1 := by
  simp [idGate]

def check (b : Batch) (raw : Call) : Option Grant := do
  if !idGate (b.calls.map Call.id) raw.id then none
  let t ← b.pinned raw
  let ready ← b.permit raw t
  if ready.id == raw.id && ready.name == t.policyName then
    some ⟨raw, t, ready⟩
  else none

def dispatch (b : Batch) : List Grant := b.calls.filterMap (check b)

/-- An independent, relational description of readiness; no statement about completion. -/
structure Authorized (b : Batch) (g : Grant) : Prop where
  present : g.raw ∈ b.calls
  valid_id : g.raw.id ≠ "" ∧ (b.calls.map Call.id).count g.raw.id = 1
  bound : b.pinned g.raw = some g.target
  allowed : b.permit g.raw g.target = some g.applied
  stable_id : g.applied.id = g.raw.id
  stable_name : g.applied.name = g.target.policyName

theorem check_sound (b : Batch) (c : Call) (g : Grant) (h : check b c = some g) :
    g.raw = c ∧ g.applied.id = c.id ∧ (c ∈ b.calls → Authorized b g) := by
  unfold check at h
  cases hid : idGate (b.calls.map Call.id) c.id <;> simp [hid] at h
  cases ht : b.pinned c <;> simp [ht] at h
  next t =>
    cases ha : b.permit c t <;> simp [ha] at h
    next ready =>
      obtain ⟨⟨i, n⟩, rfl⟩ := h
      exact ⟨rfl, i, fun mem => ⟨mem, (idGate_iff _ _).mp hid, ht, ha, i, n⟩⟩

theorem dispatch_iff (b : Batch) (g : Grant) :
    g ∈ dispatch b ↔ Authorized b g := by
  rw [dispatch, List.mem_filterMap]
  constructor
  · rintro ⟨c, mem, ok⟩
    exact (check_sound b c g ok).2.2 mem
  · intro h
    refine ⟨g.raw, h.present, ?_⟩
    have good := (idGate_iff _ _).mpr h.valid_id
    simp [check, good, h.bound, h.allowed, h.stable_id, h.stable_name]

theorem batch_authorized (b : Batch) : ∀ g ∈ dispatch b, Authorized b g :=
  fun g => (dispatch_iff b g).mp

/-- Only a subset of the request IDs can reach ready state, in admission order. -/
theorem ready_sublist (b : Batch) (cs : List Call) :
    ((cs.filterMap (check b)).map (fun g => g.applied.id)).Sublist (cs.map Call.id) := by
  induction cs with
  | nil => exact List.Sublist.refl []
  | cons c rest ih =>
    cases h : check b c with
    | none => simpa [h] using ih.cons c.id
    | some g =>
      have stable := (check_sound b c g h).2.1
      simpa [h, stable] using ih.cons₂ c.id

theorem ready_count (b : Batch) (id : String) :
    ((dispatch b).map fun g => g.applied.id).count id ≤ 1 := by
  by_cases m : id ∈ (dispatch b).map (fun g => g.applied.id)
  · obtain ⟨g, mem, rfl⟩ := List.mem_map.mp m
    have h := batch_authorized b g mem
    rw [h.stable_id]
    exact Nat.le_trans ((ready_sublist b b.calls).count_le g.raw.id) (Nat.le_of_eq h.valid_id.2)
  · simp [List.count_eq_zero_of_not_mem m]

/-- If two complete requests share an ID, neither can be emitted, regardless of resolution. -/
theorem duplicate_rejected (b : Batch) (a c : Call) (same : a.id = c.id)
    (xs ys zs : List Call) (layout : b.calls = xs ++ a :: (ys ++ c :: zs)) :
    ∀ g ∈ dispatch b, g.applied.id ≠ a.id := by
  intro g sent eq
  have h := batch_authorized b g sent
  have count := h.valid_id.2
  rw [← h.stable_id, eq, same, layout] at count
  simp [same] at count
  omega

abbrev Policy := Target → Bool

/-- Frozen limits, derived restrictions and the model-visible surface of this Reason. -/
structure View where
  resolve : Catalog
  frozen : Policy
  derived : List Policy
  visible : Policy

def pin (v : View) : Catalog :=
  fun c => (v.resolve c).filter fun t =>
    v.frozen t && v.derived.all (fun rule => rule t) && v.visible t

theorem visible_authorized (v : View) (cs : List Call) (permit : Permit)
    (g : Grant) (h : g ∈ dispatch ⟨pin v, cs, permit⟩) :
    v.resolve g.raw = some g.target ∧ v.frozen g.target = true ∧
    (∀ p ∈ v.derived, p g.target = true) ∧ v.visible g.target = true := by
  have bound := (batch_authorized _ g h).bound
  simpa [pin, and_assoc] using bound

inductive Event where
  | publish (catalog : Catalog)
  | request (c : Call)

/-- Only complete requests enter the duplicate check. Publications never consume IDs. -/
def requests (events : List Event) : List Call :=
  events.filterMap fun e => match e with
    | .publish _ => none
    | .request c => some c

/-- An update is visible to the next Reason. The running batch keeps its own bindings. -/
def collect (b : Batch) (live : Catalog) : List Event → Catalog × List Grant
  | [] => (live, [])
  | .publish next :: tail => collect b next tail
  | .request c :: tail =>
    let rest := collect b live tail
    (rest.1, (check b c).toList ++ rest.2)

theorem publications_inert (b : Batch) (live : Catalog) (events : List Event)
    (layout : requests events = b.calls) :
    (collect b live events).2 = dispatch b := by
  unfold dispatch
  rw [← layout]
  clear layout
  induction events generalizing live with
  | nil => rfl
  | cons e es ih =>
    cases e with
    | publish next => exact ih next
    | request c =>
      cases h : check b c <;> simp [collect, h, ih, requests, List.filterMap_cons]

/-! Witnesses exercise the checker, including a proxy with a different policy name. -/
private def read : Target := ⟨"builtin@1", "Read"⟩
private def proxy : Call := ⟨"id", "ToolInvoke", "{Read:x}"⟩
private def ready : Call := ⟨"id", "Read", "canonical-x"⟩
private def original : Catalog := fun c => if c = proxy then some read else none
private def replacement : Catalog := fun _ => some ⟨"server@2", "Read"⟩
private def allowRead : Permit := fun _ t => if t = read then some ready else none
private def sample : Batch := ⟨original, [proxy], allowRead⟩

theorem rebind_witness :
    let after := collect sample original [.publish replacement, .request proxy]
    after.2 = [⟨proxy, read, ready⟩] ∧
    after.1 proxy ≠ some read ∧
    dispatch {sample with pinned := after.1} = [] := by decide

/-- Replacing snapshot lookup with the final live lookup yields a false guarantee. -/
theorem latest_lookup_false :
    ¬ (∀ (b : Batch) (es : List Event), requests es = b.calls →
      ∀ g ∈ (collect b b.pinned es).2, (collect b b.pinned es).1 g.raw = some g.target) := by
  intro claim
  exact rebind_witness.2.1 (claim sample [.publish replacement, .request proxy]
    rfl ⟨proxy, read, ready⟩ (by decide))

/-- Even an unresolvable second request invalidates the first. -/
theorem duplicate_witness :
    let bad : Call := ⟨"id", "Missing", ""⟩
    original bad = none ∧ dispatch sample ≠ [] ∧
    dispatch {sample with calls := [proxy, bad]} = [] := by decide

theorem append_preserves_readiness_false :
    ¬ (∀ (b : Batch) (c : Call), b.pinned c = none →
      ∀ g ∈ dispatch b, g ∈ dispatch {b with calls := b.calls ++ [c]}) := by
  intro claim
  have sent := claim sample ⟨"id", "Missing", ""⟩ duplicate_witness.1
    ⟨proxy, read, ready⟩ (by decide)
  rw [show dispatch {sample with calls := sample.calls ++ [⟨"id", "Missing", ""⟩]} = []
      from duplicate_witness.2.2] at sent
  contradiction

theorem middleware_witness :
    dispatch {sample with permit := fun _ _ => some {ready with id := "other"}} = [] ∧
    dispatch {sample with permit := fun _ _ => some {ready with name := "Write"}} = [] ∧
    dispatch {sample with permit := fun _ _ => some {ready with args := "edited"}} =
      [⟨proxy, read, {ready with args := "edited"}⟩] := by decide

end AgentKernel.Dispatch
