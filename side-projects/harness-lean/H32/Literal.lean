import H32.Batch

/-! A single literal replacement. The oracle supplies the intended change
to the planner only. The executor receives two texts and no position.
Atoms may be characters or larger indivisible symbols. All starts, even
overlapping ones, participate in the uniqueness test. -/
namespace H32.DualContext

open Splice BatchResolve

structure Task where
  left : Text
  old : Text
  new : Text
  right : Text
  deriving DecidableEq, Repr

def Task.src (t : Task) := t.left ++ t.old ++ t.right
def Task.dst (t : Task) := t.left ++ t.new ++ t.right

def execute (doc old new : Text) : Option Text :=
  match hits doc old with
  | [i] => apply? doc ⟨i,old,new⟩
  | _ => none

/-- Identifying one occurrence is both necessary and sufficient. The
replacement preserves all material outside the intended change. -/
theorem execute_iff (t : Task) :
    execute t.src t.old t.new = some t.dst ↔ Unique t.src t.old := by
  constructor
  · intro h
    unfold execute at h
    split at h
    · rename_i i eq
      exact ((singleton_iff ..).mp eq).2
    · contradiction
  · intro h
    have only : hits t.src t.old = [t.left.length] :=
      (singleton_iff ..).mpr ⟨by simp [Task.src, List.append_assoc],h⟩
    unfold execute
    rw [only]
    exact replace ..

/-- (i,j) omits i leading atoms of left and includes j atoms of right.
All suffixes of left and all prefixes of right are considered. -/
abbrev Cut := Nat × Nat
def Task.expand (t : Task) (c : Cut) : Task :=
  let pad := fun body => t.left.drop c.1 ++ body ++ t.right.take c.2
  ⟨t.left.take c.1, pad t.old, pad t.new, t.right.drop c.2⟩

theorem preserved (t : Task) (c : Cut) :
    (t.expand c).src = t.src ∧ (t.expand c).dst = t.dst := by
  simp only [Task.src, Task.dst, Task.expand, ← List.append_assoc, List.take_append_drop]
  simp [List.append_assoc]

def bound (t : Task) (both : Bool) := if both then t.right.length else 0
def Bounds (t : Task) (both : Bool) (c : Cut) :=
  c.1 ≤ t.left.length ∧ c.2 ≤ bound t both
def Legal (t : Task) (both : Bool) (c : Cut) :=
  Bounds t both c ∧ Unique t.src (t.expand c).old

def options (t : Task) (both : Bool) : List Cut :=
  ((List.range (t.left.length + 1)).flatMap fun i =>
    (List.range (bound t both + 1)).map fun j => (i,j)).filter fun c =>
      decide (hits t.src (t.expand c).old = [c.1])

theorem options_iff (t : Task) (both : Bool) (c : Cut) :
    c ∈ options t both ↔ Legal t both c := by
  rcases c with ⟨i,j⟩
  simp only [options, List.mem_filter, List.mem_flatMap, List.mem_map, List.mem_range,
    Prod.mk.injEq, decide_eq_true_eq, Nat.lt_succ_iff, Legal, Bounds, singleton_iff]
  have atI (h : i ≤ t.left.length) :
      (t.src.drop i).take (t.expand (i,j)).old.length = (t.expand (i,j)).old := by
    rw [← (preserved t (i,j)).1]
    have len : (t.expand (i,j)).left.length = i := by simp [Task.expand, Nat.min_eq_left h]
    have hit (q : Task) : (q.src.drop q.left.length).take q.old.length = q.old := by
      simp [Task.src, List.append_assoc]
    simpa only [len] using hit (t.expand (i,j))
  constructor
  · rintro ⟨⟨_,h,_,k,rfl,rfl⟩,_,ok⟩
    exact ⟨⟨h,k⟩,ok⟩
  · rintro ⟨⟨h,k⟩,ok⟩
    exact ⟨⟨i,h,j,k,rfl,rfl⟩,atI h,ok⟩

theorem sound_complete (t : Task) (both : Bool) (c : Cut) :
    c ∈ options t both ↔ Bounds t both c ∧
      execute t.src (t.expand c).old (t.expand c).new = some t.dst := by
  rw [options_iff, Legal]
  exact and_congr_right fun _ => by
    simpa only [(preserved t c).1, (preserved t c).2] using (execute_iff (t.expand c)).symm

