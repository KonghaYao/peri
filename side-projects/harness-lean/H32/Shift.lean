import H32.Duel
import H32.AnchorShift
import H32.BlockShift

/-! H32.34. A common *safe* request must satisfy all possible live files
before the caller has identified the displacement. Publication alone does
not establish this. Charges below are for completed, accepted tasks. -/
namespace H32.Shift

open Locator BatchCommit Edit
open DuelCost

/-- The tag is arbitrary. A nontrivial single-row edit has to hit the
actual target position even when the value occurs at many other positions. -/
theorem position (x : Doc) (i j old tag v : Nat) (target : x[j]? = some old)
    (diff : old ≠ v)
    (ok : execute ⟨1,x⟩ (.row i tag v) = some ⟨2,x.set j v⟩) : i = j := by
  rw [RowLocal.attempt] at ok
  split at ok
  · next h =>
    have eq : x.set i v = x.set j v := by simpa using ok
    have here := (List.getElem?_eq_some_iff.mp h).choose
    have same : put x (some i) v = some (x.set j v) := by simp [put,here,eq]
    exact Option.some.inj ((Locator.correct_iff target diff _).mp same)
  · contradiction

/-- A surviving block starts with the changed row. Its trailing context
is part of the literal payload. Neither edit gets to know which prefix
is live. Both goals change just that first row of the block. -/
theorem unknown (p q rest r : Doc) (a v : Nat) (diff : a ≠ v)
    (moved : p.length ≠ q.length)
    (left : BatchResolve.Unique (p ++ (a::rest) ++ r) (a::rest))
    (right : BatchResolve.Unique (q ++ (a::rest) ++ r) (a::rest)) :
    (∀ l ∈ [p,q], Schedule.step (l ++ (a::rest) ++ r) (a::rest,v::rest) =
      some (l ++ (v::rest) ++ r)) ∧
    ¬ ∃ i tag, ∀ l ∈ [p,q],
      execute ⟨1,l ++ (a::rest) ++ r⟩ (.row i tag v) =
        some ⟨2,l ++ (v::rest) ++ r⟩ := by
  constructor
  · intro l hl
    simp at hl
    rcases hl with rfl|rfl
    · exact Schedule.intended _ _ (a::rest,v::rest) left
    · exact Schedule.intended _ _ (a::rest,v::rest) right
  · rintro ⟨i,tag,works⟩
    have atPos (l : Doc) (mem : l ∈ [p,q]) : i = l.length := by
      have h := works l mem
      have goal : (l ++ (a::rest) ++ r).set l.length v = l ++ (v::rest) ++ r := by
        simp [List.append_assoc, List.set_append]
      rw [← goal] at h
      exact position _ _ _ a _ _ (by simp [List.append_assoc]) diff h
    exact moved ((atPos p (by simp)).symm.trans (atPos q (by simp)))

/-- In an opaque-tag extension, even a successful receipt plus the exact
new text need not identify its next credential. Two issuers agree on the
old tag, payload and receipt and give different new labels. -/
theorem receipt :
    let ack := reply ⟨0,[0]⟩ (.row 0 0 1)
    ack.wrote = true ∧ ack.items = [] ∧
    ¬ ∃ recover : Reply → Nat → Nat → Nat,
      ∀ issue : Nat → Nat, (∀ x y, issue x = issue y → x = y) →
        issue 0 = 0 → recover ack 0 1 = issue 1 := by
  refine ⟨by decide,by decide,?_⟩
  rintro ⟨recover,h⟩
  have x := h id (fun _ _ e => e) rfl
  have y := h (fun n => 2*n) (by intro a b h; change 2*a = 2*b at h; omega) rfl
  have impossible := x.symm.trans y
  exact (by decide : id 1 ≠ 2*1) impossible

/-- Every later wave begins after a displacement invalidating earlier
credentials. It only lists distinct targets needed *before the next*
such change. Tags for other waves cannot satisfy this wave's demand.
There is one initial opportunity to append all L tags to the body read. -/
def Plans (L : Nat) (first : List Nat) (later : Demand.Waves) (p : Nat) :=
  ∃ a b, Demand.Available L [first] a ∧ Demand.Fetch later b ∧ p = a+b

def minimum (L : Nat) (first : List Nat) (later : Demand.Waves) :=
  Demand.best L [first] + Demand.ask later

