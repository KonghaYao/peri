import Init

/-! H07.5.8. Successful reads of decoded, committed entries. Observe ordered
canonical payloads and flags before model projection or child tail repair. -/
namespace H07.Durable.Context

inductive Kind where
  | message
  | calls
  | reminder (modelAudience : Bool)
  deriving DecidableEq, Repr

/-- Body stands for the complete decoded value, not rendered text. -/
structure Entry where
  id : Nat
  kind : Kind
  body : String
  deriving DecidableEq, Repr

structure Flags where
  excluded : Bool := false
  truncated : Bool := false
  projection : Option String := none
  deriving DecidableEq, Repr

abbrev Marks := Nat → Flags

structure Snapshot where
  ancestor : List Entry
  own : List Entry
  inheritedFlags : Marks
  ownFlags : Marks

structure View where
  ancestor : List (Entry × Flags)
  own : List (Entry × Flags)
  deriving DecidableEq, Repr

def keep (flags : Marks) (e : Entry) : Bool := !(flags e.id).excluded

def region (flags : Marks) (xs : List Entry) : List (Entry × Flags) :=
  (xs.filter (keep flags)).map fun e => (e, flags e.id)

/-- Specification on the whole committed snapshot. -/
def canonical (s : Snapshot) : View :=
  ⟨region s.inheritedFlags s.ancestor, region s.ownFlags s.own⟩

def View.payloads (v : View) : List Entry := v.ancestor.map Prod.fst ++ v.own.map Prod.fst

/-- The storage query filters own rows only. -/
def activeOwn (s : Snapshot) := s.own.filter (keep s.ownFlags)

def coldInput (s : Snapshot) := s.ancestor ++ activeOwn s

/-- The executor consumes a flat payload list and separately loaded side data. -/
def isOwn (s : Snapshot) (e : Entry) : Bool := decide (e.id ∉ s.ancestor.map Entry.id)

def merged (s : Snapshot) (own : List Entry) (id : Nat) : Flags :=
  let f := s.ownFlags id
  if id ∈ own.map Entry.id ∧ f.excluded = false ∧ f ≠ {} then f
  else s.inheritedFlags id

def restore (s : Snapshot) (flat : List Entry) : View :=
  let own := flat.filter (isOwn s)
  let marks := merged s own
  ⟨region marks s.ancestor, region marks own⟩

/-- Active own identities do not collide with inherited identities. The
inherited flag map has no stray keys pointing to active own entries. -/
structure Separated (s : Snapshot) : Prop where
  distinct : ∀ e ∈ activeOwn s, e.id ∉ s.ancestor.map Entry.id
  noLeak : ∀ e ∈ activeOwn s, s.inheritedFlags e.id = {}

theorem own_partition (s : Snapshot) (h : Separated s) (front : List Entry)
    (sub : ∀ e ∈ front, e ∈ s.ancestor) :
    (front ++ activeOwn s).filter (isOwn s) = activeOwn s := by
  have drop : front.filter (isOwn s) = [] := by
    apply List.filter_eq_nil_iff.mpr
    intro e he
    have mem := List.mem_map.mpr (show ∃ x ∈ s.ancestor, x.id = e.id from ⟨e, sub e he, rfl⟩)
    simp [isOwn, mem]
  have keepAll : (activeOwn s).filter (isOwn s) = activeOwn s := by
    apply List.filter_eq_self.mpr
    intro e he
    exact decide_eq_true (h.distinct e he)
  rw [List.filter_append, drop, keepAll, List.nil_append]

theorem inherited_flags (s : Snapshot) (h : Separated s) (e : Entry) (he : e ∈ s.ancestor) :
    merged s (activeOwn s) e.id = s.inheritedFlags e.id := by
  have absent : e.id ∉ (activeOwn s).map Entry.id := by
    intro mem
    obtain ⟨x, hx, eq⟩ := List.mem_map.mp mem
    exact h.distinct x hx (List.mem_map.mpr ⟨e, he, eq.symm⟩)
  simp [merged, absent]

theorem own_flags (s : Snapshot) (h : Separated s) (e : Entry) (he : e ∈ activeOwn s) :
    merged s (activeOwn s) e.id = s.ownFlags e.id := by
  have mem : e.id ∈ (activeOwn s).map Entry.id := List.mem_map.mpr ⟨e, he, rfl⟩
  have live := (List.mem_filter.mp he).2
  simp [keep] at live
  by_cases blank : s.ownFlags e.id = {}
  · simp [merged, blank, h.noLeak e he]
  · simp [merged, blank, mem, live]