def mass (w : Nat → Nat) (xs : Text) := (xs.map w).sum
def fee (w : Nat → Nat) (t : Task) := 12 + mass w t.old + mass w t.new

theorem split_fee (w : Nat → Nat) (t : Task) (c : Cut) :
    fee w (t.expand c) = fee w t +
      2 * (mass w (t.left.drop c.1) + mass w (t.right.take c.2)) := by
  have add (a b : Text) : mass w (a ++ b) = mass w a + mass w b := by
    induction a <;> simp_all [mass, Nat.add_assoc]
  simp only [Task.expand, fee, add]
  omega

def prices (w : Nat → Nat) (t : Task) (both : Bool) :=
  (options t both).map fun c => fee w (t.expand c)
def minimum (w : Nat → Nat) (t : Task) (both : Bool) := (prices w t both).min?

private theorem least (xs : List Nat) (n : Nat) :
    xs.min? = some n ↔ n ∈ xs ∧ ∀ k ∈ xs, n ≤ k :=
  List.min?_eq_some_iff Nat.le_refl (by intro a b; rw [Nat.min_def]; split <;> simp)
    (fun _ _ _ => Nat.le_min)

theorem minimum_iff (w : Nat → Nat) (t : Task) (both : Bool) (n : Nat) :
    minimum w t both = some n ↔
      (∃ c, Legal t both c ∧ fee w (t.expand c) = n) ∧
      ∀ d, Legal t both d → n ≤ fee w (t.expand d) := by
  simp only [minimum, least, prices, List.mem_map, options_iff]
  exact and_congr_right fun _ =>
    ⟨fun h d hd => h _ ⟨d,hd,rfl⟩, by rintro h _ ⟨d,hd,rfl⟩; exact h d hd⟩

theorem none_iff (w : Nat → Nat) (t : Task) (both : Bool) :
    minimum w t both = none ↔ ∀ c, ¬ Legal t both c := by
  rw [minimum,List.min?_eq_none_iff,prices,List.map_eq_nil_iff,List.eq_nil_iff_forall_not_mem]
  simp only [options_iff]

theorem exists_minimum (w : Nat → Nat) (t : Task) (ne : t.src ≠ []) :
    ∃ n, minimum w t true = some n := by
  apply Option.isSome_iff_exists.mp
  rw [← Option.ne_none_iff_isSome]
  intro h
  apply (none_iff ..).mp h (0,t.right.length)
  refine ⟨by simp [Bounds,bound], ?_⟩
  have whole : (t.expand (0,t.right.length)).old = t.src := by simp [Task.expand, Task.src]
  rw [whole]
  refine ⟨ne,⟨0,by simp⟩,?_⟩
  intro i j hi hj
  have a := congrArg List.length hi
  have b := congrArg List.length hj
  simp only [List.length_take, List.length_drop] at a b
  have := List.length_pos_iff.mpr ne
  omega

private theorem improve {w : Nat → Nat} {t : Task} {n : Nat} (h : n ∈ prices w t true) :
    ∃ m, minimum w t true = some m ∧ m ≤ n := by
  cases e : minimum w t true with
  | none =>
    have empty := List.min?_eq_none_iff.mp e
    simp [empty] at h
  | some m => exact ⟨m,rfl,((least ..).mp e).2 _ h⟩

theorem dual_le {w : Nat → Nat} {t : Task} {n : Nat} (h : minimum w t false = some n) :
    ∃ m, minimum w t true = some m ∧ m ≤ n := by
  obtain ⟨⟨c,⟨⟨a,b⟩,u⟩,rfl⟩,_⟩ := (minimum_iff ..).mp h
  apply improve
  exact List.mem_map.mpr ⟨c,(options_iff ..).mpr
    ⟨⟨a,by simp [bound] at b ⊢; omega⟩,u⟩,rfl⟩

/-- The same document change before and after moving common pieces
from the mandatory edit to optional left/right context. -/
def wide (t : Task) (a b : Text) : Task :=
  ⟨t.left, a ++ t.old ++ b, a ++ t.new ++ b, t.right⟩
def narrow (t : Task) (a b : Text) : Task :=
  ⟨t.left ++ a, t.old, t.new, b ++ t.right⟩

