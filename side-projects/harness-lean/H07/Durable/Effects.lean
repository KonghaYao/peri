import Init

/-!
One authorized, non-idempotent write against a remote service. The old request
has settled by recovery. The committed local prefix and all unrelated signals
are fixed. We model the success path and its crash cuts, not an actual retry
policy in Peri. The keyed target below is a separate protocol.
-/

namespace H07.Durable.Effects

inductive Event where
  | send | commit | reply | save
  deriving DecidableEq, Repr

/-- A crash at the end of a prefix, after send. In the shortest prefix
the request is lost. No subsequent delayed commit in this model. -/
def Cut (t : List Event) : Prop :=
  [.send] <+: t ∧ t <+: [.send, .commit, .reply, .save]

def writes (t : List Event) : Nat := t.count .commit

/-- Only the committed exchange survives locally. A reply alone is volatile. -/
def history (t : List Event) : List Event := t.filter (· == .save)

/-- Each additional successful non-idempotent execution adds one effect. -/
def Exact {α : Type} (observe : List Event → α) (plan : α → Nat) : Prop :=
  ∀ t, Cut t → writes t + plan (observe t) = 1

def Safe {α : Type} (observe : List Event → α) (plan : α → Nat) : Prop :=
  ∀ t, Cut t → writes t + plan (observe t) ≤ 1

theorem one_attempt {t : List Event} (h : Cut t) : writes t ≤ 1 :=
  Nat.le_trans (h.2.sublist.count_le Event.commit) (by decide)

theorem lost_request : Cut [.send] := by
  exact ⟨List.prefix_refl _, ⟨[.commit, .reply, .save], rfl⟩⟩

theorem lost_reply : Cut [.send, .commit] := by
  exact ⟨⟨[.commit], rfl⟩, ⟨[.reply, .save], rfl⟩⟩

theorem volatile_reply :
    Cut [.send, .commit, .reply] ∧ history [.send, .commit, .reply] = [] ∧
      writes [.send, .commit, .reply] = 1 :=
  ⟨⟨⟨[.commit, .reply], rfl⟩, ⟨[.save], rfl⟩⟩, rfl, rfl⟩

theorem durable_reply :
    Cut [.send, .commit, .reply, .save] ∧
    history [.send, .commit, .reply, .save] = [.save] ∧
    writes [.send, .commit, .reply, .save] = 1 :=
  ⟨⟨⟨[.commit, .reply, .save], rfl⟩, List.prefix_refl _⟩, rfl, rfl⟩

theorem indistinguishable :
    ∃ s t, Cut s ∧ Cut t ∧ history s = history t ∧ writes s = 0 ∧ writes t = 1 :=
  ⟨[.send], [.send, .commit], lost_request, lost_reply, rfl, rfl, rfl⟩

/-- The observation must determine the previous effect count. The reverse
direction is an existence statement, not an executable reconciliation API. -/
theorem exact_iff_distinguishes {α : Type} (observe : List Event → α) :
    (∃ plan, Exact observe plan) ↔
    ∀ s t, Cut s → Cut t → observe s = observe t → writes s = writes t := by
  constructor
  · rintro ⟨plan, ok⟩ s t hs ht same
    have a := ok s hs
    have b := ok t ht
    rw [same] at a
    exact Nat.add_right_cancel (a.trans b.symm)
  · intro distinguish
    classical
    let seen (v : α) := ∃ u, Cut u ∧ observe u = v ∧ writes u = 1
    refine ⟨fun v => if seen v then 0 else 1, ?_⟩
    intro t ht
    have bound := one_attempt ht
    by_cases h : seen (observe t)
    · simp only [if_pos h]
      obtain ⟨u, hu, eq, done⟩ := h
      exact (distinguish u t hu ht eq).symm.trans done
    · simp only [if_neg h]
      have absent : writes t ≠ 1 := fun he => h ⟨t, ht, rfl, he⟩
      omega

theorem local_exact_impossible : ¬ ∃ plan, Exact history plan := by
  obtain ⟨s, t, hs, ht, same, zero, one⟩ := indistinguishable
  intro policy
  have eq := (exact_iff_distinguishes history).mp policy s t hs ht same
  omega

/-- A reminder derived only from the same surviving facts cannot add evidence. -/
theorem prompt_only_impossible {α : Type} (render : List Event → α) :
    ¬ ∃ plan, Exact (render ∘ history) plan := by
  rintro ⟨plan, valid⟩
  exact local_exact_impossible ⟨plan ∘ render, valid⟩

theorem blind_repeat_unsafe : ¬ Safe history (fun _ => 1) := by
  intro safe
  have bad : 1 + 1 ≤ 1 := safe _ lost_reply
  omega

theorem no_repeat_safe : Safe history (fun _ => 0) :=
  fun _ h => one_attempt h

theorem no_repeat_incomplete : ¬ Exact history (fun _ => 0) := by
  intro exactOnce
  have bad : 0 + 0 = 1 := exactOnce _ lost_request
  omega