theorem region_congr (f g : Marks) (xs : List Entry) (eq : ∀ e ∈ xs, f e.id = g e.id) :
    region f xs = region g xs := by
  have same : xs.filter (keep f) = xs.filter (keep g) := by
    apply List.filter_congr
    intro x hx
    simp [keep, eq x hx]
  unfold region
  rw [same]
  apply List.map_congr_left
  intro x hx
  rw [eq x (List.mem_filter.mp hx).1]

theorem assembled (s : Snapshot) (h : Separated s) (front : List Entry)
    (sub : ∀ e ∈ front, e ∈ s.ancestor) :
    restore s (front ++ activeOwn s) = canonical s := by
  have stable : (activeOwn s).filter (keep s.ownFlags) = activeOwn s :=
    List.filter_eq_self.mpr fun _ he => (List.mem_filter.mp he).2
  unfold restore canonical
  simp only [own_partition s h front sub, region_congr _ _ _ (inherited_flags s h),
    region_congr _ _ _ (own_flags s h)]
  simp only [region, stable]
  rfl

theorem payload_order (s : Snapshot) :
    (canonical s).payloads = s.ancestor.filter (keep s.inheritedFlags) ++ activeOwn s := by
  simp [View.payloads, canonical, region, activeOwn, Function.comp_def]

inductive Read where
  | cold
  | reuse

/-- Start cold. Each subsequent opening may reload all rows or reuse the
last active payloads and reload only inherited content and flags. -/
def openings (s : Snapshot) (steps : List Read) : View :=
  steps.foldl (fun v step => restore s (match step with
    | .cold => coldInput s
    | .reuse => v.payloads)) (restore s (coldInput s))

theorem cold_exact (s : Snapshot) (h : Separated s) :
    restore s (coldInput s) = canonical s :=
  assembled s h s.ancestor (fun _ he => he)

theorem reuse_exact (s : Snapshot) (h : Separated s) :
    restore s (canonical s).payloads = canonical s := by
  rw [payload_order]
  exact assembled s h _ (fun _ he => (List.mem_filter.mp he).1)

theorem reopen_exact (s : Snapshot) (h : Separated s) (steps : List Read) :
    openings s steps = canonical s := by
  unfold openings
  rw [cold_exact s h]
  induction steps with
  | nil => rfl
  | cons step rest ih =>
    cases step <;> simp only [List.foldl_cons, cold_exact s h, reuse_exact s h] <;> exact ih

/-- A committed append or flag change, including exclusion with an appended
summary. Existing payloads stay in place. This excludes rewinds and slot rewrites. -/
structure Update where
  appended : List Entry
  flags : Marks

def applyUpdate (s : Snapshot) (u : Update) : Snapshot :=
  {s with own := s.own ++ u.appended, ownFlags := u.flags}

theorem own_grows (s : Snapshot) (changes : List Update) :
    s.own <+: (changes.foldl applyUpdate s).own := by
  induction changes generalizing s with
  | nil => exact List.prefix_refl _
  | cons u rest ih =>
    exact (List.prefix_append s.own u.appended).trans (ih (applyUpdate s u))

/-- Entries that were active initially and remain active at the new read. -/
def survivors (s t : Snapshot) := (activeOwn s).filter (keep t.ownFlags)

theorem own_payloads (s : Snapshot) (h : Separated s) (reads : List Read) :
    (openings s reads).own.map Prod.fst = activeOwn s := by
  rw [reopen_exact s h]
  simp [canonical, region, activeOwn, Function.comp_def]

theorem still_effective (s : Snapshot) (changes : List Update) (before after : List Read)
    (hs : Separated s) (ht : Separated (changes.foldl applyUpdate s)) :
    let t := changes.foldl applyUpdate s
    (survivors s t).Sublist ((openings s before).own.map Prod.fst) ∧
    (survivors s t).Sublist ((openings t after).own.map Prod.fst) ∧
    (openings t after).ancestor = (openings s before).ancestor := by
  intro t
  rw [own_payloads s hs, own_payloads t ht, reopen_exact s hs, reopen_exact t ht]
  refine ⟨List.filter_sublist, ?_, ?_⟩
  · have prior : (activeOwn s).Sublist t.own :=
      List.filter_sublist.trans (own_grows s changes).sublist
    exact prior.filter (keep t.ownFlags)
  · have same (xs : List Update) (a : Snapshot) :
        (canonical (xs.foldl applyUpdate a)).ancestor = (canonical a).ancestor := by
      induction xs generalizing a with
      | nil => rfl
      | cons u rest ih => exact ih (applyUpdate a u)
    exact same changes s

/-- Child resume has an additional operation on the active own rows. -/
def endsInCall (xs : List (Entry × Flags)) : Bool :=
  match xs.getLast? with
  | some (⟨_, .calls, _⟩, _) => true
  | _ => false