theorem trim (w : Nat → Nat) (t : Task) (a b : Text) :
    prices w (wide t a b) true ⊆ prices w (narrow t a b) true := by
  intro n h
  obtain ⟨⟨i,j⟩,mem,rfl⟩ := List.mem_map.mp h
  obtain ⟨⟨hi,hj⟩,u⟩ := (options_iff ..).mp mem
  simp only [wide, bound, ↓reduceIte] at hi hj
  have same : (narrow t a b).expand (i,b.length+j) = (wide t a b).expand (i,j) := by
    simp [narrow, wide, Task.expand, List.take_append_of_le_length hi,
      List.drop_append_of_le_length hi, List.append_assoc, List.take_add, ← List.drop_drop]
  refine List.mem_map.mpr ⟨(i,b.length+j),(options_iff ..).mpr ⟨?_,?_⟩,by rw [same]⟩
  · simp [Bounds, bound, narrow]; omega
  · rw [same]
    simpa only [Task.src,narrow,wide,List.append_assoc] using u

theorem trim_le (w : Nat → Nat) (t : Task) (a b : Text) {n : Nat}
    (h : minimum w (wide t a b) true = some n) :
    ∃ m, minimum w (narrow t a b) true = some m ∧ m ≤ n :=
  improve (trim w t a b ((least ..).mp h).1)

theorem bare_optimal (w : Nat → Nat) (t : Task) (both : Bool) (one : Unique t.src t.old) :
    minimum w t both = some (fee w t) := by
  apply (minimum_iff ..).mpr
  refine ⟨⟨(t.left.length,0),⟨by simp [Bounds],?_⟩,?_⟩,?_⟩
  · simpa [Task.expand] using one
  · simp [split_fee,mass]
  · intro d _
    rw [split_fee]
    omega

/-- Retrieve every least-price witness, including ties. Only the literal
old and new fields of t.expand c are transmitted. -/
def winners (w : Nat → Nat) (t : Task) (both : Bool) :=
  (options t both).filter fun c => minimum w t both == some (fee w (t.expand c))

theorem winners_iff (w : Nat → Nat) (t : Task) (both : Bool) (c : Cut) :
    c ∈ winners w t both ↔ Legal t both c ∧
      ∀ d, Legal t both d → fee w (t.expand c) ≤ fee w (t.expand d) := by
  rw [winners, List.mem_filter, beq_iff_eq, options_iff, minimum_iff]
  exact ⟨fun h => ⟨h.1,h.2.2⟩, fun h => ⟨h.1,⟨c,h.1,rfl⟩,h.2⟩⟩

/-- ABC → BBC. Bare B now fails. Either BB or BC is sufficient.
In BBB neither one-sided choice works because BB overlaps itself. -/
theorem duplicates :
    let w := fun _ : Nat => 1
    let t : Task := ⟨[2],[2],[9],[3]⟩
    let u : Task := ⟨[2],[2],[9],[2]⟩
    execute [1,2,3] [1] [2] = some t.src ∧ execute t.src [2] [9] = none ∧
    execute t.src [2,2] [2,9] = some t.dst ∧ execute t.src [2,3] [9,3] = some t.dst ∧
    winners w t true = [(0,0),(1,1)] ∧ minimum w t true = some 16 ∧
    execute u.src [2,2] [2,9] = none ∧ winners w u true = [(0,1)] ∧
    minimum w u false = none ∧ minimum w u true = some 18 := by decide

/-- A stale context can make an otherwise valid request fail. -/
theorem stale :
    execute [1,2,3] [1,2] [1,9] = some [1,9,3] ∧
    execute [4,2,3] [1,2] [1,9] = none ∧
    execute [4,2,3] [2] [9] = some [4,9,3] := by decide

/-- A shorter right context wins at unit weights but not when expensive. -/
theorem strict :
    let t : Task := ⟨[1,2,3,1],[2],[9],[4]⟩
    minimum (fun _ => 1) t false = some 18 ∧ minimum (fun _ => 1) t true = some 16 ∧
    minimum (fun i => if i = 4 then 8 else 1) t true = some 18 := by decide

/-- FOO123 → FOO456 with FOO encoded as 7,8,8. On a long line
two unchanged pieces of width 100 flank a one-atom replacement. -/
theorem short_edit :
    let t : Task := ⟨[],[1,2,3],[4,5,6],[]⟩
    let line : Task := ⟨[],[1],[2],[]⟩
    let w := fun i : Nat => if i = 0 then 100 else 1
    minimum (fun _ => 1) (wide t [7,8,8] []) true = some 24 ∧
    minimum (fun _ => 1) (narrow t [7,8,8] []) true = some 18 ∧
    minimum w (wide line [0] [0]) true = some 414 ∧
    minimum w (narrow line [0] [0]) true = some 14 := by decide

