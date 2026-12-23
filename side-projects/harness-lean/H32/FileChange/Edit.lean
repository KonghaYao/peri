import H32.FileChange.Batch

/-! Single-file operations shared by all project scenarios. Positions are
measured in the input of this call. The row tag is ideal. A duplicate can
still occupy the old position after another edit. -/
namespace H32.Locator

def hit (x ctx : Doc) (start old i : Nat) : Bool :=
  decide (start + ctx.length ≤ i ∧ (x.take i).drop (i - ctx.length) = ctx ∧ x[i]? = some old)

def candidates (x ctx : Doc) (start old : Nat) :=
  (List.range x.length).filter (hit x ctx start old)

def first (x ctx : Doc) (start old : Nat) :=
  (candidates x ctx start old).head?

def unique (x ctx : Doc) (old : Nat) : Option Nat :=
  match candidates x ctx 0 old with
  | [i] => some i
  | _ => none

def position (x : Doc) (i : Nat) := if i < x.length then some i else none

/-- A row request checks only one position and its tag. -/
def row (tag : Nat → Nat) (x : Doc) (i label : Nat) : Option Nat :=
  if x[i]?.map tag = some label then some i else none

def snapshot (base x : Doc) (i : Nat) :=
  if base = x then position x i else none

def put (x : Doc) (picked : Option Nat) (v : Nat) : Option Doc :=
  picked.map (fun i => x.set i v)

theorem candidate_iff (x ctx : Doc) (start old i : Nat) :
    i ∈ candidates x ctx start old ↔
      start + ctx.length ≤ i ∧ (x.take i).drop (i-ctx.length) = ctx ∧ x[i]? = some old := by
  simp only [candidates, List.mem_filter, List.mem_range, hit, decide_eq_true_eq]
  refine ⟨fun h => h.2, fun h => ⟨?_, h⟩⟩
  exact (List.getElem?_eq_some_iff.mp h.2.2).choose

theorem ordered (x ctx : Doc) (start old : Nat) :
    (candidates x ctx start old).Pairwise (· < ·) :=
  List.pairwise_lt_range.filter _

theorem unique_iff (x ctx : Doc) (old i : Nat) :
    unique x ctx old = some i ↔
      i ∈ candidates x ctx 0 old ∧ ∀ j ∈ candidates x ctx 0 old, j = i := by
  have order := ordered x ctx 0 old
  unfold unique
  generalize candidates x ctx 0 old = xs at *
  rcases xs with _ | ⟨a, _ | ⟨b, bs⟩⟩
  · simp
  · simp [eq_comm]
  · have lt : a < b := (List.pairwise_cons.mp order).1 _ (by simp)
    constructor
    · intro h; contradiction
    · rintro ⟨_, h⟩
      have ha := h a (by simp)
      have hb := h b (by simp)
      omega

theorem first_iff (x ctx : Doc) (start old i : Nat) :
    first x ctx start old = some i ↔
      i ∈ candidates x ctx start old ∧ ∀ j ∈ candidates x ctx start old, i ≤ j := by
  have order := ordered x ctx start old
  unfold first
  generalize candidates x ctx start old = xs at *
  cases xs with
  | nil => simp
  | cons a xs =>
    have ha := (List.pairwise_cons.mp order).1
    simp only [List.head?_cons, Option.some.injEq]
    constructor
    · rintro rfl
      refine ⟨by simp, fun j hj => ?_⟩
      rcases List.mem_cons.mp hj with rfl | h
      · exact Nat.le_refl _
      · exact Nat.le_of_lt (ha j h)
    · rintro ⟨mem, h⟩
      have le := h a (by simp)
      rcases List.mem_cons.mp mem with eq | h'
      · exact eq.symm
      · have := ha i h'
        omega

theorem unique_implies_first {x ctx : Doc} {old i : Nat}
    (h : unique x ctx old = some i) : first x ctx 0 old = some i := by
  obtain ⟨mem, alone⟩ := (unique_iff ..).mp h
  exact (first_iff ..).mpr ⟨mem, fun j hj => Nat.le_of_eq (alone j hj).symm⟩

theorem fresh_agreement {x ctx : Doc} {old i v : Nat}
    (h : unique x ctx old = some i) (tag : Nat → Nat) :
    let expected := some (x.set i v)
    put x (unique x ctx old) v = expected ∧
    put x (first x ctx 0 old) v = expected ∧
    put x (row tag x i (tag old)) v = expected ∧
    put x (snapshot x x i) v = expected := by
  have actual := ((candidate_iff ..).mp ((unique_iff ..).mp h).1).2.2
  have lt := (List.getElem?_eq_some_iff.mp actual).choose
  simp [put, h, unique_implies_first h, row, actual, snapshot, position, lt]