def childOwn (xs : List (Entry × Flags)) : List (Entry × Flags) :=
  if endsInCall xs then xs.dropLast else xs

theorem child_exact_iff (s : Snapshot) (h : Separated s) (reads : List Read) :
    childOwn (openings s reads).own = (canonical s).own ↔
      endsInCall (canonical s).own = false := by
  rw [reopen_exact s h]
  generalize (canonical s).own = xs
  cases last : endsInCall xs with
  | false => simp [childOwn, last]
  | true =>
    have pos : 0 < xs.length := by
      cases xs with
      | nil => simp [endsInCall] at last
      | cons => simp
    have shorter : xs.dropLast ≠ xs := by
      intro eq
      have len := congrArg List.length eq
      rw [List.length_dropLast] at len
      omega
    simp [childOwn, last, shorter]

def modelAudience (e : Entry) : Bool :=
  match e.kind with
  | .reminder allowed => allowed
  | _ => true

theorem audience_exact_iff (s : Snapshot) (h : Separated s) (reads : List Read) :
    (openings s reads).payloads.filter modelAudience = (canonical s).payloads ↔
      ∀ e ∈ (canonical s).payloads, modelAudience e = true := by
  rw [reopen_exact s h]
  exact List.filter_eq_self

def clean : Marks := fun _ => {}
def simple (xs : List Entry) : Snapshot := ⟨[], xs, clean, clean⟩

theorem simple_separated (xs : List Entry) : Separated (simple xs) := by
  constructor <;> simp [simple, clean]

/-- A committed tool call can still be dropped by the child-specific loader. -/
theorem child_not_unconditional :
    ¬ ∀ s : Snapshot, Separated s →
      childOwn (openings s []).own = (canonical s).own := by
  intro all
  let xs : List Entry := [⟨1, .message, "identity"⟩, ⟨2, .calls, "lookup"⟩]
  have eq := all (simple xs) (simple_separated xs)
  rw [reopen_exact _ (simple_separated xs)] at eq
  exact (by decide : childOwn (canonical (simple xs)).own ≠ (canonical (simple xs)).own) eq

/-- Even before rendering, the model audience can see fewer canonical rows. -/
theorem audience_not_unconditional :
    ¬ ∀ s : Snapshot, Separated s →
      (openings s []).payloads.filter modelAudience = (canonical s).payloads := by
  intro all
  let xs : List Entry := [⟨1, .reminder false, "diagnostics"⟩]
  have eq := all (simple xs) (simple_separated xs)
  rw [reopen_exact _ (simple_separated xs)] at eq
  exact (by decide : (canonical (simple xs)).payloads.filter modelAudience ≠
    (canonical (simple xs)).payloads) eq

/-- If identities overlap, the ownership filter can erase an active own row. -/
theorem overlap_loss :
    ¬ ∀ s : Snapshot, restore s (coldInput s) = canonical s := by
  intro all
  let s : Snapshot := ⟨[⟨1, .message, "parent"⟩], [⟨1, .message, "own"⟩], clean, clean⟩
  exact (by decide : restore s (coldInput s) ≠ canonical s) (all s)

/-- Same IDs and bodies on disk, but mixing old bodies with a newer active
flag read can resurrect an excluded body because excluded flags are omitted. -/
theorem mixed_read_loss :
    ¬ ∀ a b : Snapshot, Separated a → Separated b → a.own = b.own →
      a.ancestor = b.ancestor → restore b (coldInput a) = canonical b := by
  intro all
  let xs : List Entry := [⟨1, .message, "old"⟩]
  let b : Snapshot := {simple xs with ownFlags := fun _ => {excluded := true}}
  have hb : Separated b := by constructor <;> simp [b, simple, clean]
  exact (by decide : restore b (coldInput (simple xs)) ≠ canonical b)
    (all (simple xs) b (simple_separated xs) hb rfl rfl)

/-- Nonempty example with both regions, a projection and a hidden row. -/
theorem compact_example :
    let a : Entry := ⟨1, .message, "inherited"⟩
    let x : Entry := ⟨2, .message, "archived"⟩
    let r : Entry := ⟨3, .reminder false, "diagnostics"⟩
    let y : Entry := ⟨4, .message, "result"⟩
    let f : Flags := {truncated := true, projection := some "shorten"}
    let s : Snapshot := ⟨[a], [x, r, y], clean,
      fun i => if i = 2 then {excluded := true} else if i = 4 then f else {}⟩
    openings s [.reuse, .cold] = ⟨[(a, {})], [(r, {}), (y, f)]⟩ := by decide

end H07.Durable.Context
