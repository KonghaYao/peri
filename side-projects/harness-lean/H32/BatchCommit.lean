import H32.Splice

/-! One file. All writers share one indivisible compare-and-replace of the
revision and complete image. Revisions are unbounded and never reset.
Preparation is private. A process may stop on either side of the operation.
Storage rollback, device durability and multi-file publication are outside
this transition system. -/
namespace H32.BatchCommit

open Splice (Text)

structure Snapshot where
  rev : Nat
  doc : Text
  deriving DecidableEq, Repr

/-- The successful result is a whole replacement at the next revision.
A rejected comparison or failed preparation makes no public write. -/
def publish (base live : Snapshot) (prepared : Option Text) : Option Snapshot :=
  if live = base then prepared.map fun doc => ⟨live.rev + 1, doc⟩ else none

theorem publish_iff (base live : Snapshot) (prepared : Option Text) (s : Snapshot) :
    publish base live prepared = some s ↔
      live = base ∧ prepared = some s.doc ∧ s.rev = base.rev + 1 := by
  cases s
  by_cases h : live = base
  · cases prepared <;> simp [publish, h, eq_comm, and_comm]
  · simp [publish, h]

theorem publish_none (base live : Snapshot) (prepared : Option Text) :
    publish base live prepared = none ↔ live ≠ base ∨ prepared = none := by
  by_cases h : live = base <;> simp [publish, h]

theorem commit_ready (base : Snapshot) (doc : Text) :
    publish base base (some doc) = some ⟨base.rev + 1, doc⟩ := by
  simp [publish]

inductive Cut where
  | before | after | reply
  deriving DecidableEq, Repr

/-- The expected view and private output may differ on every attempt. -/
structure Attempt where
  base : Snapshot
  prepared : Option Text
  cut : Cut
  deriving DecidableEq, Repr

def effect (live : Snapshot) (a : Attempt) : Option Snapshot :=
  if a.cut = .before then none else publish a.base live a.prepared

def advance (live : Snapshot) (a : Attempt) : Snapshot :=
  (effect live a).getD live

/-- A missing reply is distinct from a negative one. -/
def receipt (live : Snapshot) (a : Attempt) : Option Bool :=
  if a.cut = .reply then some (effect live a).isSome else none

theorem effect_iff (live : Snapshot) (a : Attempt) (s : Snapshot) :
    effect live a = some s ↔
      a.cut ≠ .before ∧ live = a.base ∧ a.prepared = some s.doc ∧ s.rev = a.base.rev + 1 := by
  by_cases h : a.cut = .before <;> simp [effect, h, publish_iff]

theorem old_or_new (live : Snapshot) (a : Attempt) :
    advance live a = live ∨
      (live = a.base ∧ a.prepared = some (advance live a).doc ∧
        (advance live a).rev = live.rev + 1) := by
  cases e : effect live a with
  | none => exact Or.inl (by simp [advance, e])
  | some s =>
    obtain ⟨_, hb, hp, hr⟩ := (effect_iff live a s).mp e
    right
    exact ⟨hb, by simpa [advance, e] using hp, by rw [advance, e, Option.getD_some, hr, hb]⟩

theorem no_effect (live : Snapshot) (a : Attempt) :
    advance live a = live ↔ effect live a = none := by
  cases e : effect live a with
  | none => simp [advance, e]
  | some s =>
    obtain ⟨_, hb, _, hr⟩ := (effect_iff live a s).mp e
    have h : s ≠ live := by
      intro he
      rw [he, hb] at hr
      omega
    simp [advance, e, h]

theorem unchanged_iff (live : Snapshot) (a : Attempt) :
    advance live a = live ↔
      a.cut = .before ∨ live ≠ a.base ∨ a.prepared = none := by
  by_cases h : a.cut = .before <;> simp [no_effect, effect, h, publish_none]

theorem receipt_yes (live : Snapshot) (a : Attempt) :
    receipt live a = some true ↔ a.cut = .reply ∧ advance live a ≠ live := by
  rw [Ne, no_effect]
  cases e : effect live a <;> simp [receipt, e]

theorem receipt_no (live : Snapshot) (a : Attempt) :
    receipt live a = some false ↔ a.cut = .reply ∧ advance live a = live := by
  rw [no_effect]
  cases e : effect live a <;> simp [receipt, e]

theorem ambiguous_ack (b : Snapshot) (doc : Text) :
    let x : Attempt := ⟨b, some doc, .before⟩
    let y : Attempt := ⟨b, some doc, .after⟩
    receipt b x = none ∧ receipt b y = none ∧ advance b x = b ∧
      advance b y = ⟨b.rev + 1, doc⟩ ∧ advance b x ≠ advance b y := by
  simp [receipt, advance, effect, commit_ready]
  intro h
  have := congrArg Snapshot.rev h
  simp at this

/-- Any finite interleaving of attempts, stopping at any prefix. -/
def run (live : Snapshot) (xs : List Attempt) : Snapshot :=
  xs.foldl advance live