end H32.Locator

namespace H32.Frontier

open Locator (Doc)

/-- Left to right, non-overlapping. Replacements are never searched again.
Each recursive step consumes at least one atom of the source. -/
private def walk (a : Nat) (tail new : Doc) : Nat → Doc → Nat × Doc
  | 0,x => (0,x)
  | _+1,[] => (0,[])
  | k+1,x::xs =>
    if x = a ∧ xs.take tail.length = tail then
      let r := walk a tail new k (xs.drop tail.length)
      (r.1+1,new ++ r.2)
    else
      let r := walk a tail new k xs
      (r.1,x::r.2)

def replaceAll (doc old new : Doc) : Option Doc :=
  match old with
  | [] => none
  | a::tail =>
    let r := walk a tail new doc.length doc
    if r.1 = 0 then none else some r.2

/-- Ordinary block replacement shares the exact singleton resolver.
Replace-all has its own non-overlapping matching rule. -/
def apply (doc : Doc) (p : Doc × Doc) (all : Bool) : Option Doc :=
  if all then replaceAll doc p.1 p.2 else BatchResolve.prepare doc [p]

/-- Context outside a unique target is preserved, even if its position
changed since the previous observation. -/
theorem literal_iff (left old new right : Doc) :
    apply (left ++ old ++ right) (old,new) false = some (left ++ new ++ right) ↔
      BatchResolve.Unique (left ++ old ++ right) old := by
  rw [apply, if_neg (by decide : ¬ false = true), BatchResolve.prepare_iff]
  constructor
  · rintro ⟨_,ps,_,eq,_,u,_⟩
    have mem : (old,new) ∈ ps.map BatchResolve.pair := by simp [← eq]
    obtain ⟨p,hp,h⟩ := List.mem_map.mp mem
    have e : p.old = old := congrArg Prod.fst h
    exact e ▸ u p hp
  · intro u
    exact ⟨by simp,[⟨left,old,new⟩],right,rfl,rfl,by simpa using u,rfl⟩

theorem overlap :
    apply [1,1,1] ([1,1],[2]) false = none ∧
    apply [1,1,1] ([1,1],[2]) true = some [2,1] := by decide

end H32.Frontier

namespace H32.Edit

open Locator BatchCommit

structure Hunk where
  ctx : Doc
  old : Nat
  new : Nat
  deriving DecidableEq, Repr

inductive Command where
  | claude (change : Hunk)
  | codex (changes : List Hunk)
  | row (index tag value : Nat)
  | snapshot (base : Doc) (index value : Nat)
  | strict (base : Snapshot) (edits : BatchResolve.Request)
  | batch (base : Snapshot) (edits : BatchResolve.Request)
  deriving DecidableEq, Repr

/-- Resolve each unmodified source interval before applying any replacement. -/
def patch (src : Doc) (cursor : Nat) : List Hunk → Option Doc
  | [] => some src
  | h :: hs => do
    let i ← first src h.ctx cursor h.old
    let rest ← patch src (i+1) hs
    return rest.set i h.new

def write (s : Snapshot) (doc : Option Doc) : Option Snapshot :=
  doc.map fun x => ⟨s.rev + 1, x⟩

/-- Private file effect. A rejected command leaves the current state untouched. -/
def execute (s : Snapshot) : Command → Option Snapshot
  | .claude h => write s (put s.doc (unique s.doc h.ctx h.old) h.new)
  | .codex [] => none
  | .codex (h :: hs) => write s (patch s.doc 0 (h :: hs))
  | .row i tag v => write s (put s.doc (row id s.doc i tag) v)
  | .snapshot base i v => write s (put s.doc (snapshot base s.doc i) v)
  | .strict base xs => publish base s (BatchResolve.prepare base.doc xs)
  | .batch base xs => Partial.publish base s xs

/-- A delivered acknowledgement reveals publication and, for partial batches,
an applied-item bitmap. A caller cannot obtain the resulting file from it. -/
structure Reply where
  wrote : Bool
  items : List Bool
  deriving DecidableEq, Repr

def reply (s : Snapshot) (q : Command) : Reply :=
  ⟨(execute s q).isSome, match q with
    | .batch base xs => Partial.receipt base s xs
    | _ => []⟩

def after (s : Snapshot) (q : Command) := (execute s q).getD s

/-- The two observations are separate: a partial commit is not a rejected call. -/
def Reply.toolError (a : Reply) := !a.wrote
def Reply.mixed (a : Reply) := a.wrote && a.items.contains false