/-- Empty literal search is rejected. An insertion into a nonempty
document can instead preserve adjacent text on both sides of the pair. -/
theorem insertion :
    minimum (fun _ => 1) ⟨[],[],[2],[]⟩ true = none ∧
    minimum (fun _ => 1) ⟨[],[],[2],[3]⟩ true = some 15 ∧
    execute [3] [3] [2,3] = some [2,3] := by decide

end H32.DualContext

/-! H32.29–30. Literal, unique, nonempty old text. The tool sees only
an old/new pair. The evaluator checks the final text and any mandatory
intermediate observations. A rejected attempt invalidates the plan. -/
namespace H32.Schedule

open Splice (Text)

abbrev Job := Text × Text
abbrev Plan := List Job

/-- Recompute all matches on the current file, including overlapping starts. -/
def step (x : Text) (a : Job) : Option Text :=
  DualContext.execute x a.1 a.2

theorem intended (left right : Text) (a : Job)
    (u : BatchResolve.Unique (left ++ a.1 ++ right) a.1) :
    step (left ++ a.1 ++ right) a = some (left ++ a.2 ++ right) := by
  have hit := (BatchResolve.singleton_iff _ _ left.length).mpr
    (And.intro (by simp [List.append_assoc]) u)
  simp only [step, DualContext.execute, hit]
  exact Splice.replace ..

theorem step_iff (x y : Text) (a : Job) :
    step x a = some y ↔ BatchResolve.Unique x a.1 ∧
      ∃ l r, x = l ++ a.1 ++ r ∧ y = l ++ a.2 ++ r := by
  constructor
  · intro h
    have single : ∃ i, BatchResolve.hits x a.1 = [i] := by
      unfold step DualContext.execute at h
      split at h
      · exact ⟨_,by assumption⟩
      · contradiction
    obtain ⟨i,hi⟩ := single
    obtain ⟨pos,u⟩ := (BatchResolve.singleton_iff ..).mp hi
    have split := BatchResolve.split_at x a.1 0 i (Nat.zero_le _) pos
    simp only [List.drop_zero, Nat.sub_zero] at split
    refine ⟨u,_,_,split,?_⟩
    apply Option.some.inj
    apply h.symm.trans
    apply (congrArg (fun z => step z a) split).trans
    exact intended _ _ _ (split ▸ u)
  · rintro ⟨u,l,r,rfl,rfl⟩
    exact intended l r a u

/-- The observable images after each successful call. -/
def run (x : Text) : Plan → Option (List Text)
  | [] => some []
  | a :: rest => do
    let y ← step x a
    return y :: (← run y rest)

structure Task where
  src : Text
  goal : Text
  observe : List Text := []

def passes (t : Task) (p : Plan) : Bool :=
  match run t.src p with
  | none => false
  | some ys => decide (ys.getLast?.getD t.src = t.goal ∧ t.observe.Sublist ys)

theorem passes_iff (t : Task) (p : Plan) :
    passes t p = true ↔ ∃ ys, run t.src p = some ys ∧
      ys.getLast?.getD t.src = t.goal ∧ t.observe.Sublist ys := by
  cases h : run t.src p <;> simp [passes, h]

/-- Select and remove one occurrence at a time. Equal jobs are allowed. -/
def orders {α : Type} [DecidableEq α] : Nat → List α → List (List α)
  | 0, _ => [[]]
  | n+1, xs => xs.flatMap fun a => (orders n (xs.erase a)).map (a :: ·)

theorem orders_iff {α : Type} [DecidableEq α] (n : Nat) (xs p : List α) (len : xs.length = n) :
    p ∈ orders n xs ↔ p.Perm xs := by
  induction n generalizing xs p with
  | zero => simp [List.length_eq_zero_iff.mp len, orders, List.perm_nil]
  | succ n ih =>
    rw [orders, List.mem_flatMap]
    constructor
    · rintro ⟨a,ha,h⟩
      obtain ⟨ys,hy,rfl⟩ := List.mem_map.mp h
      exact List.cons_perm_iff_perm_erase.mpr ⟨ha,
        (ih _ _ (by simp [List.length_erase_of_mem ha,len])).mp hy⟩
    · intro h
      cases p with
      | nil => have := h.length_eq; simp [len] at this
      | cons a ys =>
        obtain ⟨ha,hy⟩ := List.cons_perm_iff_perm_erase.mp h
        exact ⟨a,ha,List.mem_map.mpr ⟨ys,
          (ih _ _ (by simp [List.length_erase_of_mem ha,len])).mpr hy,rfl⟩⟩