theorem optimal (L : Nat) (first : List Nat) (later : Demand.Waves)
    (fit : ∀ i ∈ first, i < L) :
    Plans L first later (minimum L first later) ∧
    ∀ p, Plans L first later p → minimum L first later ≤ p := by
  obtain ⟨attained,lb⟩ := Demand.optimal L [first] (by simpa using fit)
  refine ⟨⟨_,_,attained,Demand.attained _,rfl⟩,?_⟩
  rintro _ ⟨a,b,fa,fb,rfl⟩
  exact Nat.add_le_add (lb a fa) (Demand.lower fb)

theorem formula (L : Nat) (first : List Nat) (later : Demand.Waves)
    (ne : first ≠ []) (size : first.length ≤ L) :
    minimum L first later = 2*(first.length + later.flatten.length) +
      10*Demand.rounds later + min (2*(L-first.length)) 10 := by
  have one : Demand.rounds [first] = 1 := by cases first <;> simp_all [Demand.rounds]
  simp only [minimum,Demand.best,Demand.ask,one,List.flatten_cons,List.flatten_nil,
    List.append_nil]
  omega

/-- A carried set of k valid tags becomes unavailable for the next wave.
It costs a single batch to buy replacements, not k body reads. -/
def batch (k : Nat) := if k = 0 then 0 else 10 + 2*k

theorem batch_iff (xs : List Nat) :
    Demand.Fetch [xs] (batch xs.length) ∧
    ∀ p, Demand.Fetch [xs] p → batch xs.length ≤ p := by
  have eq : batch xs.length = Demand.ask [xs] := by
    cases xs <;> simp [batch,Demand.ask,Demand.rounds,Nat.mul_add,Nat.add_assoc]
  rw [eq]
  exact ⟨Demand.attained _, fun _ h => Demand.lower h⟩

/-- Single-line rejects are retried only after restoring the evidence.
The successful retry is already in the base price. A silent wrong write
is excluded, never counted as a cheap reject. -/
def repaired (base body k failures : Nat) :=
  Bill.total ⟨body,base + batch k,List.replicate failures (rejectedH 10 0)⟩

theorem recovery (base body k failures c : Nat) :
    repaired base body k failures < c ↔
      base + body + batch k + 30*failures < c := by
  simp only [repaired,Bill.total,List.sum_replicate_nat,rejectedH]
  rw [Nat.mul_comm failures]
  omega

/-- A single tag can be handed back, bought separately, or obtained
with an already required read. The caller is charged only once. -/
def chain (body acquisitions : Nat) := body + rows 100 100 10 0 (12*acquisitions)

theorem long_boundary (body t o : Nat) :
    chain body t < body + exact 100 100 o 10 0 ↔ 600 + 12*t < 100*o := by
  simp only [chain,rows,exact]
  omega

theorem long_examples :
    chain 100 1 = 2912 ∧ chain 100 100 = 4100 ∧
    chain 10000 1 = 12812 ∧ chain 10000 100 = 14000 ∧
    (∀ t, chain 100 t < 3300 ↔ t ≤ 33) ∧
    (∀ t, chain 10000 t < 13200 ↔ t ≤ 33) := by
  simp only [chain,rows]
  refine ⟨trivial,trivial,trivial,trivial,fun t => ?_,fun t => ?_⟩ <;> omega

/-- Same row tariff, one line changed per call. The 12 line targets
have distinct old values. A prefix change, when present, is common to
both traces, outside the 12 priced replacements. -/
def dozen (initial : List Nat) (later : Demand.Waves) :=
  rows 12 12 10 0 (minimum 12 initial later)

theorem dozen_boundary (xs : List Nat) (ws : Demand.Waves)
    (ne : xs ≠ []) (n : xs.length + ws.flatten.length = 12) :
    dozen xs ws < exact 12 12 10 10 0 ↔
      10*Demand.rounds ws + min (2*ws.flatten.length) 10 < 24 := by
  unfold dozen
  rw [formula _ _ _ ne (by omega)]
  simp only [rows,exact]
  omega

