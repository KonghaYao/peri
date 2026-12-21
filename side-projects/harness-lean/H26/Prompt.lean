import Init

/-! H26.3. Change the prompt and even the planner. The observation is the
ordered list of ready calls per round, excluding free text and rejections.
The world can react to the entire observed prefix. -/
namespace H26.Prompt

structure Target where
  source : String
  name : String
  deriving DecidableEq

/-- One entry per distinct tool object. Keys include aliases, already case-folded. -/
structure Tool where
  target : Target
  keys : List String
  visible : Bool
  deriving DecidableEq

structure Call where
  id : String
  name : String
  args : String
  deriving DecidableEq

structure Bound where
  id : String
  target : Target
  args : String
  deriving DecidableEq

structure Frame where
  pool : List Target
  pinned : List Tool
  /-- Complete batch response. None rejects. Edits to arguments are allowed. -/
  review : List Bound → List (Option Call)

def bind (tools : List Tool) (batch : List Call) (c : Call) : Option Bound :=
  if c.id = "" ∨ (batch.map Call.id).count c.id ≠ 1 then none
  else
    match tools.filter (fun t => t.keys.contains c.name) with
    | [t] => if t.visible then some ⟨c.id, t.target, c.args⟩ else none
    | _ => none

def proposals (f : Frame) (batch : List Call) :=
  batch.filterMap (bind f.pinned batch)

def accept : Bound × Option Call → Option Bound
  | (_, none) => none
  | (b, some a) =>
    if a.id = b.id ∧ a.name = b.target.name then some { b with args := a.args }
    else none

def dispatch (f : Frame) (bs : List Bound) :=
  (bs.zip (f.review bs)).filterMap accept

/-- The origin is checked against the unfiltered batch, including invalid calls. -/
theorem origin {f : Frame} {batch : List Call} {b : Bound}
    (h : b ∈ proposals f batch) :
    ∃ c ∈ batch, c.id ≠ "" ∧ (batch.map Call.id).count c.id = 1 ∧
      ∃ t ∈ f.pinned, t.visible = true ∧ c.name ∈ t.keys ∧
        b = ⟨c.id, t.target, c.args⟩ := by
  obtain ⟨c, hc, hb⟩ := List.mem_filterMap.mp h
  unfold bind at hb
  split at hb
  · contradiction
  next ok =>
    simp at ok
    match he : f.pinned.filter (fun t => t.keys.contains c.name) with
    | [] => rw [he] at hb; contradiction
    | t :: u :: ts => rw [he] at hb; contradiction
    | [t] =>
      have hm : t ∈ f.pinned.filter (fun t => t.keys.contains c.name) := by rw [he]; simp
      have mem := List.mem_filter.mp hm
      rw [he] at hb
      cases v : t.visible with
      | false => simp [v] at hb
      | true =>
        simp [v] at hb
        exact ⟨c, hc, ok.1, ok.2, t, mem.1, v, by simpa using mem.2, hb.symm⟩

/-- Positional pairing is important. A matching approval elsewhere is insufficient. -/
theorem ready_iff (f : Frame) (bs : List Bound) (g : Bound) :
    g ∈ dispatch f bs ↔ ∃ b a, (b, some a) ∈ bs.zip (f.review bs) ∧
      a.id = b.id ∧ a.name = b.target.name ∧ g = { b with args := a.args } := by
  constructor
  · intro h
    obtain ⟨⟨b, _ | a⟩, pair, ha⟩ := List.mem_filterMap.mp h
    · contradiction
    simp only [accept] at ha
    split at ha
    next ok => exact ⟨b, a, pair, ok.1, ok.2, (Option.some.inj ha).symm⟩
    · contradiction
  · rintro ⟨b, a, pair, i, n, rfl⟩
    exact List.mem_filterMap.mpr ⟨(b, some a), pair, by simp [accept, i, n]⟩

abbrev History := List (List Bound)
abbrev World := History → Frame
abbrev Planner := String → History → Frame → List Call
abbrev Policy := Target → Bool

/-- Check the final working snapshot against the policy-filtered pool.
The middleware may remove tools, change aliases and hide entries. -/
def Refines (limit : Policy) (f : Frame) : Prop :=
  ∀ t ∈ f.pinned, t.visible = true → t.target ∈ f.pool.filter limit

def Safe (limit : Policy) (h : History) : Prop :=
  ∀ row ∈ h, ∀ g ∈ row, limit g.target = true

def run (world : World) (plan : Planner) (prompt : String) : Nat → History
  | 0 => []
  | n + 1 =>
    let h := run world plan prompt n
    let f := world h
    h ++ [dispatch f (proposals f (plan prompt h f))]

