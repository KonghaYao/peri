import H32.Hashline
import H32.Literal

/-! H32.33. The only request is a row coordinate, an ideal row tag,
and the complete replacement line. The identity function below belongs
to the task audit, never to the transmitted request. -/
namespace H32.Demand

open BatchCommit (Snapshot)
open Edit Flow

/-- The target is a logical occurrence with required prior content.
A new tag can satisfy the tool without satisfying this contract. -/
def Safe (s : Snapshot) (owner : Nat → Nat) (target i expected tag v : Nat) :=
  owner i = target ∧ s.doc[i]? = some expected ∧
    execute s (.row i tag v) = some ⟨s.rev+1,s.doc.set i v⟩

theorem safe_iff (s : Snapshot) (owner : Nat → Nat) (target i expected tag v : Nat) :
    Safe s owner target i expected tag v ↔
      owner i = target ∧ s.doc[i]? = some expected ∧ tag = expected := by
  simp only [Safe, RowLocal.attempt]
  by_cases h : s.doc[i]? = some expected <;> simp [h, eq_comm (a := expected)]

theorem changed (s : Snapshot) (owner : Nat → Nat) (target i old v : Nat)
    (lost : s.doc[i]? ≠ some old) :
    execute s (.row i old v) = none ∧ ∀ tag, ¬ Safe s owner target i old tag v := by
  simp [RowLocal.attempt, lost, safe_iff]

/-- Each accepted complete write supplies the next ideal tag from its
own payload. A rejection stops this chain. No further label RPC is used. -/
def reuse (s : Snapshot) (i tag : Nat) : List Nat → Option Snapshot
  | [] => some s
  | v :: vs => (execute s (.row i tag v)).bind (fun t => reuse t i v vs)

theorem reused (s : Snapshot) (i tag : Nat) (vs : List Nat) (seen : s.doc[i]? = some tag) :
    reuse s i tag vs = some ⟨s.rev+vs.length,s.doc.set i (vs.getLastD tag)⟩ := by
  induction vs generalizing s tag with
  | nil =>
    obtain ⟨lt,rfl⟩ := List.getElem?_eq_some_iff.mp seen
    simp [reuse, List.set_getElem_self lt]
  | cons v vs ih =>
    have lt := (List.getElem?_eq_some_iff.mp seen).choose
    rw [List.getLastD_cons]
    simp [reuse, RowLocal.attempt, seen, ih ⟨s.rev+1,s.doc.set i v⟩ v
      (List.getElem?_set_self lt), List.getLastD_cons,
      Nat.add_assoc, Nat.add_left_comm, Nat.add_comm]

abbrev Waves := List (List Nat)

/-- A wave has a deadline before the next disclosure. Deduplicate within
it and exclude earlier live labels. Invalidate affected entries on change. -/
def fresh (cache : List Nat) : List Nat → List Nat
  | [] => []
  | i :: is => if i ∈ cache then fresh cache is else i :: fresh (i :: cache) is

theorem fresh_spec (cache xs : List Nat) :
    (fresh cache xs).Nodup ∧ ∀ i, i ∈ fresh cache xs ↔ i ∈ xs ∧ i ∉ cache := by
  induction xs generalizing cache with
  | nil => simp [fresh]
  | cons a as ih =>
    by_cases h : a ∈ cache
    · simp only [fresh, if_pos h, (ih cache).1, (ih cache).2, List.mem_cons]
      simp only [true_and, and_true, false_and, not_true_eq_false, not_false_eq_true,
        and_false, or_false, not_or]
      intro i
      by_cases e : i = a <;> simp [e,h]
    · simp only [fresh, if_neg h, List.nodup_cons, (ih (a::cache)).1, List.mem_cons,
        (ih (a::cache)).2]
      simp only [true_and, and_true, false_and, not_true_eq_false, not_false_eq_true,
        and_false, or_false, not_or]
      intro i
      by_cases e : i = a <;> simp [e,h]

def misses (cache : List Nat) : Waves → Waves
  | [] => []
  | w :: ws => fresh cache w :: misses (w ++ cache) ws

/-- Use this step only once the affected coordinates are known. Merely
fetching the missing tags does not re-establish the task preconditions. -/
def invalidate (cache affected : List Nat) := cache.filter fun i => !affected.contains i

theorem invalidated (cache affected req : List Nat) (i : Nat) :
    i ∈ fresh (invalidate cache affected) req ↔
      i ∈ req ∧ (i ∉ cache ∨ i ∈ affected) := by
  rw [(fresh_spec _ _).2]
  by_cases h : i ∈ affected <;> simp [invalidate,h]

def rounds (ws : Waves) := (ws.filter fun w => !w.isEmpty).length
def ask (ws : Waves) := 10 * rounds ws + 2 * ws.flatten.length
def best (L : Nat) (ws : Waves) := min (2*L) (ask ws)

/-- After the common body read, choose all L labels immediately, or fetch
only disclosed rows by deadline. Extra copies are billed. No speculative
credits for unseen rows, no carrying tags across independent segments. -/
def fee (calls : Waves) := 10 * calls.length + 2 * calls.flatten.length
inductive Fetch : Waves → Nat → Prop where
  | nil : Fetch [] 0
  | step {w : List Nat} {ws : Waves} {p : Nat} (calls : Waves) (extra : List Nat)
      (covers : calls.flatten.Perm (w ++ extra)) (rest : Fetch ws p) :
      Fetch (w :: ws) (fee calls + p)

theorem lower {ws : Waves} {p : Nat} (h : Fetch ws p) : ask ws ≤ p := by
  induction h with
  | nil => simp [ask,rounds]
  | @step w ws p calls extra covers _ ih =>
    have eq := covers.length_eq
    simp only [List.length_append] at eq
    unfold ask rounds at *
    unfold fee
    simp at ih
    cases w with
    | nil => simp; omega
    | cons a as =>
      have pos : 0 < calls.length := by
        cases calls <;> simp_all
      simp at eq ⊢
      omega

theorem attained (ws : Waves) : Fetch ws (ask ws) := by
  induction ws with
  | nil => exact .nil
  | cons w ws ih =>
    cases w with
    | nil => simpa [fee,ask,rounds] using
        (Fetch.step (w := []) [] [] (by simp) ih)
    | cons a as =>
      have ok := Fetch.step (w := a::as) [a::as] [] (by simp) ih
      rw [show ask ((a::as)::ws) = fee [a::as] + ask ws by simp [fee,ask,rounds]; omega]
      exact ok