theorem schedule_examples :
    dozen (List.range 12) [] = 360 ∧
    dozen [0] [List.range' 1 11] = 380 ∧
    dozen [0] [[1],List.range' 2 10] = 390 ∧
    dozen [0] ((List.range' 1 11).map fun i => [i]) = 480 ∧
    repaired 360 0 11 0 = 392 ∧ repaired 360 0 11 1 = 422 ∧
    repaired 360 100 11 1 = 522 ∧
    (∀ k, repaired 360 0 k 0 < 384 ↔ k < 7) := by
  refine ⟨by decide,by decide,by decide,by decide,by decide,by decide,by decide,?_⟩
  intro k
  rw [recovery]
  unfold batch
  split <;> omega

theorem sparse (xs : List Nat) (ws : Demand.Waves)
    (ne : xs ≠ []) (n : xs.length + ws.flatten.length = 10) :
    rows 10 10 10 0 (minimum 10000 xs ws) = 310 + 10*Demand.rounds ws ∧
    (rows 10 10 10 0 (minimum 10000 xs ws) < 420 ↔ Demand.rounds ws < 11) := by
  rw [formula _ _ _ ne (by omega)]
  simp only [rows]
  omega

theorem retries :
    repaired 28 0 0 0 = 28 ∧ repaired 28 0 1 0 = 40 ∧
    repaired 28 0 0 1 = 58 ∧ repaired 28 0 1 1 = 70 ∧
    repaired 28 100 1 1 = 170 ∧
    repaired 310 0 9 0 = 338 ∧ repaired 310 0 9 1 = 368 ∧
    repaired 310 100 9 1 = 468 ∧
    32 + rejectedC 10 10 10 = 88 ∧
    (∀ k body f o, repaired 28 body k f < exact 1 1 o 10 0 ↔
      6 + body + batch k + 30*f < o) := by
  refine ⟨rfl,rfl,rfl,rfl,rfl,rfl,rfl,rfl,rfl,?_⟩
  intro k body f o
  rw [recovery]
  simp only [exact]
  omega

/-- Two commands for the same logical row and the same resulting file.
Match starts, coordinates and the target's identity are audit evidence,
not additional fields passed to either editor. -/
theorem compare (p q rest r : Doc) (a v : Nat)
    (ready : BatchResolve.Unique (p ++ (a::rest) ++ r) (a::rest)) (diff : a ≠ v) :
    let live := q ++ (a::rest) ++ r
    let goal := q ++ (v::rest) ++ r
    (Schedule.step live (a::rest,v::rest) =
      if BlockShift.clear q (a::rest) then some goal else none) ∧
    Flow.judge goal ⟨⟨1,live⟩,.row p.length a v⟩ =
      if p.length = q.length then .correct
      else if live[p.length]? = some a then .wrong else .rejected := by
  refine ⟨BlockShift.shifted _ _ _ _ _ ready,?_⟩
  have st := AnchorShift.stale p q (a::(rest ++ r)) 1 0 a v (by simp) diff
  simpa [AnchorShift.audit,List.set_append,List.append_assoc] using st

/-- Combine actual stamp comparison with the least valid procurement.
Each pending logical row is counted once and still has its old content. -/
def missing (scope : AnchorShift.Scope) (p q t : Doc) (xs : List Nat) :=
  xs.filter fun i => decide (AnchorShift.issued scope (p ++ t) (p.length+i) ≠
                             AnchorShift.issued scope (q ++ t) (q.length+i))

theorem purchase (scope : AnchorShift.Scope) (p q t : Doc) (xs : List Nat)
    (valid : ∀ i ∈ xs, i < t.length) (distinct : xs.Nodup) :
    let ms := missing scope p q t xs
    let opt := if scope = .content ∨ p.length = q.length then 0 else batch xs.length
    ms.Nodup ∧ Demand.Fetch [ms] opt ∧ ∀ cost, Demand.Fetch [ms] cost → opt ≤ cost := by
  dsimp only
  have len : (missing scope p q t xs).length =
      AnchorShift.refreshes scope p q t xs := by
    simp [missing, AnchorShift.refreshes,List.countP_eq_length_filter]
  have h := batch_iff (missing scope p q t xs)
  rw [len,AnchorShift.refresh_count _ _ _ _ _ valid] at h
  refine ⟨distinct.filter _,?_⟩
  split <;> rename_i cond
  · rw [if_pos cond] at h
    exact h
  · rw [if_neg cond] at h
    exact h

theorem by_targets (ws : Demand.Waves) : Demand.rounds ws ≤ ws.flatten.length := by
  induction ws with
  | nil => exact Nat.le_refl _
  | cons w ws ih => cases w <;> simp [Demand.rounds] at * <;> omega

theorem sparse_limit (xs : List Nat) (ws : Demand.Waves)
    (ne : xs ≠ []) (n : xs.length + ws.flatten.length = 10) :
    let h := rows 10 10 10 0 (minimum 10000 xs ws)
    310 ≤ h ∧ h ≤ 400 ∧ h < exact 10 10 20 10 0 := by
  have := by_targets ws
  have pos := List.length_pos_iff.mpr ne
  dsimp only
  rw [(sparse _ _ ne n).1]
  simp only [exact]
  omega

/-- Eleven successive changes of the prefix can invalidate 66 old
certificates if all future credentials are bought at each step. -/
def eager : Nat → Nat
  | 0 => 0
  | n+1 => batch (n+1) + eager n

theorem repeated_loss (n : Nat) :
    eager n = 10*n + n*(n+1) := by
  induction n with
  | zero => rfl
  | succ n ih =>
    rw [eager,ih,batch,if_neg (Nat.succ_ne_zero n),Nat.mul_succ 10 n]
    simp only [Nat.succ_mul,Nat.mul_succ]
    omega

theorem repeated_examples :
    360 + eager 11 = 602 ∧ 310 + eager 9 = 490 ∧
    10000 + rows 100 100 10 0 (2*100) = 13000 ∧
    repaired 360 0 7 0 = 384 ∧ repaired 360 0 8 0 = 386 ∧
    repaired 28 100 1 0 = 140 ∧
    100 + rows 1 1 10 0 2 = 130 := by decide

/-- Full two-call comparison, including the cost of the first edit. A
mandatory intermediate observation forbids collapsing the two jobs. The
first operation uses the existing all-rows range deletion extension. -/
def afterCut (mode : AnchorShift.Scope) :=
  HashRange.bill 0 (tags 3 [[0,1]]) 10 2 2 +
  rows 1 1 10 0 (batch (AnchorShift.refreshes mode [1] [] [2,3] [0]))

theorem cut :
    Schedule.run [1,2,3] [([1],[]),([2],[9])] = some [[2,3],[9,3]] ∧
    HashRange.erase .all id [1,2,3] 0 1 [1] = some [2,3] ∧
    execute ⟨1,[2,3]⟩ (.row 1 2 9) = none ∧
    execute ⟨1,[2,3]⟩ (.row 0 2 9) = some ⟨2,[9,3]⟩ ∧
    SingleMin.minimum ten [1,2,3] [2,3] = some 22 ∧
    Frontier.best ten [2,3] [9,3] = some 32 ∧
    afterCut .content = 48 ∧ afterCut .coordinate = 60 ∧
    afterCut .coordinate + rejectedH 10 0 = 90 := by decide +kernel

/-- For the external insertion at the same target, compare a unique
one-row literal, a robust two-row literal, and the unmodified row request.
The old slot holds a twin in the second branch. -/
theorem twin :
    Schedule.step [1,4,2,3] ([2],[9]) = some [1,4,9,3] ∧
    Schedule.step [1,2,2,3] ([2,3],[9,3]) = some [1,2,9,3] ∧
    Frontier.best ten [1,2,2,3] [1,2,9,3] = some 52 ∧
    Flow.judge [1,2,9,3] ⟨⟨1,[1,2,2,3]⟩,.row 1 2 9⟩ = .wrong ∧
    Flow.judge [1,2,9,3] ⟨⟨1,[1,2,2,3]⟩,.row 2 2 9⟩ = .correct := by decide +kernel

/-- If an actual read is mandatory, include only the extra label
payload. With a separate acquisition, include the whole exchange. -/
theorem enrich (t u : Nat) :
    (10000 + rows 100 100 10 0 (2*t) < 13200 ↔ t < 200) ∧
    (repaired 28 0 1 0 < exact 1 1 10 10 u ↔ 4 < u) := by
  rw [recovery]
  simp only [rows,exact,show batch 1 = 12 from rfl]
  omega

/-- Count only gaps with a missing next tag, never a refresh after the
last write. The first tag can be bought at the initial observation. -/
theorem reacquire (m : Nat) :
    let ws := List.replicate m [0]
    Plans 30 [0] ws (12*(m+1)) ∧
    ∀ p, Plans 30 [0] ws p → 12*(m+1) ≤ p := by
  have aux : Demand.ask (List.replicate m [0]) = 12*m := by
    induction m with
    | zero => rfl
    | succ m ih =>
      rw [List.replicate_succ]
      simp [Demand.ask,Demand.rounds] at ih ⊢
      omega
  have opt := optimal 30 [0] (List.replicate m [0]) (by simp)
  have eq : minimum 30 [0] (List.replicate m [0]) = 12*(m+1) := by
    rw [minimum,aux,show Demand.best 30 [[0]] = 12 from rfl]
    omega
  rw [eq] at opt
  exact opt

end H32.Shift