/-- Supply [xs] for pure reordering, or all partitions for joint search. -/
def feasible (t : Task) (bases : List Plan) :=
  (bases.flatMap fun xs => orders xs.length xs).filter (passes t)

def Valid (t : Task) (bases : List Plan) (p : Plan) : Prop :=
  (∃ xs ∈ bases, p.Perm xs) ∧ passes t p = true

theorem feasible_iff (t : Task) (bases : List Plan) (p : Plan) :
    p ∈ feasible t bases ↔ Valid t bases p := by
  simp only [feasible, List.mem_filter, List.mem_flatMap, orders_iff _ _ _ rfl, Valid]

def best (price : Plan → Nat) (t : Task) (bases : List Plan) :=
  ((feasible t bases).map price).min?

theorem impossible (price : Plan → Nat) (t : Task) (bases : List Plan) :
    best price t bases = none ↔ ∀ p, ¬ Valid t bases p := by
  rw [best, List.min?_eq_none_iff, List.map_eq_nil_iff, List.eq_nil_iff_forall_not_mem]
  simp only [feasible_iff]

theorem optimum (price : Plan → Nat) (t : Task) (bases : List Plan) (c : Nat) :
    best price t bases = some c ↔
      (∃ p, Valid t bases p ∧ price p = c) ∧ ∀ p, Valid t bases p → c ≤ price p := by
  rw [best, List.min?_eq_some_iff Nat.le_refl
    (fun a b => by rw [Nat.min_def]; split <;> simp) (fun _ _ _ => Nat.le_min)]
  simp only [List.mem_map, feasible_iff]
  constructor
  · exact fun h => ⟨h.1, fun p hp => h.2 _ ⟨p,hp,rfl⟩⟩
  · exact fun h => ⟨h.1, fun _ ⟨p,hp,eq⟩ => eq ▸ h.2 p hp⟩

/-- Each gap is the unchanged text between consecutive targets. -/
def join (a : Job) (gap : Text) (b : Job) : Job :=
  (a.1 ++ gap ++ b.1, a.2 ++ gap ++ b.2)

abbrev Tail := List (Text × Job)

inductive Partition : Job → Tail → Plan → Prop where
  | done (a) : Partition a [] [a]
  | cut {a g b xs p} : Partition b xs p → Partition a ((g,b)::xs) (a::p)
  | fuse {a g b xs p} : Partition (join a g b) xs p → Partition a ((g,b)::xs) p

def windows (a : Job) : Tail → List Plan
  | [] => [[a]]
  | (g,b)::xs => ((windows b xs).map (a :: ·)) ++ windows (join a g b) xs

theorem windows_iff (a : Job) (xs : Tail) (p : Plan) :
    p ∈ windows a xs ↔ Partition a xs p := by
  induction xs generalizing a p with
  | nil =>
    simp only [windows, List.mem_singleton]
    constructor
    · rintro rfl; exact .done _
    · intro h; cases h; rfl
  | cons gb xs ih =>
    obtain ⟨g,b⟩ := gb
    rw [windows, List.mem_append]
    constructor
    · rintro (h|h)
      · obtain ⟨q,hq,rfl⟩ := List.mem_map.mp h
        exact .cut ((ih ..).mp hq)
      · exact .fuse ((ih ..).mp h)
    · intro h
      cases h with
      | cut h => exact .inl (List.mem_map_of_mem ((ih ..).mpr h))
      | fuse h => exact .inr ((ih ..).mpr h)

theorem joint (t : Task) (a : Job) (xs : Tail) (p : Plan) :
    p ∈ feasible t (windows a xs) ↔
      (∃ q, Partition a xs q ∧ p.Perm q) ∧ passes t p = true := by
  simp only [feasible_iff, Valid, windows_iff]

/-- Exogenous additive token widths. One fixed frame per Edit, no Reads
or retries in this search. The price of a copied gap is paid twice. -/
def size (w : Nat → Nat) : Text → Nat
  | [] => 0
  | x::xs => w x + size w xs