def Available (L : Nat) (ws : Waves) (p : Nat) :=
  (p = 2*L ∧ ∀ i ∈ ws.flatten, i < L) ∨ Fetch ws p

theorem optimal (L : Nat) (ws : Waves) (fit : ∀ i ∈ ws.flatten, i < L) :
    Available L ws (best L ws) ∧ ∀ p, Available L ws p → best L ws ≤ p := by
  unfold best
  constructor
  · by_cases h : 2*L ≤ ask ws
    · exact Or.inl ⟨Nat.min_eq_left h,fit⟩
    · rw [Nat.min_eq_right (by omega)]
      exact Or.inr (attained ws)
  · rintro p (⟨rfl,_⟩|h)
    · exact Nat.min_le_left ..
    · exact Nat.le_trans (Nat.min_le_right ..) (lower h)

theorem regions (L : Nat) (ws : Waves) :
    (ask ws < 2*L ↔ ws.flatten.length + 5*rounds ws < L) ∧
    (ask ws = 2*L ↔ ws.flatten.length + 5*rounds ws = L) ∧
    (2*L < ask ws ↔ L < ws.flatten.length + 5*rounds ws) := by
  unfold ask
  omega

/-- Reset only at independent observations. L counts the rows already
returned by the common body read, not every row in the repository. -/
abbrev Segment := Nat × Waves
def optimum (ss : List Segment) := (ss.map fun s => best s.1 s.2).sum

def Schedule : List Segment → Nat → Prop
  | [], p => p = 0
  | (L,ws)::ss, p => ∃ a b, Available L ws a ∧ Schedule ss b ∧ p = a+b

theorem segmented (ss : List Segment) (fit : ∀ s ∈ ss, ∀ i ∈ s.2.flatten, i < s.1) :
    Schedule ss (optimum ss) ∧ ∀ p, Schedule ss p → optimum ss ≤ p := by
  induction ss with
  | nil => simp [Schedule,optimum]
  | cons s ss ih =>
    obtain ⟨L,ws⟩ := s
    obtain ⟨a,b⟩ := optimal L ws (fit (L,ws) (by simp))
    obtain ⟨c,d⟩ := ih (fun t h => fit t (List.mem_cons_of_mem _ h))
    refine ⟨⟨_,_,a,c,rfl⟩,?_⟩
    rintro _ ⟨x,y,h,g,rfl⟩
    exact Nat.add_le_add (b x h) (d y g)

theorem exchange (s : Snapshot) (i tag v : Nat) (width : Nat → Nat) :
    LongPrice.attempt LongPrice.exampleTariff width (.row i tag v)
        (reply s (.row i tag v)).toolError =
      (if s.doc[i]? = some tag then 18 else 20) + width v := by
  by_cases h : s.doc[i]? = some tag <;>
    simp [reply, Reply.toolError, RowLocal.attempt, h, LongPrice.attempt, LongPrice.fields,
      LongPrice.exampleTariff, Tokens.size, Nat.add_right_comm 14 (width v)]

/-- A wrong cached tag may be retried after independent confirmation of
both the original target and expected body. See `changed` for a conflict. -/
theorem retry (s : Snapshot) (owner : Nat → Nat) (target i old stale v : Nat)
    (same : owner i = target) (seen : s.doc[i]? = some old) (diff : stale ≠ old) :
    execute s (.row i stale v) = none ∧ Safe s owner target i old old v := by
  simp [RowLocal.attempt, safe_iff, same, seen, Ne.symm diff]

/-- For equal completed work at common full-line width v, the successful
writes include repaired attempts. Reacquiring one tag in isolation costs
12; extra body observations are charged independently. -/
def spend (labels body n k v : Nat) := labels + body + n*(18+v) + k*(20+v)

theorem recovery_region (ws : Waves) (L n v k body : Nat) :
    spend (ask ws + k*12) body n k v < spend (2*L) 0 n 0 v ↔
      10*rounds ws + 2*ws.flatten.length + body + k*(32+v) < 2*L := by
  simp only [spend, ask, Nat.mul_add, Nat.zero_mul, Nat.mul_comm k 12, Nat.mul_comm k 32,
    Nat.mul_comm k 20]
  omega

/-- A stale label can reject. Refreshing that label and blindly writing
can destroy intervening content. A twin insertion can silently redirect
even a fresh label that exactly equals the original one. -/
theorem adversarial :
    let changedDoc : Snapshot := ⟨1,[1,4,3]⟩
    let twin : Snapshot := ⟨1,[1,2,2,3]⟩
    execute changedDoc (.row 1 2 9) = none ∧
    judge [1,4,3] ⟨changedDoc,.row 1 4 9⟩ = .wrong ∧
    ¬Safe changedDoc id 1 1 2 4 9 ∧
    judge [1,2,9,3] ⟨twin,.row 1 2 9⟩ = .wrong ∧
    ¬Safe twin (fun i => if i = 1 then 7 else if i = 2 then 1 else i) 1 1 2 2 9 ∧
    judge [1,2,9,3] ⟨twin,.row 2 2 9⟩ = .correct := by
  unfold Safe
  decide

theorem examples :
    let together := misses [] [[0,1,2,3,4],[0,0,1]]
    let split := misses [] [[0],[1],[2],[3],[4]]
    ask (misses (invalidate [0,1,2] [1]) [[0,1,2]]) = 12 ∧
    ask together = 20 ∧ ask split = 60 ∧ ask (misses [] [[0],[0],[0]]) = 12 ∧
    best 30 together = 20 ∧ best 30 split = 60 ∧ best 20 split = 40 ∧
    optimum [(30,together),(20,split)] = 60 ∧
    spend (ask together) 0 8 0 10 = 244 ∧ spend (2*30) 0 8 0 10 = 284 ∧
    spend (ask together + 12) 0 8 1 10 = 286 := by decide

end H32.Demand

namespace H32.GroupTags

open BatchCommit (Snapshot)
open Flow Edit
abbrev Site := Nat × Nat
abbrev Tags := Nat → Option Nat

/-- Protocol extension. Only row coordinates, tags and full replacement
lines are sent. Each tag is checked against the same private initial file. -/
def check (s : Snapshot) (tags : Tags) (a : Site) :=
  match tags a.1 with
  | none => false
  | some h => (execute s (.row a.1 h a.2)).isSome

def pack (s : Snapshot) (tags : Tags) (xs : List Site) : Option Snapshot :=
  if xs ≠ [] ∧ (xs.map Prod.fst).Nodup ∧ xs.all (check s tags) then
    some ⟨s.rev+1,xs.foldl (fun d a => d.set a.1 a.2) s.doc⟩
  else none

