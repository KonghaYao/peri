import Init

/-! H07.5.6. One preparation pass and the settlement using the very slot it
recorded. The storage reply is an observation, never an assumption of delivery. -/
namespace H07.Durable.Routing

/-- Scope has already been resolved by the store. The working query and the
later whole-tree read need not agree on membership. Config is the optional
string field after JSON decoding (no string for missing or invalid data). -/
structure Plan where
  root : String
  working : List String
  tree : List String
  board : String → Bool
  config : String → Option String

def children (p : Plan) : List String :=
  p.working.filter fun c => c != p.root && !(p.board c)

def target (raw : Option String) : Option String :=
  raw.filter (· != "")

def expected (p : Plan) (c : String) : Option String :=
  if c ∈ p.tree then (target (p.config c)).filter (p.tree.contains ·) else none

def direct (p : Plan) (receiver : String) : List String :=
  (children p).filter fun c => expected p c == some receiver

/-- Independent specification for a candidate's one-hop recipient. -/
def Address (p : Plan) (c t : String) : Prop :=
  c ∈ p.working ∧ c ≠ p.root ∧ p.board c = false ∧
  c ∈ p.tree ∧ p.config c = some t ∧ t ≠ "" ∧ t ∈ p.tree

theorem target_iff {raw : Option String} {t : String} :
    target raw = some t ↔ raw = some t ∧ t ≠ "" := by
  simp [target, Option.filter_eq_some]

theorem expected_iff {p : Plan} {c t : String} :
    expected p c = some t ↔ c ∈ p.tree ∧ p.config c = some t ∧ t ≠ "" ∧ t ∈ p.tree := by
  simp [expected, Option.ite_none_right_eq_some, Option.filter_eq_some, target_iff, and_assoc]

theorem direct_iff {p : Plan} {c t : String} :
    c ∈ direct p t ↔ Address p c t := by
  simp [direct, children, expected_iff, Address, and_assoc, and_comm, and_left_comm]

theorem direct_unique {p : Plan} {c t u : String}
    (ht : c ∈ direct p t) (hu : c ∈ direct p u) : t = u := by
  simp [direct] at ht hu
  exact Option.some.inj (ht.2.symm.trans hu.2)

/-- Reused runtimes do not acquire a fresh slot here. A missing or non-working
metadata read also gives no usable field. Ready denotes an available session
after possible concurrent assembly. At the recording point the runtime may
have disappeared, or its previous slot may still have a task binding. -/
structure Visit where
  reused : Bool
  before : Option String
  ready : Bool
  after : Option String
  admissionReady : Bool
  runtimePresent : Bool
  taskPending : Bool

def checkTarget (wanted raw : Option String) : Option String := do
  let t ← target raw
  if wanted = some t then some t else none

def choose (p : Plan) (c : String) (v : Visit) : Option String :=
  if c ∈ children p ∧ v.reused = false then do
    let _ ← checkTarget (expected p c) v.before
    if v.ready then
      let t ← checkTarget (expected p c) v.after
      if v.admissionReady ∧ v.runtimePresent ∧ v.taskPending = false then some t else none
    else none
  else none

def Eligible (p : Plan) (c : String) (v : Visit) (t : String) : Prop :=
  Address p c t ∧ v.reused = false ∧ v.before = some t ∧ v.ready = true ∧
    v.after = some t ∧ v.admissionReady = true ∧ v.runtimePresent = true ∧
    v.taskPending = false

theorem check_iff {wanted raw : Option String} {t : String} :
    checkTarget wanted raw = some t ↔ wanted = some t ∧ raw = some t ∧ t ≠ "" := by
  simp only [checkTarget, Option.bind_eq_bind, Option.bind_eq_some, Option.ite_none_right_eq_some,
    Option.some.injEq, target_iff]
  constructor
  · rintro ⟨_, h, w, rfl⟩
    exact ⟨w, h⟩
  · rintro ⟨w, h⟩
    exact ⟨t, h, w, rfl⟩

theorem choose_iff {p : Plan} {c t : String} {v : Visit} :
    choose p c v = some t ↔ Eligible p c v t := by
  simp only [choose, Option.ite_none_right_eq_some, Option.bind_eq_bind, Option.bind_eq_some, check_iff,
    Option.some.injEq]
  constructor
  · rintro ⟨⟨child, cold⟩, a, ⟨ha, pre, _⟩, ready, b, ⟨hb, post, _⟩, recorded, rfl⟩
    obtain rfl := Option.some.inj (ha.symm.trans hb)
    exact ⟨direct_iff.mp (by simp [direct, child, ha]), cold, pre, ready, post, recorded⟩
  · rintro ⟨addr, cold, pre, ready, post, recorded⟩
    have h := direct_iff.mpr addr
    simp [direct] at h
    have ne := (expected_iff.mp h.2).2.2.1
    exact ⟨⟨h.1, cold⟩, t, ⟨h.2, pre, ne⟩, ready, t, ⟨h.2, post, ne⟩, recorded, rfl⟩