theorem safe_must_hold {plan : List Event → Nat} (safe : Safe history plan) :
    plan [] = 0 := by
  have bound : 1 + plan [] ≤ 1 := safe _ lost_reply
  omega

/-- Hypothetical authoritative read after the original request has settled. -/
theorem reconcile (read : List Event → Bool)
    (accurate : ∀ t, Cut t → (read t = true ↔ Event.commit ∈ t)) :
    Exact read (fun done => if done then 0 else 1) := by
  intro t ht
  have bound := one_attempt ht
  have positive : read t = true ↔ 0 < writes t :=
    (accurate t ht).trans List.count_pos_iff.symm
  change writes t + (if read t then 0 else 1) = 1
  split
  · next yes =>
    have := positive.mp yes
    omega
  · next no =>
    have := mt positive.mpr no
    omega

theorem query_witness :
    ∃ read : List Event → Bool,
      Exact read (fun done => if done then 0 else 1) ∧
      read [.send] = false ∧ read [.send, .commit] = true := by
  refine ⟨fun t => t.contains .commit, reconcile _ ?_, rfl, rfl⟩
  intro t _
  simp

/-- A separate target-side protocol. Each list entry in effects records an
actual external mutation. A single step commits both lists atomically. -/
structure Ledger where
  seen : List Nat
  effects : List Nat
  deriving DecidableEq, Repr

def empty : Ledger := ⟨[], []⟩

def accept (l : Ledger) (key : Nat) : Ledger :=
  if key ∈ l.seen then l else ⟨key :: l.seen, key :: l.effects⟩

/-- Keys of deliveries that actually reached the target transaction, in order.
Lost requests add no entries. Lost replies do not erase entries. -/
def deliver (l : Ledger) : List Nat → Ledger
  | [] => l
  | k :: ks => deliver (accept l k) ks

theorem effects_monotone (l : Ledger) (ks : List Nat) :
    l.effects.length ≤ (deliver l ks).effects.length := by
  induction ks generalizing l with
  | nil => exact Nat.le_refl _
  | cons k ks ih =>
    apply Nat.le_trans _ (ih (accept l k))
    unfold accept
    split <;> simp

theorem repeated_key (l : Ledger) (k : Nat) (ks : List Nat)
    (seen : k ∈ l.seen) (stable : ∀ key ∈ ks, key = k) :
    deliver l ks = l := by
  induction ks with
  | nil => rfl
  | cons q qs ih =>
    have eq := stable q (by simp)
    have tail := ih (fun x hx => stable x (by simp [hx]))
    simp [deliver, accept, eq, seen, tail]

/-- With no unrelated keys, exactly one effect over a nonempty finite trace
is equivalent to every later delivery using the first key. -/
theorem keyed_exact_iff (k : Nat) (ks : List Nat) :
    (deliver empty (k :: ks)).effects.length = 1 ↔ ∀ q ∈ ks, q = k := by
  change (deliver ⟨[k], [k]⟩ ks).effects.length = 1 ↔ _
  constructor
  · induction ks with
    | nil => simp
    | cons q qs ih =>
      intro one
      by_cases eq : q = k
      · subst q
        simp only [deliver, accept, List.mem_singleton, if_true] at one
        exact List.forall_mem_cons.mpr ⟨rfl, ih one⟩
      · have bound := effects_monotone (accept ⟨[k], [k]⟩ q) qs
        rw [deliver] at one
        rw [one] at bound
        simp [accept, eq] at bound
  · intro stable
    rw [repeated_key _ k ks (by simp) stable]
    rfl

/-- All finite prefixes, including no successful delivery. -/
theorem keyed_prefix (k : Nat) (ks : List Nat) (stable : ∀ q ∈ ks, q = k) :
    (deliver empty ks).effects.length = if ks.isEmpty then 0 else 1 := by
  cases ks with
  | nil => rfl
  | cons q qs =>
    have eq := stable q (by simp)
    exact (keyed_exact_iff q qs).mpr fun a ha =>
      (stable a (by simp [ha])).trans eq.symm

/-- Reinterpret the original commits and n later deliveries under one key.
The guarantee needs a delivery, not a reply. No eventual delivery is assumed. -/
theorem keyed_recovery (t : List Event) (key n : Nat) :
    (deliver empty (List.replicate (writes t + n) key)).effects.length = 1 ↔
      0 < writes t ∨ 0 < n := by
  rw [keyed_prefix key _ (fun _ h => (List.mem_replicate.mp h).2)]
  simp only [List.isEmpty_replicate, decide_eq_true_eq]
  split <;> omega

theorem retry_witness :
    (deliver empty [7, 7, 7]).effects = [7] ∧
    (deliver empty [7, 8]).effects = [8, 7] := by decide

/-- A retained effect and forgotten key permit duplicate execution. -/
theorem forgotten_key :
    let first := deliver empty [7]
    (deliver { first with seen := [] } [7]).effects = [7, 7] := by decide

end H07.Durable.Effects