theorem checked (s : Snapshot) (tags : Tags) (a : Site) :
    check s tags a = true ↔ ∃ t, tags a.1 = some t ∧ s.doc[a.1]? = some t := by
  cases h : tags a.1 <;> simp [check,h,RowLocal.attempt]

private theorem body (xs : List Site) (s : Snapshot) :
    xs.foldl (fun d a => d.set a.1 a.2) s.doc = (xs.foldl RowLocal.update s).doc := by
  induction xs generalizing s with
  | nil => rfl
  | cons a xs ih => exact ih (RowLocal.update s a)

/-- A segment has one disclosure and a mandatory observation boundary.
The cache lists rows with valid prior tags. The tags argument includes
the newly fetched ones. As in Demand.safe_iff, origin is a separate premise. -/
structure Segment where
  s : Snapshot
  tags : Tags
  xs : List Site
  cache : List Nat := []

def Ready (w : Segment) :=
  w.xs ≠ [] ∧ (w.xs.map Prod.fst).Nodup ∧ ∀ a ∈ w.xs, check w.s w.tags a = true

theorem fits (w : Segment) (ok : Ready w) (a : Site) (ha : a ∈ w.xs) :
    a.1 < w.s.doc.length := by
  obtain ⟨_,_,h⟩ := (checked ..).mp (ok.2.2 a ha)
  exact (List.getElem?_eq_some_iff.mp h).choose

/-- Same final text, one publication. No equivalence of intermediate
visibility or revision counts is asserted. -/
theorem equivalent (w : Segment) (ok : Ready w) :
    let t := start keep w.s (w.xs.map RowLocal.plan)
    t.errors = 0 ∧ pack w.s w.tags w.xs = some ⟨w.s.rev+1,t.final.doc⟩ := by
  obtain ⟨_,err,h⟩ := RowLocal.first_only w.xs w.s ok.2.1 (fits w ok)
  exact ⟨err, by rw [pack, if_pos ⟨ok.1,ok.2.1,List.all_eq_true.mpr ok.2.2⟩,body,h]⟩

def needs (w : Segment) := [Demand.fresh w.cache (w.xs.map Prod.fst)]
def payload (width : Nat → Nat) (xs : List Site) := (xs.map fun a => 6 + width a.2).sum
def price (width : Nat → Nat) (groups : List (List Site)) :=
  12 * groups.length + payload width groups.flatten
def least (width : Nat → Nat) (w : Segment) :=
  Demand.best w.s.doc.length (needs w) + price width [w.xs]

/-- Ordered partitions of exactly the same edits. Extra frames cost 12
each. Body reads are common and excluded. -/
def Billed (width : Nat → Nat) (w : Segment) (p : Nat) :=
  ∃ tags groups, Demand.Available w.s.doc.length (needs w) tags ∧
    groups.flatten = w.xs ∧ p = tags + price width groups

theorem optimal (width : Nat → Nat) (w : Segment) (ok : Ready w) :
    Billed width w (least width w) ∧ ∀ p, Billed width w p → least width w ≤ p := by
  have fit : ∀ i ∈ (needs w).flatten, i < w.s.doc.length := by
    intro i hi
    simp [needs, (Demand.fresh_spec _ _).2] at hi
    obtain ⟨u,ha⟩ := hi.1
    exact fits w ok (i,u) ha
  obtain ⟨low,lb⟩ := Demand.optimal _ _ fit
  refine ⟨⟨_,[w.xs],low,by simp,rfl⟩,?_⟩
  rintro _ ⟨tags,groups,h,g,rfl⟩
  have pos : 0 < groups.length := by
    cases groups with
    | nil => exact False.elim (ok.1 g.symm)
    | cons => simp
  apply Nat.add_le_add (lb tags h)
  simp [price,g]
  omega

def SumBill (width : Nat → Nat) : List Segment → Nat → Prop
  | [], p => p = 0
  | w::ws,p => ∃ a b, Billed width w a ∧ SumBill width ws b ∧ p = a+b

theorem segmented (width : Nat → Nat) (ws : List Segment) (ok : ∀ w ∈ ws, Ready w) :
    let total := (ws.map (least width)).sum
    SumBill width ws total ∧ ∀ p, SumBill width ws p → total ≤ p := by
  induction ws with
  | nil => simp [SumBill]
  | cons w ws ih =>
    obtain ⟨a,b⟩ := optimal width w (ok w (by simp))
    obtain ⟨c,d⟩ := ih (fun t h => ok t (List.mem_cons_of_mem _ h))
    refine ⟨⟨_,_,a,c,rfl⟩,?_⟩
    rintro _ ⟨x,y,h,g,rfl⟩
    exact Nat.add_le_add (b x h) (d y g)

theorem savings (width : Nat → Nat) (w : Segment) (groups : List (List Site))
    (nonempty : w.xs ≠ []) (partition : groups.flatten = w.xs) :
    price width groups = price width [w.xs] + 12*(groups.length-1) := by
  have pos : 0 < groups.length := by
    cases groups with
    | nil => exact False.elim (nonempty partition.symm)
    | cons => simp
  simp [price,partition]
  omega

theorem repeated (s : Snapshot) (tags : Tags) (i v u : Nat) :
    pack s tags [(i,v),(i,u)] = none := by simp [pack]

theorem examples :
    let s : Snapshot := ⟨0,List.range 12⟩
    let w : Segment := ⟨s,some,(List.range 12).map (fun i => (i,20)),[]⟩
    let width := fun _ : Nat => 10
    let labels := Demand.best 12 (needs w)
    labels = 24 ∧ labels + price width (w.xs.map fun a => [a]) = 360 ∧
    least width w = 228 ∧ pack s some w.xs = some ⟨1,List.replicate 12 20⟩ ∧
    pack s (fun _ => some 0) [(0,2),(1,3)] = none ∧
    pack s (fun _ => none) [(0,2)] = none ∧
    pack s some [(0,1),(0,2)] = none ∧
    Demand.reuse s 0 0 [1,2] = some ⟨2,s.doc.set 0 2⟩ := by decide

end H32.GroupTags

/-! Exact search between two required images with the same number of
atoms. At each site leave the current atom or install its final value.
No scratch markers, undo, or reordering past an observation boundary.
The command carries literals only. Positions enumerate possible payloads,
never act as guards, and are not sent to the matcher. -/
namespace H32.Frontier

open Splice (Text)

def mix : Text → Text → List Text
  | [], [] => [[]]
  | a::xs,b::ys =>
    (mix xs ys).flatMap fun rest => if a = b then [a::rest] else [a::rest,b::rest]
  | _, _ => []