structure Slot where
  parent : String
  tracked : List String
  deriving DecidableEq

def capture (p : Plan) (c : String) (v : Visit) : Option Slot :=
  (choose p c v).map fun t => ⟨t, direct p c⟩

/-- An error can include an uncertain commit. Ok may also describe a replay or
a terminal no-op. Only an explicit fresh insertion counts as such here. -/
inductive Reply where
  | inserted | otherOk | error
  deriving DecidableEq

inductive Finish where
  | earlyFailure | rejectedNotice | submit (reply : Reply)
  deriving DecidableEq

/-- Observe the recipient argument of finalize_child_terminal and the response.
A turn with an error outcome can still submit a terminal result. -/
def settle (p : Plan) (c : String) (v : Visit) (f : Finish) : Option (String × Reply) :=
  match f with
  | .earlyFailure | .rejectedNotice => none
  | .submit reply => (capture p c v).map fun d => (d.parent, reply)

theorem settle_iff {p : Plan} {c t : String} {v : Visit} {f : Finish} {r : Reply} :
    settle p c v f = some (t, r) ↔ Eligible p c v t ∧ f = .submit r := by
  cases f <;> simp [settle, capture, Option.map_eq_some, choose_iff, and_left_comm]

theorem nested {p : Plan} {c m r : String} {v w : Visit} {fc fm : Finish}
    (distinct : m ≠ r)
    (leaf : settle p c v fc = some (m, .inserted))
    (middle : settle p m w fm = some (r, .inserted)) :
    c ∈ direct p m ∧ c ∉ direct p r ∧ m ∈ direct p r ∧
      ∃ d, capture p m w = some d ∧ d.parent = r ∧ c ∈ d.tracked := by
  have hc := direct_iff.mpr (settle_iff.mp leaf).1.1
  have hm := (settle_iff.mp middle).1
  refine ⟨hc, fun h => distinct (direct_unique hc h), direct_iff.mpr hm.1, ?_⟩
  exact ⟨⟨r, direct p m⟩, by simp [capture, choose_iff.mpr hm], rfl, hc⟩

/-- One subsequent read of a tracked child's metadata, independent of Plan.
None in the read map means an unavailable read, not an idle child. -/
structure Meta where
  historical : Option String
  terminal : Bool
  working : Bool
  running : Bool
  config : Option String

def blocks (receiver : String) : Option Meta → Bool
  | none => true
  | some m =>
    if m.historical != some receiver || m.terminal || (!m.working && !m.running) then false
    else match target m.config with
      | some t => t == receiver
      | none => true

theorem blocks_iff {receiver : String} {m : Meta} :
    blocks receiver (some m) = true ↔
      m.historical = some receiver ∧ m.terminal = false ∧
      (m.working = true ∨ m.running = true) ∧
      (target m.config = some receiver ∨ target m.config = none) := by
  unfold blocks
  cases h : target m.config <;>
    simp [h, Bool.not_eq_true, Decidable.not_and_iff_or_not, and_assoc]

abbrev Slots := String → Option Slot
abbrev Reads := String → Option Meta

def waiting (slots : Slots) (reads : Reads) (p : String) : Bool :=
  match slots p with
  | none => false
  | some d => d.tracked.any fun c => blocks p (reads c)

def Edge (slots : Slots) (reads : Reads) (p c : String) : Prop :=
  ∃ d, slots p = some d ∧ c ∈ d.tracked ∧ blocks p (reads c) = true

theorem waiting_iff {slots : Slots} {reads : Reads} {p : String} :
    waiting slots reads p = true ↔ ∃ c, Edge slots reads p c := by
  cases h : slots p <;> simp [waiting, Edge, h, List.any_eq_true]

/-- A positive-length chain of automatic continuation waits. -/
inductive Chain (slots : Slots) (reads : Reads) : String → String → Prop where
  | one {p c} : Edge slots reads p c → Chain slots reads p c
  | more {p c t} : Edge slots reads p c → Chain slots reads c t → Chain slots reads p t

/-- Require a common historic tree order for the successful observations.
No order assumption is imposed on redirected completion targets. -/
def Ranked (depth : String → Nat) (reads : Reads) : Prop :=
  ∀ c m p, reads c = some m → m.historical = some p → depth p < depth c