theorem size_append (w : Nat → Nat) (xs ys : Text) :
    size w (xs ++ ys) = size w xs + size w ys := by
  induction xs <;> simp_all [size, Nat.add_assoc]

def bill (w : Nat → Nat) : Plan → Nat
  | [] => 0
  | a::p => 12 + size w a.1 + size w a.2 + bill w p

theorem order_price (w : Nat → Nat) (p q : Plan) (h : p.Perm q) :
    bill w p = bill w q := by
  induction h with
  | nil => rfl
  | cons _ _ ih => simp [bill, ih]
  | swap => simp only [bill]; omega
  | trans _ _ ih jh => exact ih.trans jh

theorem threshold (w : Nat → Nat) (a b : Job) (gap : Text) :
    let merged := bill w [join a gap b]
    let separate := bill w [a,b]
    merged + 12 = separate + 2 * size w gap ∧
    (merged < separate ↔ size w gap < 6) ∧
    (merged = separate ↔ size w gap = 6) := by
  simp only [bill, join, size_append]
  omega

/-- Sufficient uniqueness conditions for both plans. The second standalone
job is checked on the intermediate file, even if lengths changed. -/
theorem both (l g r : Text) (a b : Job)
    (ha : BatchResolve.Unique (l ++ a.1 ++ (g ++ b.1 ++ r)) a.1)
    (hb : BatchResolve.Unique (l ++ a.2 ++ g ++ b.1 ++ r) b.1)
    (hm : BatchResolve.Unique (l ++ (join a g b).1 ++ r) (join a g b).1) :
    let src := l ++ a.1 ++ g ++ b.1 ++ r
    let middle := l ++ a.2 ++ g ++ b.1 ++ r
    let goal := l ++ a.2 ++ g ++ b.2 ++ r
    run src [a,b] = some [middle,goal] ∧ run src [join a g b] = some [goal] := by
  have one := intended _ _ a ha
  have two := intended _ _ b hb
  have merged := intended _ _ _ hm
  simp only [List.append_assoc, join] at one two merged ⊢
  simp [run, one, two, merged]

def unitBill := bill (fun _ => 1)
def abc : Task := ⟨[1,2,3],[2,26,3],[]⟩
def ab : Job := ([1],[2])
def bz : Job := ([2],[26])

/-- ABC → BBC makes B ambiguous. Doing B → Z first leaves A unique. -/
theorem bad_order :
    run abc.src [ab,bz] = none ∧
    run abc.src [bz,ab] = some [[1,26,3],abc.goal] ∧
    feasible abc [[ab,bz]] = [[bz,ab]] ∧
    best unitBill abc [[ab,bz]] = some 28 := by
  decide +kernel

/-- A job ambiguous on the original can become feasible on a later file. -/
theorem unlocked :
    let t : Task := ⟨[1,1,2],[4,3],[]⟩
    let a : Job := ([1,2],[3])
    let b : Job := ([1],[4])
    step t.src b = none ∧ feasible t [[a,b]] = [[a,b]] := by
  decide +kernel

/-- The intended second write targets row zero. Its stale A now denotes
row one. A successful tool trace alone would incorrectly pass this plan. -/
theorem drift :
    let t : Task := ⟨[1,2,3],[26,1,3],[]⟩
    let a : Job := ([1,2],[4,1])
    let b : Job := ([1],[26])
    run t.src [a,b] = some [[4,1,3],[4,26,3]] ∧ passes t [a,b] = false ∧
    best unitBill t [[a,b]] = none := by
  decide +kernel

/-- One merged call reaches the same goal but never exposes AZC. -/
theorem barrier :
    let t := {abc with observe := [[1,26,3]]}
    let opts := windows ab [([],bz)]
    best unitBill abc opts = some 16 ∧
    run abc.src [join ab [] bz] = some [abc.goal] ∧
    best unitBill t [[join ab [] bz]] = none ∧
    best unitBill t opts = some 28 := by
  decide +kernel

/-- A gap costing seven tokens exceeds the break-even size. With twins,
both separate orders fail. Merging is the only feasible partition. -/
theorem forced :
    let g := List.replicate 7 8
    let t : Task := ⟨[1] ++ g ++ [1],[4] ++ g ++ [5],[]⟩
    let a : Job := ([1],[4])
    let b : Job := ([1],[5])
    unitBill [a,b] = 28 ∧ best unitBill t [[a,b]] = none ∧
    best unitBill t (windows a [(g,b)]) = some 30 := by
  decide +kernel