/-- Record the *requested* revision of each effective write, including
lost acknowledgements. There is no attempt ID or deduplication table. -/
def spent (live : Snapshot) : List Attempt → List Nat
  | [] => []
  | a :: xs =>
    match effect live a with
    | none => spent live xs
    | some s => a.base.rev :: spent s xs

theorem ledger (live : Snapshot) (xs : List Attempt) :
    (run live xs).rev = live.rev + (spent live xs).length ∧
      spent live xs = List.range' live.rev (spent live xs).length := by
  induction xs generalizing live with
  | nil => simp [spent, run]
  | cons a xs ih =>
    change (run (advance live a) xs).rev = _ ∧ _
    cases e : effect live a with
    | none => simpa only [advance, spent, e, Option.getD_none] using ih live
    | some s =>
      obtain ⟨_, hb, _, hr⟩ := (effect_iff live a s).mp e
      obtain ⟨h₁, h₂⟩ := ih s
      simp only [advance, spent, e, Option.getD_some, List.length_cons, List.range'_succ]
      constructor
      · rw [h₁, hr, hb]
        omega
      · rw [hb, ← hr]
        exact congrArg (List.cons a.base.rev) h₂

/-- No two successful writers consume the same revision. They may have
different private images, failure points, and expected snapshots. -/
theorem at_most_once (live : Snapshot) (xs : List Attempt) :
    (spent live xs).Nodup := by
  rw [(ledger live xs).2]
  exact List.nodup_range'

/-- Following an effective write, replaying its base after *any* further
interleaving is rejected, even for a different prepared body. -/
theorem no_replay (live : Snapshot) (a : Attempt) (s : Snapshot)
    (h : effect live a = some s) (xs : List Attempt) (other : Option Text) :
    publish a.base (run s xs) other = none := by
  obtain ⟨_, _, _, hr⟩ := (effect_iff live a s).mp h
  apply (publish_none ..).mpr
  left
  intro bad
  have rev := (ledger s xs).1
  rw [bad] at rev
  omega

theorem stale_retries (live base : Snapshot) (h : live ≠ base) (doc : Text)
    (cuts : List Cut) :
    run live (cuts.map fun c => ⟨base, some doc, c⟩) = live := by
  induction cuts with
  | nil => rfl
  | cons c cs ih =>
    change run (advance live ⟨base, some doc, c⟩) _ = live
    simpa [advance, effect, publish, h] using ih

/-- Isolated retries of one private image cannot expose an intermediate
document. The image is published iff at least one attempt reaches the
primitive. With competing writers use old_or_new at each step. -/
theorem retry_images (base : Snapshot) (doc : Text) (cuts : List Cut) :
    run base (cuts.map fun c => ⟨base, some doc, c⟩) =
      if cuts.all (· == .before) then base else ⟨base.rev + 1, doc⟩ := by
  have stale : (⟨base.rev + 1, doc⟩ : Snapshot) ≠ base := by
    intro bad
    have := congrArg Snapshot.rev bad
    simp at this
  induction cuts with
  | nil => rfl
  | cons c cs ih =>
    change run (advance base ⟨base, some doc, c⟩) _ = _
    cases c
    · simpa [advance, effect] using ih
    · simpa [advance, effect, commit_ready] using stale_retries _ _ stale doc cs
    · simpa [advance, effect, commit_ready] using stale_retries _ _ stale doc cs

/-- Negative control. A body-only conditional write cannot detect a pair
of intervening commits that restore the original contents. -/
def bodyOnly (base live : Snapshot) (doc : Text) : Option Snapshot :=
  if live.doc = base.doc then some ⟨live.rev + 1, doc⟩ else none

theorem aba :
    let x : Snapshot := ⟨0, [1]⟩
    let y : Snapshot := ⟨1, [2]⟩
    let z : Snapshot := ⟨2, [1]⟩
    publish x x (some [2]) = some y ∧ publish y y (some [1]) = some z ∧
      bodyOnly x z [3] = some ⟨3, [3]⟩ ∧ publish x z (some [3]) = none := by decide

/-- Negative control. Reading the full snapshot before acquiring exclusive
write access still leaves an interval for a competing commit. -/
def splitWrite (base checked live : Snapshot) (doc : Text) : Option Snapshot :=
  if checked = base then some ⟨live.rev + 1, doc⟩ else none

theorem split_race :
    let x : Snapshot := ⟨0, [1, 2]⟩
    let y : Snapshot := ⟨1, [1, 3]⟩
    publish x x (some [1, 3]) = some y ∧
      splitWrite x x y [4, 2] = some ⟨2, [4, 2]⟩ ∧
      publish x y (some [4, 2]) = none := by decide

/-- The same current snapshot and own missing receipt can hide either
an effective write or a competitor's identical write. A CAS alone gives
no evidence of authorship. -/
theorem indistinguishable_writer :
    let b : Snapshot := ⟨0, [1]⟩
    let a : Attempt := ⟨b, some [2], .after⟩
    let peer : Attempt := ⟨b, some [2], .reply⟩
    let t := advance b peer
    receipt b a = none ∧ receipt t a = none ∧
      effect b a = some ⟨1, [2]⟩ ∧ effect t a = none ∧
      run b [a, peer] = run b [peer, a] := by decide

end H32.BatchCommit