theorem chain_increases {slots : Slots} {reads : Reads} {depth : String → Nat}
    (rank : Ranked depth reads)
    (ok : ∀ p c, Edge slots reads p c → ∃ m, reads c = some m)
    {p c : String} (h : Chain slots reads p c) : depth p < depth c := by
  have step : ∀ {x y}, Edge slots reads x y → depth x < depth y := by
    intro x y edge
    obtain ⟨m, read⟩ := ok x y edge
    obtain ⟨_, _, _, block⟩ := edge
    rw [read] at block
    exact rank y m x read (blocks_iff.mp block).1
  induction h with
  | one edge => exact step edge
  | more edge _ ih => exact Nat.lt_trans (step edge) ih

theorem no_wait_cycle {slots : Slots} {reads : Reads} {depth : String → Nat}
    (rank : Ranked depth reads)
    (ok : ∀ p c, Edge slots reads p c → ∃ m, reads c = some m)
    (p : String) : ¬ Chain slots reads p p :=
  fun h => Nat.lt_irrefl _ (chain_increases rank ok h)

/- Finite witnesses. R is idle and belongs to the whole tree. The history
used by waiting is read separately, including after a possible redirect. -/
def sample (leaf lead : String) : Plan :=
  ⟨"R", ["M", "C"], ["R", "M", "C"], fun _ => false,
   fun c => if c == "C" then some leaf else if c == "M" then some lead else none⟩

def cold (t : String) : Visit := ⟨false, some t, true, some t, true, true, false⟩

def sampleSlots (leaf lead : String) : Slots := fun c =>
  capture (sample leaf lead) c (cold (if c == "C" then leaf else lead))

def live (history receiver : String) : Meta :=
  ⟨some history, false, true, false, some receiver⟩

theorem nested_witness :
    settle (sample "M" "R") "C" (cold "M") (.submit .inserted) = some ("M", .inserted) ∧
    settle (sample "M" "R") "M" (cold "R") (.submit .inserted) = some ("R", .inserted) ∧
    direct (sample "M" "R") "R" = ["M"] ∧
    waiting (sampleSlots "M" "R") (fun _ => some (live "M" "M")) "M" = true ∧
    waiting (sampleSlots "M" "R") (fun _ => some { live "M" "M" with terminal := true }) "M" =
      false := by decide

theorem change_window :
    settle (sample "M" "R") "C" { cold "M" with after := some "R" } (.submit .inserted) = none ∧
    waiting (sampleSlots "M" "R") (fun _ => some (live "M" "R")) "M" = false ∧
    settle (sample "M" "R") "C" (cold "M") (.submit .inserted) = some ("M", .inserted) := by
  decide

/-- A direct recipient need not wait for an active worker redirected from a
different historic parent, even when both have slots and routing succeeds. -/
theorem not_every_recipient_waits :
    ¬ (∀ (p : Plan) (c t h : String) (v w : Visit) (d : Slot),
      settle p c v (.submit .inserted) = some (t, .inserted) →
      capture p t w = some d → c ∈ d.tracked → blocks t (some (live h t)) = true) := by
  intro all
  have bad := all (sample "M" "R") "C" "M" "R" (cold "M") (cold "R")
    ⟨"R", ["C"]⟩ (by decide) (by decide) (by decide)
  exact Bool.false_ne_true bad

theorem not_guaranteed :
    ¬ (∀ (p : Plan) (c t : String) (v : Visit) (f : Finish),
       Eligible p c v t → settle p c v f = some (t, .inserted)) := by
  intro all
  have ok : Eligible (sample "M" "R") "C" (cold "M") "M" := choose_iff.mp (by decide)
  have bad := all _ _ _ _ (.submit .otherOk) ok
  cases (settle_iff.mp bad).2

/-- Read failure is conservative before the history test. Two in-tree,
mutually redirected slots can then wait on each other in this abstraction. -/
theorem not_cycle_free_without_reads :
    ¬ (∀ (slots : Slots) (reads : Reads) (depth : String → Nat),
       Ranked depth reads → ∀ p, ¬ Chain slots reads p p) := by
  intro all
  apply all (sampleSlots "M" "C") (fun _ => none) (fun _ => 0)
    (by intro c m p h; cases h) "M"
  exact .more (c := "C") ⟨⟨"C", ["C"]⟩, by decide, by decide, rfl⟩
    (.one ⟨⟨"M", ["M"]⟩, by decide, by decide, rfl⟩)

end H07.Durable.Routing