theorem rejected (s : Snapshot) (q : Command) :
    (reply s q).toolError = true ↔ execute s q = none := by
  simp [Reply.toolError, reply]

theorem no_write {s : Snapshot} {q : Command} (err : (reply s q).toolError) :
    after s q = s := by rw [after, (rejected ..).mp err]; rfl

/-- Membership and source order, independent of the code that applies changes. -/
def Matches (src : Doc) (cursor : Nat) : List Hunk → Prop
  | [] => True
  | h :: hs =>
    ∃ i, i ∈ candidates src h.ctx cursor h.old ∧
      (∀ j ∈ candidates src h.ctx cursor h.old, i ≤ j) ∧ Matches src (i+1) hs

theorem patch_iff (src : Doc) (cursor : Nat) (hs : List Hunk) :
    (patch src cursor hs).isSome = true ↔ Matches src cursor hs := by
  induction hs generalizing cursor with
  | nil => simp [patch, Matches]
  | cons h hs ih =>
    rw [Matches]
    simp only [← and_assoc, ← first_iff]
    cases e : first src h.ctx cursor h.old with
    | none => simp [patch, e]
    | some i =>
      simp [patch, e, ← ih]
      cases patch src (i+1) hs <;> rfl

/-- Exactly the preconditions for a nonempty publication, not for task success. -/
def Ready (s : Snapshot) : Command → Prop
  | .claude h => ∃ i, i ∈ candidates s.doc h.ctx 0 h.old ∧
      ∀ j ∈ candidates s.doc h.ctx 0 h.old, j = i
  | .codex hs => hs ≠ [] ∧ Matches s.doc 0 hs
  | .row i tag _ => s.doc[i]? = some tag
  | .snapshot base i _ => base = s.doc ∧ i < s.doc.length
  | .strict base xs => s = base ∧ (BatchResolve.prepare base.doc xs).isSome = true
  | .batch base xs => s = base ∧ true ∈ Partial.mask base.doc 0 xs

theorem ready_iff (s : Snapshot) (q : Command) : (reply s q).wrote = true ↔ Ready s q := by
  change (execute s q).isSome = true ↔ _
  cases q with
  | claude h =>
    simp only [execute, write, put, Option.isSome_map, Ready, ← unique_iff]
    cases unique s.doc h.ctx h.old <;> simp
  | codex hs =>
    cases hs with
    | nil => simp [execute, Ready]
    | cons h hs => simp [execute, write, Ready, patch_iff]
  | row i tag v =>
    simp only [execute, write, put, Option.isSome_map, Ready, row, Option.map_id]
    split <;> simp_all
  | snapshot base i v =>
    by_cases e : base = s.doc <;> simp [execute, write, put, Ready, snapshot, position, e]
  | strict base xs =>
    by_cases e : s = base <;> simp [execute, publish, Ready, e]
  | batch base xs => exact Partial.publish_iff ..

theorem error_iff (s : Snapshot) (q : Command) :
    (reply s q).toolError = true ↔ ¬Ready s q := by
  rw [← ready_iff]; simp [Reply.toolError]

theorem item_iff (s base : Snapshot) (xs : BatchResolve.Request) (i : Nat) :
    (reply s (.batch base xs)).items[i]? = some true ↔
      s = base ∧ (Partial.mask base.doc 0 xs)[i]? = some true :=
  Partial.receipt_iff ..

/-- The same occurrence criterion applies to a one-hunk patch. -/
theorem singleton (s : Snapshot) (h : Hunk) :
    execute s (.codex [h]) = write s (put s.doc (first s.doc h.ctx 0 h.old) h.new) := by
  cases e : first s.doc h.ctx 0 h.old <;> simp [execute, patch, put, e]

/-- Reconstruct a published subset from the visible bits, never from all
requested edits. Only the original request and the previous view are inputs. -/
def reconstruct (v : Snapshot) (q : Command) (a : Reply) : Snapshot :=
  match q with
  | .batch base xs =>
    let done := (xs.zip a.items).filterMap fun (op, ok) => if ok then some op else none
    if a.wrote then after v (.strict base done) else v
  | _ => after v q

theorem reconstructed (s : Snapshot) (q : Command) :
    reconstruct s q (reply s q) = after s q := by
  cases q with
  | batch base xs =>
    by_cases h : (Partial.publish base s xs).isSome = true
    · simp only [reconstruct, reply, execute, h, Partial.receipt, if_true]
      rfl
    · have no := Option.not_isSome_iff_eq_none.mp h
      simp [reconstruct, reply, after, execute, no]
  | _ => rfl

end H32.Edit