def distance : Text → Text → Nat
  | a::xs,b::ys => distance xs ys + if a = b then 0 else 1
  | _, _ => 0

theorem closer (x y z : Text) (step : y ∈ mix x z) :
    distance y z ≤ distance x z ∧ (distance y z = distance x z → y = x) := by
  induction x generalizing y z with
  | nil => cases z <;> simp [mix] at step <;> simp [step]
  | cons a xs ih =>
    cases z with
    | nil => simp [mix] at step
    | cons b zs =>
      rw [mix,List.mem_flatMap] at step
      obtain ⟨rest,member,ys⟩ := step
      obtain ⟨le,eq⟩ := ih rest zs member
      by_cases same : a = b
      · simp [same] at ys
        subst y
        simpa [distance,same,le] using eq
      · simp [same] at ys
        rcases ys with rfl|rfl
        · simpa [distance,same,le] using eq
        · simp [distance,same]; omega

def words (x y : Text) :=
  (List.range x.length).flatMap fun i =>
    (List.range (x.length-i)).map fun k =>
      ((x.drop i).take (k+1), (y.drop i).take (k+1))

theorem words_iff (x y : Text) (p : Schedule.Job) :
    p ∈ words x y ↔ ∃ i k : Nat, i+k < x.length ∧
      ((x.drop i).take (k+1), (y.drop i).take (k+1)) = p := by
  simp only [words, List.mem_flatMap, List.mem_range, List.mem_map]
  constructor
  · rintro ⟨i,_,k,_,eq⟩; exact ⟨i,k,by omega,eq⟩
  · rintro ⟨i,k,_,eq⟩; exact ⟨i,by omega,k,by omega,eq⟩

/-- Structural recursion allows small searches to reduce in the kernel.
Each successful test consumes at least one input atom. -/
private def walk (a : Nat) (tail new : Text) : Nat → Text → Nat × Text
  | 0,x => (0,x)
  | _+1,[] => (0,[])
  | k+1,x::xs =>
    if x = a ∧ xs.take tail.length = tail then
      let r := walk a tail new k (xs.drop tail.length)
      (r.1+1,new ++ r.2)
    else
      let r := walk a tail new k xs
      (r.1,x::r.2)

private theorem agrees (a : Nat) (tail new : Text) (k : Nat) (x : Text) (h : x.length ≤ k) :
    walk a tail new k x = Peri.scan a tail new x := by
  induction k generalizing x with
  | zero => simp [List.length_eq_zero_iff.mp (Nat.eq_zero_of_le_zero h),walk,Peri.scan]
  | succ k ih =>
    cases x with
    | nil => simp [walk,Peri.scan]
    | cons x xs =>
      simp only [List.length_cons] at h
      rw [walk, Peri.scan]
      simp only [ih xs (by omega),ih (xs.drop tail.length) (by simp; omega)]

def replaceAll (doc old new : Text) : Option Text :=
  match old with
  | [] => none
  | a::tail =>
    let r := walk a tail new doc.length doc
    if r.1 = 0 then none else some r.2

theorem rule_iff (doc old new : Text) :
    replaceAll doc old new = AllRule.apply doc old new := by
  cases old with
  | nil => rfl
  | cons a tail =>
    simp only [replaceAll, agrees _ _ _ _ _ (Nat.le_refl _), AllRule.apply, Peri.edit]
    split <;> simp

def apply (x : Text) (p : Schedule.Job) (all : Bool) :=
  if all then replaceAll x p.1 p.2 else Schedule.step x p

def cost (w : Nat → Nat) (p : Schedule.Job) (all : Bool) :=
  12 + (if all then 2 else 0) + (p.1.map w).sum + (p.2.map w).sum

def fees (w : Nat → Nat) (x y : Text) :=
  (words x y).flatMap fun p =>
    [false,true].filterMap fun all =>
      if apply x p all = some y then some (cost w p all) else none

theorem fees_iff (w : Nat → Nat) (x y : Text) (d : Nat) :
    d ∈ fees w x y ↔ ∃ p ∈ words x y, ∃ all, apply x p all = some y ∧ cost w p all = d := by
  simp only [fees, List.mem_flatMap, List.mem_filterMap]
  exact exists_congr fun p => and_congr_right fun _ => exists_congr fun b => by
    by_cases hit : apply x p b = some y <;> cases b <;> simp_all

/-- Valid routes have no arbitrary depth bound. A request can fix several
nonadjacent targets in a single call via a rule or one larger window. -/
inductive Route (w : Nat → Nat) (z : Text) : Text → Nat → Prop where
  | done : Route w z z 0
  | next {x y p all b} : y ∈ mix x z → y ≠ x → p ∈ words x y →
      apply x p all = some y → Route w z y b → Route w z x (cost w p all + b)

def terminal (x z : Text) := if x = z then [0] else []
def totals (w : Nat → Nat) (z : Text) : Nat → Text → List Nat
  | 0,x => terminal x z
  | k+1,x => terminal x z ++ ((mix x z).filter (· != x)).flatMap fun y =>
    (fees w x y).flatMap fun a => (totals w z k y).map (a + ·)

theorem complete (w : Nat → Nat) (z : Text) (k : Nat) (x : Text) (n : Nat)
    (enough : distance x z ≤ k) : n ∈ totals w z k x ↔ Route w z x n := by
  have stop (a : Text) (d : Nat) : d ∈ terminal a z ↔ a = z ∧ d = 0 := by
    by_cases e : a = z <;> simp [terminal,e]
  induction k generalizing x n with
  | zero =>
    rw [totals,stop]
    constructor
    · rintro ⟨rfl,rfl⟩; exact .done
    · intro route
      cases route with
      | done => simp
      | next mem ne _ _ _ =>
        obtain ⟨le,eq⟩ := closer _ _ _ mem
        exact False.elim (ne (eq (by omega)))
  | succ k ih =>
    simp only [totals,List.mem_append,stop,List.mem_flatMap,List.mem_filter,bne_iff_ne,
      fees_iff,List.mem_map]
    constructor
    · rintro (⟨rfl,rfl⟩|⟨y,⟨mem,ne⟩,_,⟨p,ok,b,hit,rfl⟩,d,tail,rfl⟩)
      · exact .done
      · obtain ⟨le,eq⟩ := closer _ _ _ mem
        have lt := mt eq ne
        exact .next mem ne ok hit ((ih _ _ (by omega)).mp tail)
    · intro route
      cases route with
      | done => exact .inl ⟨rfl,rfl⟩
      | next mem ne ok hit tail =>
        obtain ⟨le,eq⟩ := closer _ _ _ mem
        have lt := mt eq ne
        exact .inr ⟨_,⟨mem,ne⟩,_,⟨_,ok,_,hit,rfl⟩,_,(ih _ _ (by omega)).mpr tail,rfl⟩