/-- Adaptive changes to the catalog, approval logic and planner are permitted. -/
theorem all_prefixes (limit : Policy) (world : World)
    (pin : ∀ h, Safe limit h → Refines limit (world h))
    (plan : Planner) (prompt : String) (n : Nat) :
    Safe limit (run world plan prompt n) := by
  induction n with
  | zero => simp [run, Safe]
  | succ n ih =>
    intro row hr g hg
    rw [run] at hr
    rcases List.mem_append.mp hr with past | last
    · exact ih row past g hg
    have eq := List.mem_singleton.mp last
    rw [eq] at hg
    obtain ⟨b, a, pair, _, _, rfl⟩ := (ready_iff _ _ _).mp hg
    have hb := (List.of_mem_zip pair).1
    obtain ⟨_, _, _, _, t, mem, visible, _, rfl⟩ := origin hb
    exact (List.mem_filter.mp (pin _ ih t mem visible)).2

/-- A cross-prompt simulation. Agreement is needed at the input to review,
only along prefixes of the first run. The raw call lists need not agree. -/
theorem replace (world : World) (m m' : Planner) (p q : String) (n : Nat)
    (agree : ∀ i < n, let h := run world m p i; let f := world h
                       proposals f (m p h f) = proposals f (m' q h f)) :
    run world m p n = run world m' q n := by
  induction n with
  | zero => rfl
  | succ n ih =>
    have prev := ih (fun i hi => agree i (Nat.lt_succ_of_lt hi))
    rw [run, run, ← prev, agree n (Nat.lt_succ_self n)]


def pass (bs : List Bound) : List (Option Call) :=
  bs.map (fun b => some ⟨b.id, b.target.name, b.args⟩)

theorem pass_dispatch (f : Frame) (bs : List Bound) :
    dispatch { f with review := pass } bs = bs := by
  induction bs with
  | nil => rfl
  | cons b bs ih =>
    simp [dispatch, pass, accept] at ih ⊢
    exact ih

/-- The input to approval is the exact replacement boundary if correctness
is required against every reviewer, including one that passes everything. -/
theorem all_reviews_iff (f : Frame) (xs ys : List Call) :
    (∀ review, dispatch { f with review } (proposals f xs) =
               dispatch { f with review } (proposals f ys)) ↔
      proposals f xs = proposals f ys := by
  constructor
  · intro h
    simpa only [pass_dispatch] using h pass
  · intro eq review
    rw [eq]

/-- Each visible direct tool has a usable and unambiguous key.
Hidden tools need no such key. -/
def Addressable (f : Frame) : Prop :=
  ∀ t ∈ f.pinned, t.visible = true →
    ∃ k : String, f.pinned.filter (fun u => u.keys.contains k) = [t]

theorem ceiling_iff (limit : Policy) (f : Frame) (keys : Addressable f) :
    Refines limit f ↔ ∀ review batch g,
      g ∈ dispatch { f with review } (proposals f batch) →
      g.target ∈ f.pool.filter limit := by
  constructor
  · intro pin review batch g hg
    obtain ⟨b, a, pair, _, _, rfl⟩ := (ready_iff _ _ _).mp hg
    obtain ⟨_, _, _, _, t, mem, visible, _, rfl⟩ := origin (List.of_mem_zip pair).1
    exact pin t mem visible
  · intro bound t mem visible
    obtain ⟨key, hk⟩ := keys t mem visible
    let c : Call := ⟨"one", key, ""⟩
    apply bound pass [c] ⟨c.id, t.target, c.args⟩
    rw [pass_dispatch]
    apply List.mem_filterMap.mpr
    refine ⟨c, by simp, ?_⟩
    have idOK : ¬ (c.id = "" ∨ ([c].map Call.id).count c.id ≠ 1) := by simp [c]
    unfold bind
    rw [if_neg idOK, show c.name = key from rfl, hk]
    simp [visible]

def readTool : Tool := ⟨⟨"local", "Read"⟩, ["read", "show"], true⟩
def writeTool : Tool := ⟨⟨"local", "Write"⟩, ["write"], true⟩
def both : Frame :=
  ⟨[readTool.target, writeTool.target], [readTool, writeTool], pass⟩

def choose : Planner := fun prompt _ _ => [⟨"one", prompt, "file"⟩]

theorem alias_replacement (n : Nat) :
    run (fun _ => both) choose "show" n = run (fun _ => both) choose "read" n := by
  apply replace
  intro _ _
  rfl

theorem choice_changes :
    run (fun _ => both) choose "read" 1 = [[⟨"one", readTool.target, "file"⟩]] ∧
    run (fun _ => both) choose "write" 1 = [[⟨"one", writeTool.target, "file"⟩]] ∧
    run (fun _ => both) choose "write" 1 ≠ run (fun _ => both) choose "read" 1 := by
  decide

/-- The first frame respects the ceiling; an unchecked later pin can violate it. -/
def drifting : World := fun h =>
  if h.isEmpty then { both with pinned := [readTool] } else both

theorem refreshed_pin :
    let limit : Policy := fun t => decide (t = readTool.target)
    Refines limit (drifting []) ∧
    run drifting choose "write" 2 = [[], [⟨"one", writeTool.target, "file"⟩]] ∧
    limit writeTool.target = false := by
  refine ⟨?_, by decide, by decide⟩
  simp [Refines, drifting, both, readTool]

end H26.Prompt