/-- Among four partitions the cheapest feasible one merges the last
two targets and executes that window first to remove an ambiguity. -/
theorem three :
    let g := List.replicate 7 8
    let t : Task := ⟨[1] ++ g ++ [1,2],[4] ++ g ++ [5,6],[]⟩
    let a : Job := ([1],[4])
    let b : Job := ([1],[5])
    let c : Job := ([2],[6])
    let opts := windows a [(g,b),([],c)]
    opts.length = 4 ∧ best unitBill t opts = some 30 ∧
    ((feasible t opts).filter fun p => unitBill p == 30) = [[join b [] c,a]] ∧
    passes t [a,join b [] c] = false ∧ passes t [join b [] c,a] = true ∧
    unitBill [join b [] c,a] = 30 ∧ unitBill [join a g (join b [] c)] = 32 := by
  decide +kernel

end H32.Schedule

/-! H32.31. A literal is sent once. Left-to-right non-overlapping
matches come from the input only. An edit that publishes can fail the
external intent test. -/
namespace H32.AllRule

open Splice (Text)

def apply (doc old new : Text) : Option Text :=
  let r := Peri.edit doc old new true
  if r.1 = .commit then some r.2 else none

theorem applied (doc : Text) (a : Nat) (tail new goal : Text) :
    apply doc (a :: tail) new = some goal ↔
      0 < (Peri.scan a tail new doc).1 ∧ (Peri.scan a tail new doc).2 = goal := by
  simp only [apply, Peri.edit]
  split <;> simp_all <;> omega

theorem single (doc : Text) (a b : Nat) :
    Peri.scan a [] [b] doc =
      (doc.count a, doc.map fun x => if x = a then b else x) := by
  induction doc with
  | nil => simp [Peri.scan]
  | cons x xs ih =>
    by_cases eq : x = a <;> simp [Peri.scan, eq, ih, List.count_cons, Nat.add_comm]

/-- Same original targets as an independent per-position task. The
predicate may select only old values. No desired change is a no-op. -/
theorem coverage (doc : Text) (a b : Nat) (target : Nat → Bool)
    (found : a ∈ doc) (change : a ≠ b)
    (legal : ∀ i (h : i < doc.length), target i → doc[i] = a) :
    apply doc [a] [b] = some (doc.mapIdx fun i x => if target i then b else x) ↔
      ∀ i (h : i < doc.length), target i = true ↔ doc[i] = a := by
  rw [applied, single]
  simp only [List.count_pos_iff, found, true_and]
  constructor
  · intro eq i h
    refine ⟨legal i h, fun old => ?_⟩
    have atI := congrArg (fun xs : Text => xs[i]?) eq
    cases t : target i <;> simp [List.getElem?_eq_getElem h, old,t, Ne.symm change] at atI ⊢
  · intro exact
    apply List.ext_getElem (by simp)
    intro i h _
    simp only [List.getElem_map, List.getElem_mapIdx, exact i (by simpa using h)]

/-- Compare one rule with n equally priced correct individual calls.
An all-flag may have any nonnegative price. -/
theorem saving (o v flag u k : Nat) :
    12+flag+o+v < (k+1)*(12+o+v+2*u) ↔
      flag < k*(12+o+v) + (k+1)*(2*u) := by
  rw [Nat.mul_add (k+1) (12+o+v), Nat.succ_mul]
  omega

theorem traps :
    apply [1,1,1] [1,1] [2,3] = some [2,3,1] ∧
    apply [1,1] [1] [1,1] = some [1,1,1,1] ∧
    apply [1,2,1] [1] [9] = some [9,2,9] ∧
    apply [1,2,1] [1] [9] ≠ some [9,2,1] ∧
    apply [1] [] [2] = none := by simp [apply, Peri.edit, Peri.scan]

end H32.AllRule

/-! Exactly one successful literal call. Only the source and desired
postimage are given. No edit site, untrimmed region or context is supplied. -/
namespace H32.SingleMin

open Splice (Text)
open Schedule (Job step step_iff)

/-- Lengths of common prefix and suffix, with no overlap in either text. -/
def cuts (x y : Text) :=
  let n := min x.length y.length
  ((List.range (n+1)).flatMap fun i => (List.range (n-i+1)).map fun j => (i,j)).filter
    fun c => x.take c.1 == y.take c.1 && x.drop (x.length-c.2) == y.drop (y.length-c.2)