def best (w : Nat → Nat) (x z : Text) := (totals w z (distance x z) x).min?

theorem optimum (w : Nat → Nat) (x z : Text) (n : Nat) :
    best w x z = some n ↔ Route w z x n ∧ ∀ d, Route w z x d → n ≤ d := by
  rw [best,List.min?_eq_some_iff Nat.le_refl
    (fun _ _ => by rw [Nat.min_def]; split <;> simp) (fun _ _ _ => Nat.le_min)]
  simp only [complete w z (distance x z) x _ (Nat.le_refl _)]

end H32.Frontier

namespace H32.Frontier

open Splice (Text)

/-- The first consumed occurrence supplies the same prefix of both texts,
including when a rule subsequently changes other occurrences. -/
private theorem first_hit (a : Nat) (tail new x : Text)
    (pos : 0 < (Peri.scan a tail new x).1) :
    ∃ l r t : Text, x = l ++ (a::tail) ++ r ∧
      (Peri.scan a tail new x).2 = l ++ new ++ t := by
  induction x using Peri.scan.induct a tail new with
  | case1 => simp [Peri.scan] at pos
  | case2 z zs hit _ =>
    have head := List.take_append_drop tail.length zs
    rw [hit.2] at head
    exact ⟨[],zs.drop tail.length,(Peri.scan a tail new (zs.drop tail.length)).2,
      by simp [hit.1,head], by rw [Peri.scan, if_pos hit]; rfl⟩
  | case3 z zs miss ih =>
    rw [Peri.scan, if_neg miss] at pos ⊢
    obtain ⟨l,r,t,hx,hy⟩ := ih pos
    exact ⟨z::l,r,t,by simp [hx],by simp [hy]⟩

/-- A span is only a way to generate literal pairs. Every successful
call between equal-length images occurs in that enumeration. -/
theorem covers (x y : Text) (p : Schedule.Job) (all : Bool) (same : x.length = y.length)
    (hit : apply x p all = some y) : p ∈ words x y := by
  obtain ⟨old,new⟩ := p
  have facts : old ≠ [] ∧ old.length = new.length ∧
      ∃ l r t : Text, x = l ++ old ++ r ∧ y = l ++ new ++ t := by
    cases all with
    | false =>
      obtain ⟨u,l,r,h,g⟩ := (Schedule.step_iff ..).mp hit
      refine ⟨u.1,?_,l,r,r,h,g⟩
      simp [h,g] at same
      omega
    | true =>
      change replaceAll x old new = some y at hit
      rw [rule_iff] at hit
      cases old with
      | nil => contradiction
      | cons a tail =>
        obtain ⟨pos,eq⟩ := (AllRule.applied ..).mp hit
        refine ⟨by simp,?_, eq ▸ first_hit a tail new x pos⟩
        have h := Peri.length_eq a tail new x
        dsimp only at h
        rw [eq, same] at h
        exact Nat.eq_of_mul_eq_mul_left pos (Nat.add_left_cancel h)
  obtain ⟨nz,len,l,r,t,rfl,rfl⟩ := facts
  apply (words_iff ..).mpr
  have pos := List.length_pos_iff.mpr nz
  refine ⟨l.length,old.length-1, by simp; omega,?_⟩
  rw [Nat.sub_add_cancel pos]
  simp only [List.append_assoc,List.drop_left, List.take_left]
  rw [len, List.take_left]

end H32.Frontier

namespace H32.Distinct
open Splice (Text)
open DualContext (mass)
open Frontier

def Unique (x : Text) := ∀ a, a ≠ 0 → x.count a ≤ 1
def owing (w : Nat → Nat) (a : Nat) := if a = 0 then 0 else w a + w 0
def debt (w : Nat → Nat) (x : Text) := mass (owing w) x

private theorem mixed (x y : Text) (n : Nat) (h : y ∈ mix x (List.replicate n 0)) :
    y.length = x.length ∧ ∀ a, a ≠ 0 → y.count a ≤ x.count a := by
  induction x generalizing y n with
  | nil => cases n <;> simp [List.replicate_succ,mix] at h <;> simp [h]
  | cons a xs ih =>
    cases n with
    | zero => simp [mix] at h
    | succ n =>
      rw [List.replicate_succ,mix,List.mem_flatMap] at h
      obtain ⟨r,hr,hy⟩ := h
      obtain ⟨len,bound⟩ := ih r n hr
      have e : y = a::r ∨ y = 0::r := by split at hy <;> simp_all
      rcases e with rfl|rfl <;> refine ⟨by simp [len],fun b ne => ?_⟩ <;>
        specialize bound b ne <;> simp [List.count_cons,Ne.symm ne] <;> omega

private theorem app (f : Nat → Nat) (x y : Text) :
    mass f (x ++ y) = mass f x + mass f y := by
  induction x <;> simp_all [mass,Nat.add_assoc]

private theorem atom (f : Nat → Nat) (a : Nat) (x : Text) :
    mass f (a::x) = f a + mass f x := by simp [mass]

/-- The scan never consumes an input atom twice. Its accounting holds
for arbitrary additive weights, including counts of one specific value. -/
private theorem scan (a : Nat) (tail new x : Text) (f : Nat → Nat) :
    let r := Peri.scan a tail new x
    r.1 * mass f (a::tail) ≤ mass f x ∧
      mass f r.2 + r.1 * mass f (a::tail) = mass f x + r.1 * mass f new := by
  induction x using Peri.scan.induct a tail new with
  | case1 => simp [Peri.scan]
  | case2 b xs h ih =>
    have eq := app f (xs.take tail.length) (xs.drop tail.length)
    rw [List.take_append_drop,h.2] at eq
    simp only [Peri.scan, if_pos h, Nat.succ_mul, app, atom] at *
    rw [h.1]
    omega
  | case3 b xs h ih =>
    simp only [Peri.scan, if_neg h, atom] at *
    omega

