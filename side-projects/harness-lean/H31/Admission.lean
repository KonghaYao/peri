import AgentKernel.Lane
import AgentKernel.Delivery

/-! Candidate serialized admission. A full queue returns busy ONLY for a
new ID. For an occupied ID the actual MQ disposition takes precedence.
Alignment is a precondition about one consistent snapshot, not a DB proof. -/
namespace H31.Admission
open AgentKernel

def Aligned (s : Lane.State) (d : Nat) (c : MQ.Cell) :=
  (d ∈ s.pending ↔ c.pending.isSome = true) ∧
  (d ∈ s.landed ↔ c.history.isSome = true)

-- none is a visible refusal to admit. No row was written.
def guarded (cap depth : Nat) (c : MQ.Cell) (b : MQ.Body) (t : Nat) :
    Option (MQ.Cell × MQ.Result) :=
  if c = MQ.empty ∧ cap ≤ depth then none else some (MQ.step c (.enqueue b t))

theorem fresh {s : Lane.State} {d : Nat} {c : MQ.Cell} (h : Aligned s d c) :
    c = MQ.empty ↔ d ∉ s.pending ∧ d ∉ s.landed := by
  rw [h.1, h.2]
  rcases c with ⟨_ | p, _ | r⟩ <;> simp [MQ.empty]

theorem busy {s : Lane.State} {d : Nat} {c : MQ.Cell} (h : Aligned s d c)
    (cap : Nat) (b : MQ.Body) (t : Nat) :
    guarded cap s.pending.length c b t = none ↔
      Queue.offer cap s.pending s.landed d = .busy := by
  rw [Queue.busy_iff]
  simp [guarded, fresh h, and_assoc]

theorem inserted {s : Lane.State} {d : Nat} {c : MQ.Cell} (h : Aligned s d c)
    (cap : Nat) (b : MQ.Body) (t : Nat) :
    (guarded cap s.pending.length c b t).map Prod.snd = some .inserted ↔
      Queue.offer cap s.pending s.landed d = .accept := by
  rw [Queue.accept_iff, ← and_assoc, ← fresh h]
  rcases c with ⟨_ | p, _ | ⟨x, y⟩⟩ <;>
    simp [guarded, MQ.empty, MQ.step, apply_ite Prod.snd] <;> split <;> simp_all <;> omega

theorem occupied {c : MQ.Cell} (h : c ≠ MQ.empty) (cap depth : Nat) (b : MQ.Body) (t : Nat) :
    guarded cap depth c b t = some (MQ.step c (.enqueue b t)) ∧
      (MQ.step c (.enqueue b t)).1 = c := by
  refine ⟨by simp [guarded, h], ?_⟩
  rcases c with ⟨_ | p, _ | ⟨x, y⟩⟩ <;> simp_all [MQ.empty, MQ.step, apply_ite Prod.fst]

theorem retry_full (cap : Nat) (b : MQ.Body) (old t : Nat) :
    let c : MQ.Cell := ⟨some ⟨b, old⟩, none⟩
    guarded cap cap c b t = some (c, .existing) := by
  simp [guarded, MQ.empty, MQ.existing]

theorem conflict_full {b b' : MQ.Body} (h : b ≠ b') (cap old t : Nat) :
    let c : MQ.Cell := ⟨some ⟨b, old⟩, none⟩
    guarded cap cap c b' t = some (c, .conflict) := by
  simp [guarded, MQ.empty, MQ.pending_conflict old t h]

theorem replay_after_commit {c : MQ.Cell} {o : MQ.Op} {b : MQ.Body}
    (h : (MQ.step c o).2 = .committed b) (cap depth t : Nat) :
    let after := (MQ.step c o).1
    guarded cap depth after b t = some (after, .alreadyHandedOff) := by
  obtain ⟨_, hh, hp⟩ := MQ.committed h
  have eq : (MQ.step c o).1 = ⟨none, some (b.thread, b.payload)⟩ := by
    generalize (MQ.step c o).1 = a at *
    cases a
    simp_all
  simp [eq, guarded, MQ.empty, MQ.already_handed_off]

open AgentKernel.Delivery (Store)

def Matches (s : Lane.State) (db : Store) : Prop := ∀ d, Aligned s d (db d)