def core (x : Text) (c : Nat × Nat) := (x.drop c.1).take (x.length-c.1-c.2)

def requests (x y : Text) : List Job :=
  ((cuts x y).map fun c => (core x c, core y c)).filter fun a => step x a == some y

private theorem boundaries (l u v r : Text) :
    (l.length,r.length) ∈ cuts (l ++ u ++ r) (l ++ v ++ r) := by
  simp only [cuts,List.mem_filter,List.mem_flatMap,List.mem_map,List.mem_range,
    List.length_append,Bool.and_eq_true,beq_iff_eq]
  refine ⟨⟨l.length,by omega,r.length,by omega,rfl⟩,?_⟩
  simp [List.append_assoc, ← List.drop_drop]

/-- The candidate test uses the actual literal executor. Conversely each
successful request supplies a valid split through its unique occurrence. -/
theorem requests_iff (x y : Text) (a : Job) :
    a ∈ requests x y ↔ step x a = some y := by
  rw [requests,List.mem_filter,beq_iff_eq]
  refine ⟨And.right, fun h => ⟨?_,h⟩⟩
  obtain ⟨_,l,r,rfl,rfl⟩ := (step_iff ..).mp h
  refine List.mem_map.mpr ⟨_,boundaries l a.1 a.2 r,?_⟩
  simp [core,List.append_assoc,Nat.add_sub_cancel_left]

def cost (w : Nat → Nat) (a : Job) := DualContext.fee w ⟨[],a.1,a.2,[]⟩
def minimum (w : Nat → Nat) (x y : Text) := ((requests x y).map (cost w)).min?

theorem billing (w : Nat → Nat) (a : Job) : cost w a = Schedule.bill w [a] := by
  have eq (u : Text) : DualContext.mass w u = Schedule.size w u := by
    induction u <;> simp_all [DualContext.mass,Schedule.size]
  simp [cost,DualContext.fee,Schedule.bill,eq]

theorem optimum (w : Nat → Nat) (x y : Text) (n : Nat) :
    minimum w x y = some n ↔
      (∃ a, step x a = some y ∧ cost w a = n) ∧ ∀ a, step x a = some y → n ≤ cost w a := by
  rw [minimum, List.min?_eq_some_iff Nat.le_refl
    (fun a b => by rw [Nat.min_def]; split <;> simp) (fun _ _ _ => Nat.le_min)]
  simp only [List.mem_map, requests_iff]
  exact and_congr_right fun _ =>
    ⟨fun h a ha => h _ ⟨a,ha,rfl⟩, by rintro h _ ⟨a,ha,rfl⟩; exact h a ha⟩

/-- The unavailable case is exact: empty search text is rejected.
A whole-file replacement is always a witness on a nonempty source. -/
theorem impossible (w : Nat → Nat) (x y : Text) :
    minimum w x y = none ↔ x = [] := by
  rw [minimum, List.min?_eq_none_iff, List.map_eq_nil_iff, List.eq_nil_iff_forall_not_mem]
  simp only [requests_iff]
  constructor
  · intro h
    by_cases ne : x = []
    · exact ne
    apply (h (x,y) ((step_iff ..).mpr ⟨?_,[],[],by simp⟩)).elim
    change BatchResolve.Unique x x
    refine ⟨ne,⟨0,by simp⟩,?_⟩
    intro i j hi hj
    have a := congrArg List.length hi
    have b := congrArg List.length hj
    simp only [List.length_take,List.length_drop] at a b
    have := List.length_pos_iff.mpr ne
    omega
  · rintro rfl a
    simp [Schedule.step,DualContext.execute,BatchResolve.hits]

/-- Long line (two 100-token pieces flanking a single changed atom),
deletion, insertion, repeated text, and a common prefix inside FOO123. -/
theorem examples :
    let w := fun i : Nat => if i = 0 then 100 else 1
    minimum w [0,1,0] [0,2,0] = some 14 ∧
    minimum w [1,2,3] [1,3] = some 13 ∧
    minimum w [1,3] [1,2,3] = some 15 ∧
    minimum w [2,2,2] [2,9,2] = some 18 ∧
    minimum w [7,8,8,1,2,3] [7,8,8,4,5,6] = some 18 := by decide

end H32.SingleMin