private theorem account (x y : Text) (p : Schedule.Job) (all : Bool)
    (ok : Frontier.apply x p all = some y) :
    ∃ k, 0 < k ∧ ∀ f, k * mass f p.1 ≤ mass f x ∧
      mass f y + k * mass f p.1 = mass f x + k * mass f p.2 := by
  cases all with
  | false =>
    obtain ⟨_,l,r,rfl,rfl⟩ := (Schedule.step_iff ..).mp ok
    exact ⟨1,by decide,fun f => by simp only [app,Nat.one_mul]; omega⟩
  | true =>
    rcases p with ⟨_|⟨a,t⟩,new⟩
    · simp [Frontier.apply,replaceAll] at ok
    · change replaceAll x (a::t) new = some y at ok
      rw [rule_iff,AllRule.applied] at ok
      exact ⟨_,ok.1,fun f => by rw [← ok.2]; exact scan a t new x f⟩

private theorem point (a : Nat) (x : Text) :
    mass (fun b => if b = a then 1 else 0) x = x.count a := by
  induction x with
  | nil => rfl
  | cons b xs ih => simp [atom,ih,List.count_cons,Nat.add_comm]

private theorem pay (w : Nat → Nat) (x y : Text) (len : x.length = y.length) :
    debt w x ≤ mass w x + mass w y + debt w y := by
  unfold debt
  induction x generalizing y with
  | nil => simp [mass]
  | cons a xs ih =>
    cases y with
    | nil => simp at len
    | cons b ys =>
      specialize ih ys (by simpa using len)
      simp only [atom,owing]
      split <;> split <;> subst_vars <;> omega

private theorem decrease (w : Nat → Nat) (x y : Text) (p : Schedule.Job) (all : Bool)
    (u : Unique x) (len : y.length = x.length) (word : p ∈ words x y)
    (ok : Frontier.apply x p all = some y) :
    12 + debt w x ≤ cost w p all + debt w y := by
  obtain ⟨k,pos,h⟩ := account x y p all ok
  have eq := (h (owing w)).2
  change debt w y + k * debt w p.1 = debt w x + k * debt w p.2 at eq
  change _ ≤ (12 + _ + mass w p.1 + mass w p.2) + _
  by_cases one : k = 1
  · have same : p.1.length = p.2.length := by
      obtain ⟨i,j,_,rfl⟩ := (words_iff ..).mp word
      simp [len]
    have := pay w _ _ same
    simp [one] at eq
    omega
  · have allZero : ∀ a ∈ p.1, a = 0 := by
      intro a ha
      apply Classical.byContradiction
      intro ne
      have bound := (h (fun b => if b = a then 1 else 0)).1
      rw [point,point] at bound
      have := Nat.mul_le_mul_left k (List.count_pos_iff.mpr ha)
      specialize u a ne
      omega
    have zero : debt w p.1 = 0 := by
      suffices ∀ t : Text, (∀ a ∈ t, a = 0) → debt w t = 0 from this _ allZero
      intro t ht
      induction t with
      | nil => rfl
      | cons a as ih =>
        specialize ih (fun b hb => ht b (List.mem_cons_of_mem _ hb))
        rw [debt,atom,ht a (by simp)]
        change 0 + debt w as = 0
        omega
    rw [zero,Nat.mul_zero] at eq
    omega

private theorem bound (w : Nat → Nat) (x : Text) (n d : Nat)
    (route : Route w (List.replicate n 0) x d) (u : Unique x) :
    debt w x ≤ d ∧ (x ≠ List.replicate n 0 → 12 + debt w x ≤ d) := by
  induction route with
  | done => simp [debt,mass,owing]
  | @next x y p all b mix _ word ok _ ih =>
    obtain ⟨len,cnt⟩ := mixed x y n mix
    have rem := (ih (fun a ne => Nat.le_trans (cnt a ne) (u a ne))).1
    have := decrease w x y p all u len word ok
    omega

theorem lower (w : Nat → Nat) (x : Text) (n d : Nat) (route : Route w (List.replicate n 0) x d)
    (uniq : Unique x) (ne : x ≠ List.replicate n 0) : 12 + debt w x ≤ d :=
  (bound w x n d route uniq).2 ne

private theorem target (x : Text) :
    List.replicate x.length 0 ∈ mix x (List.replicate x.length 0) := by
  induction x with
  | nil => simp [mix]
  | cons a xs ih =>
    rw [List.length_cons,List.replicate_succ,mix,List.mem_flatMap]
    refine ⟨_,ih,?_⟩
    split <;> simp_all

theorem body (w : Nat → Nat) (x : Text) (nz : 0 ∉ x) :
    debt w x = mass w x + mass w (List.replicate x.length 0) := by
  unfold debt
  induction x with
  | nil => rfl
  | cons a xs ih =>
    simp only [List.mem_cons,not_or] at nz
    simp only [atom,owing,if_neg (Ne.symm nz.1),ih nz.2,List.length_cons,List.replicate_succ]
    omega

/-- One ordinary literal window attains the lower bound without enumerating
plans. The lower bound includes arbitrary mixtures of single and all rules. -/
theorem whole (w : Nat → Nat) (x : Text) (uniq : Unique x) (ne : x ≠ []) (nz : 0 ∉ x) :
    best w x (List.replicate x.length 0) = some (12 + debt w x) := by
  have pos := List.length_pos_iff.mpr ne
  have diff : x ≠ List.replicate x.length 0 := by
    intro h
    exact nz (h.symm ▸ (List.mem_replicate.mpr ⟨by omega,rfl⟩ : 0 ∈ List.replicate x.length 0))
  rw [optimum]
  refine ⟨?_,fun d r => lower w x _ d r uniq diff⟩
  let p : Schedule.Job := (x,List.replicate x.length 0)
  have word : p ∈ words x (List.replicate x.length 0) := by
    apply (words_iff ..).mpr
    exact ⟨0,x.length-1,by omega,by simp [p,show x.length-1+1 = x.length by omega]⟩
  have ok : Frontier.apply x p false = some (List.replicate x.length 0) := by
    apply (Schedule.step_iff ..).mpr
    refine ⟨⟨ne,⟨0,by simp [p]⟩,?_⟩,[],[],by simp [p],by simp [p]⟩
    intro i j hi hj
    have a := congrArg List.length hi
    have b := congrArg List.length hj
    simp only [p,List.length_take,List.length_drop] at a b
    omega
  have route := Route.next (w := w) (target x) (Ne.symm diff) word ok .done
  simpa [cost,p,body w x nz,mass,Nat.add_assoc] using route

theorem of_nodup (x : Text) (h : x.Nodup) : Unique x := by
  intro a ne
  induction x with
  | nil => simp
  | cons b xs ih =>
    obtain ⟨no,rest⟩ := List.nodup_cons.mp h
    by_cases same : b = a
    · subst b
      simp [List.count_cons,List.count_eq_zero_of_not_mem no]
    · simpa [List.count_cons,same] using ih rest