def write (db : Store) (d : Nat) (c : MQ.Cell) : Store :=
  fun i => if i = d then c else db i

def submit (cap depth : Nat) (db : Store) (d : Nat) (b : MQ.Body) (t : Nat) : Store :=
  match guarded cap depth (db d) b t with
  | none => db
  | some (c, _) => write db d c

theorem submit_matches {cap d : Nat} {s : Lane.State} {db : Store}
    (h : Matches s db) (b : MQ.Body) (t : Nat) :
    Matches (Lane.step cap s (.submit d)) (submit cap s.pending.length db d b t) := by
  by_cases empty : db d = MQ.empty
  · obtain ⟨hp, hl⟩ := (fresh (h d)).mp empty
    by_cases room : s.pending.length < cap
    · have ha := (Queue.accept_iff cap s.pending s.landed d).mpr ⟨hp, hl, room⟩
      intro i
      by_cases same : i = d
      · subst i
        simp [Aligned, Lane.step, Lane.accepted, ha, submit, empty, guarded,
          Nat.not_le.mpr room, MQ.empty, MQ.step, write, hl]
      · simpa [Aligned, Lane.step, Lane.accepted, ha, submit, empty, guarded,
          Nat.not_le.mpr room, MQ.empty, MQ.step, write, same] using h i
    · have no : Queue.offer cap s.pending s.landed d ≠ .accept :=
        fun ha => room ((Queue.accept_iff ..).mp ha).2.2
      simpa [Lane.unchanged no, submit, guarded, empty, Nat.le_of_not_gt room] using h
  · have no : Queue.offer cap s.pending s.landed d ≠ .accept := by
      intro ha
      obtain ⟨hp, hl, _⟩ := (Queue.accept_iff ..).mp ha
      exact empty ((fresh (h d)).mpr ⟨hp, hl⟩)
    rw [Lane.unchanged no]
    obtain ⟨hg, he⟩ := occupied empty cap s.pending.length b t
    have same : submit cap s.pending.length db d b t = db := by
      funext i
      by_cases hi : i = d <;> simp [submit, hg, write, he, hi]
    rwa [same]

/-- The storage operation must actually commit the cell keyed by the
head. Every other key retains its own occupancy projection. -/
theorem head_commit {cap d : Nat} {tail seen : List Nat}
    (h : Lane.Safe cap ⟨d :: tail, seen⟩) {db : Store} {o : MQ.Op} {b : MQ.Body}
    (hm : Matches ⟨d :: tail, seen⟩ db) (hc : (MQ.step (db d) o).2 = .committed b) :
    Matches (Lane.step cap ⟨d :: tail, seen⟩ (.handoff 1))
      (write db d (MQ.step (db d) o).1) := by
  have hu := (List.pairwise_append.mp h.2).2.1
  have ht : d ∉ tail := (List.nodup_cons.mp hu).1
  obtain ⟨_, hh, hp⟩ := MQ.committed hc
  intro i
  by_cases same : i = d
  · subst i
    simp [Aligned, Lane.step, Queue.serve, Queue.wait, write, ht, hh, hp]
  · simpa [Aligned, Lane.step, Queue.serve, Queue.wait, write, same] using hm i

theorem rollback (cap : Nat) (s : Lane.State) (c : MQ.Cell) :
    Lane.step cap s .rollback = s ∧ MQ.step c .rollback = (c, .rolledBack) :=
  ⟨rfl, MQ.rollback_unchanged c⟩

/-- Both writers observe the same vacant last slot, then write distinct IDs. -/
theorem stale_count :
    let s : Lane.State := ⟨[], []⟩
    let left := Lane.accepted 1 s (.submit 10)
    let right := Lane.accepted 1 s (.submit 11)
    (left ++ right).length > 1 ∧
      (Lane.run 1 s [.submit 10, .submit 11]).pending = [10] ∧
      Queue.offer 1 [10] [] 11 = .busy := by decide

/-- A lossy "evict oldest" implementation respects the count but breaks
the ID equation, even with unique IDs and two successful submissions. -/
theorem silent_eviction :
    let bad : Lane.State := ⟨[11], []⟩
    Lane.Safe 1 bad ∧ bad.ledger ≠ [10, 11] := by
  simp [Lane.Safe, Lane.State.ledger]

end H31.Admission