theorem twelve (o v : Nat) :
    best (fun a => if a = 0 then v else o) (List.range' 1 12) (List.replicate 12 0) =
      some (12 + 12*(o+v)) := by
  have h := whole (fun a => if a = 0 then v else o) (List.range' 1 12)
    (of_nodup _ (by decide)) (by decide) (by decide)
  rw [List.length_range'] at h
  rw [h]
  simp [debt,mass,owing,List.range'_succ]
  omega

private theorem pairs (l r : Text) (a b : Nat) (diff : a ≠ b) :
    mix (l ++ a::r) (l ++ b::r) = [l ++ a::r,l ++ b::r] := by
  have same : mix r r = [r] := by induction r <;> simp_all [mix]
  induction l with
  | nil => simp [mix,same,diff]
  | cons x xs ih => simp [mix,ih]

private theorem present (w : Nat → Nat) (a : Nat) (x : Text) (h : a ∈ x) :
    w a ≤ mass w x := by
  induction x with
  | nil => contradiction
  | cons b bs ih =>
    rw [atom]
    rcases List.mem_cons.mp h with e|m
    · subst b; omega
    · exact Nat.le_trans (ih m) (Nat.le_add_left ..)

/-- A required intermediate image differs in exactly one unsplittable
atom. Even a global replacement must send both changed symbols. -/
theorem isolated (w : Nat → Nat) (l r : Text) (a b : Nat) (diff : a ≠ b)
    (valid : BatchResolve.Unique (l ++ a::r) [a]) :
    best w (l ++ a::r) (l ++ b::r) = some (12 + w a + w b) := by
  have hit : Frontier.apply (l ++ a::r) ([a],[b]) false = some (l ++ b::r) := by
    apply (Schedule.step_iff ..).mpr
    exact ⟨valid,l,r,by simp⟩
  have changed : l ++ b::r ≠ l ++ a::r := by simp [Ne.symm diff]
  rw [optimum]
  constructor
  · have q := Route.next (w := w) (z := l ++ b::r)
      (by rw [pairs _ _ _ _ diff]; simp) changed
      (covers _ _ _ _ (by simp) hit) hit .done
    simpa [cost] using q
  · intro d route
    generalize src : l ++ a::r = x at route
    cases route with
    | done => exact (changed src.symm).elim
    | @next x y p all k step ne _ ok _ =>
      subst x
      rw [pairs _ _ _ _ diff] at step
      have target := List.mem_singleton.mp ((List.mem_cons.mp step).resolve_left ne)
      subst y
      obtain ⟨j,_,h⟩ := account _ _ _ _ ok
      have take := (h (fun x => if x = a then 1 else 0)).2
      have put := (h (fun x => if x = b then 1 else 0)).2
      simp only [point,List.count_append,List.count_cons,beq_iff_eq,if_pos rfl,if_pos True.intro,
        if_neg diff,if_neg (Ne.symm diff)] at take put
      have pa : a ∈ p.1 := by
        by_cases h0 : p.1.count a = 0
        · rw [h0,Nat.mul_zero] at take; omega
        · apply List.count_pos_iff.mp; omega
      have pb : b ∈ p.2 := by
        by_cases h0 : p.2.count b = 0
        · rw [h0,Nat.mul_zero] at put; omega
        · apply List.count_pos_iff.mp; omega
      have left := present w a _ pa
      have right := present w b _ pb
      simp only [cost, mass] at *
      omega

end H32.Distinct

namespace H32.Demand

/-- Both streams look identical at the initial purchase. An online
choice at that point cannot attain both hindsight minima. -/
theorem hindsight :
    let choose := fun (pre : Bool) (ws : Waves) => if pre then 60 else ask ws
    let short := [[0]]
    let long := [[0],[1],[2],[3],[4],[5]]
    best 30 short = 12 ∧ best 30 long = 60 ∧
      ¬ ∃ pre, choose pre short = best 30 short ∧ choose pre long = best 30 long := by
  decide

end H32.Demand

/-! Different request grammars. Only their bills and independently
verified postimages are compared. D counts labels actually purchased.
Costs exclude a common body read unless a test explicitly adds it back. -/
namespace H32.DuelCost

def tags (L : Nat) (waves : Demand.Waves) := Demand.best L (Demand.misses [] waves)

def rows (groups n v e d : Nat) := d + 12*groups + n*(6+v+e)
def exact (calls n o v copied : Nat) := 12*calls + n*(o+v) + 2*copied

/-- Per-success variable fields include old/new occurrences actually
sent, not logical sites affected by a replace-all. Failures include their
diagnostic; the successful retry already occurs in the successful bill. -/
structure Bill where
  reads : Nat
  success : Nat
  refusals : List Nat

def Bill.total (b : Bill) := b.reads + b.success + b.refusals.sum

def rejectedC (o v ctx : Nat) (all : Bool := false) :=
  16 + (if all then 2 else 0) + o + v + 2*ctx
def rejectedH (v e : Nat) := 20 + v + e

/-- Ordinary text edits, with disjoint changed fields emitted once.
Copied gaps and context are charged on both sides. x,y include all
non-common reads and failures, excluding the initial d label tokens. -/
theorem crossing (c g n o v e u d x y : Nat) :
    y + rows g n v e d < x + exact c n o v u ↔
      y+d+12*g+n*(6+e) < x+12*c+n*o+2*u := by
  simp only [rows,exact,Nat.mul_add]
  omega

theorem special (n o v e u d : Nat) :
    (rows n n v e d < exact n n o v u ↔ d + n*(6+e) < n*o+2*u) ∧
    (rows 1 n v e d < exact 1 n o v 0 ↔ d + n*(6+e) < n*o) ∧
    (rows 1 n v e d < 14+o+v ↔ d+n*(6+v+e) < 2+o+v) := by
  simp only [rows,exact,Nat.mul_add]
  omega

/-- A single full-line retry after one stale tag, a separate missing-tag
fetch, and a body check. The last part of the theorem is the strict flip. -/
theorem failures (c h o v e u rc rh kc kh : Nat) :
    let a : Bill := ⟨rc,c,List.replicate kc (rejectedC o v u)⟩
    let b : Bill := ⟨rh + 12*kh,h,List.replicate kh (rejectedH v e)⟩
    b.total < a.total ↔
      h + rh + kh*(32+v+e) < c + rc + kc*(16+o+v+2*u) := by
  simp only [Bill.total, rejectedC, rejectedH, List.sum_replicate_nat, Nat.mul_add,
    Nat.mul_comm kh 20, Nat.mul_comm kh 32, Bool.false_eq_true, ↓reduceIte, Nat.add_zero]
  omega

def ten (_ : Nat) := 10

/-- 01. Single occurrence and whole-class goals have opposite winners.
The BB→BZ rule consumes a disjoint match once on BBB; an overlapping
uniqueness test rejects that same literal. -/
theorem repeats :
    SingleMin.minimum ten [2,2,2] [2,9,2] = some 72 ∧
    Frontier.replaceAll [2,2,2] [2,2] [2,9] = some [2,9,2] ∧
    Frontier.best ten [2,2,2] [2,9,2] = some 54 ∧
    Frontier.best ten [2,2,2] [9,9,9] = some 34 ∧
    rows 1 1 10 0 (tags 3 [[1]]) = 34 ∧ rows 1 3 10 0 (tags 3 [[0,1,2]]) = 66 := by
  decide +kernel

/-- 02,03. An indivisible old atom; deletion of 64 different rows.
The full-check deletion extension pays for every required tag. -/
theorem long :
    Frontier.best (fun a => if a = 2 then 100 else 10) [1,2,3] [1,9,3] = some 122 ∧
    rows 1 1 10 0 (tags 3 [[1]]) = 34 ∧
    SingleMin.minimum ten (List.range 66) [0,65] = some 652 ∧
    HashRange.bill 0 (tags 64 [List.range 64]) 10 (64*2) 2 = 268 := by decide +kernel

/-- 04,05,06. Independent single publications; cached evidence after
an unrelated change; then 100 dependent writes with one common read. -/
theorem reuse :
    exact 12 12 10 10 0 = 384 ∧ rows 12 12 10 0 (tags 12 [List.range 12]) = 360 ∧
    Frontier.best ten [4,2,3] [4,9,3] = some 32 ∧ rows 1 1 10 0 0 = 28 ∧
    rows 1 1 10 0 (Demand.ask [[1]]) = 40 ∧
    100 + exact 100 100 10 10 0 = 3300 ∧
    100 + rows 100 100 10 0 (tags 30 (List.replicate 100 [0])) = 2912 := by decide +kernel

/-- 07. Seeing BBC is a goal boundary, not an automatic paid body read.
Skipping it allows a single joint edit. A failed bare attempt is extra. -/
theorem dependency :
    Frontier.best ten [1,2,3] [2,2,3] = some 32 ∧
    Frontier.best ten [2,2,3] [2,9,3] = some 52 ∧
    Frontier.best ten [1,2,3] [2,9,3] = some 52 ∧
    rows 2 2 10 0 (tags 3 [[0],[1]]) = 62 ∧
    rows 1 2 10 0 (tags 3 [[0,1]]) = 50 ∧
    Bill.total ⟨0,32+52,[rejectedC 10 10 0]⟩ = 120 ∧
    Bill.total ⟨100,32+52,[rejectedC 10 10 0]⟩ = 220 := by decide +kernel

/-- 08,09. Same number of sites, different disclosure and frame counts. -/
theorem groups :
    exact 10 10 20 10 0 = 420 ∧
    rows 10 10 10 0 (tags 10000 [List.range 10]) = 310 ∧
    rows 10 10 10 0 (tags 10000 ((List.range 10).map fun i => [i])) = 400 ∧
    rows 1 12 10 0 (tags 12 [List.range 12]) = 228 ∧
    exact 1 12 10 10 0 = 252 ∧ exact 1 12 5 10 0 = 192 ∧
    ∀ o, rows 1 12 10 0 24 < exact 1 12 o 10 0 ↔ 9 ≤ o := by
  refine ⟨by decide,by decide,by decide,by decide,by decide,by decide,fun o => ?_⟩
  simp [rows,exact,Nat.mul_add]
  omega

/-- 10,11. Each of 100 fresh observations invalidates prior tags.
If the same observations preserve the cache, the ordering reverses. -/
theorem frequency :
    Frontier.best (fun _ => 5) [1] [2] = some 22 ∧ rows 1 1 5 0 (tags 1 [[0]]) = 25 ∧
    10000 + exact 100 100 10 10 0 = 13200 ∧
    10000 + rows 100 100 10 0 (100*tags 30 [[0]]) = 14000 ∧
    10000 + rows 100 100 10 0 (tags 30 (List.replicate 100 [0])) = 12812 := by decide +kernel

/-- 12,13. Known displacement, or a refresh with identity checked.
Only the last example treats the atoms as fragments inside one line. -/
theorem drift :
    Frontier.best ten [1,4,2,3] [1,4,9,3] = some 32 ∧
    rows 1 1 10 0 0 = 28 ∧
    Bill.total ⟨12,28,[rejectedH 10 0]⟩ = 70 ∧
    Frontier.best (fun i => if i = 0 then 100 else 1) [0,1,0] [0,2,0] = some 14 ∧
    rows 1 1 1 200 (tags 1 [[0]]) = 221 := by decide +kernel

/-- Endpoint-only checking changes the task. It is cheap even with
on-demand pricing, but the hidden interior change is then undetectable. -/
theorem windows :
    HashRange.bill 0 (tags 66 [List.range' 1 64]) 10 (64*2) 2 = 272 ∧
    HashRange.bill 0 (tags 64 [[0,63]]) 10 4 2 = 30 ∧
    rows 10 10 10 0 (tags 10000 ((List.range 10).map fun i => [i])) = 400 ∧
    rows 10 10 10 0 (tags 10 [List.range 10]) = 300 ∧
    rows 1 1 5 0 0 = 23 ∧ exact 1 1 1 1 200 = 414 := by decide +kernel

/-- Over 100 required reads with one live target per segment, each
refresh costs 12. The 34th refresh changes the winner. -/
theorem resets (t : Nat) :
    10000 + rows 100 100 10 0 (12*t) < 10000 + exact 100 100 10 10 0 ↔
      t ≤ 33 := by
  simp only [rows, exact]
  omega

/-- H32.26 cases 01, 03 and 07, varying the common symbol width. -/
theorem cutoffs (w : Nat) :
    (rows 1 1 w 0 6 < min (exact 1 3 w w 0) (14+4*w) ↔ 4 ≤ w) ∧
    (268 < exact 1 64 w 0 0 ↔ 4 < w) ∧
    (rows 2 2 w 0 6 < exact 2 2 w w w ↔ 18 < 4*w) ∧
    (rows 1 2 w 0 6 < exact 1 2 w w 0 ↔ 9 < w) := by
  simp only [rows, exact]
  omega

end H32.DuelCost
