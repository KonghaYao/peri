import AgentKernel.Lane

/-! Waiting time for an occurrence in a continuously eligible FIFO lane.
The input is already admitted. Count effective FIFO service opportunities per slot,
not poll attempts or completed model turns. -/
namespace H27.Fair
open AgentKernel.Queue

/-- Conservation of the whole ordered sequence, not just its size. -/
theorem sequence (q : List Nat) (a : Arrivals) (s : Service) (n : Nat) :
    out q a s n ++ pending q a s n = q ++ (List.range n).flatMap a := by
  induction n with
  | zero => simp [out, pending]
  | succ n ih =>
    rw [out, pending, List.append_assoc, rejoin, ← List.append_assoc, ih, List.range_succ]
    simp [List.flatMap_append]

/-- Offered capacity may go unused, but only after the initial prefix is gone. -/
theorem utilized (q : List Nat) (a : Arrivals) (s : Service) (n : Nat) :
    (out q a s n).length ≤ total s n ∧
    (q.length ≤ (out q a s n).length ∨ (out q a s n).length = total s n) := by
  induction n with
  | zero => simp [out, total]
  | succ n ih =>
    have full := congrArg List.length (sequence q a s n)
    simp only [List.length_append] at full
    rw [out, List.length_append, serve_length, total]
    omega

/-- The original occurrence exits at its original rank, even when more
messages arrive indefinitely. No other copy of that ID can witness this rank. -/
theorem slot_iff {q : List Nat} {i d : Nat} (present : q[i]? = some d)
    (a : Arrivals) (s : Service) (n : Nat) :
    (out q a s n)[i]? = some d ↔ i < total s n := by
  have pos : i < q.length := by
    by_cases h : i < q.length
    · exact h
    rw [List.getElem?_eq_none (Nat.le_of_not_gt h)] at present
    contradiction
  have bound := utilized q a s n
  by_cases taken : i < (out q a s n).length
  · have h := congrArg (fun xs => xs[i]?) (sequence q a s n)
    simp only [List.getElem?_append_left pos, List.getElem?_append_left taken, present] at h
    exact iff_of_true h (by omega)
  · rw [List.getElem?_eq_none (Nat.le_of_not_gt taken)]
    simp; omega

def FairService (s : Service) := ∀ t, ∃ j, t ≤ j ∧ 0 < s j

theorem monotone {s : Service} {n m : Nat} (le : n ≤ m) : total s n ≤ total s m := by
  induction m with
  | zero => obtain rfl := Nat.eq_zero_of_le_zero le; exact Nat.le_refl _
  | succ m ih =>
    by_cases eq : n = m + 1
    · rw [eq]; exact Nat.le_refl _
    have prev := ih (by omega)
    rw [total]
    omega

theorem eventually {q : List Nat} {i d : Nat} (present : q[i]? = some d)
    (a : Arrivals) {s : Service} (fair : FairService s) :
    ∃ n, ∀ m ≥ n, (out q a s m)[i]? = some d := by
  have enough (k : Nat) : ∃ n, k ≤ total s n := by
    induction k with
    | zero => exact ⟨0, Nat.zero_le _⟩
    | succ k ih =>
      obtain ⟨n, hn⟩ := ih
      obtain ⟨j, late, positive⟩ := fair n
      have le := monotone (s := s) late
      exact ⟨j+1, by rw [total]; omega⟩
  obtain ⟨n, done⟩ := enough (i+1)
  exact ⟨n, fun m hm => (slot_iff present a s m).mpr (Nat.le_trans done (monotone hm))⟩

/-- A finite trace certificate. Check only k disjoint blocks after admission. -/
theorem trace_deadline {q : List Nat} {i d : Nat} (present : q[i]? = some d)
    (a : Arrivals) {s : Service} (w rate k : Nat)
    (floor : ∀ b < k, total s (b*w) + rate ≤ total s ((b+1)*w))
    (enough : i < k*rate) :
    (out q a s (k*w))[i]? = some d := by
  have blocks (b : Nat) (le : b ≤ k) : b*rate ≤ total s (b*w) := by
    induction b with
    | zero => simp
    | succ b ih =>
      rw [Nat.succ_mul]
      exact Nat.le_trans (Nat.add_le_add_right (ih (by omega)) _) (floor b le)
  exact (slot_iff present a s _).mpr (Nat.lt_of_lt_of_le enough (blocks k (by omega)))

/-- A missed deadline in a valid FIFO trace locates a deficient service block. -/
theorem missed_window {q : List Nat} {i d : Nat} (present : q[i]? = some d)
    (a : Arrivals) {s : Service} (w rate k : Nat)
    (enough : i < k*rate) (miss : (out q a s (k*w))[i]? ≠ some d) :
    ∃ b < k, total s ((b+1)*w) < total s (b*w) + rate := by
  have short : total s (k*w) < k*rate := by
    have capped := mt (slot_iff present a s _).mpr miss
    omega
  clear enough miss
  induction k with
  | zero => simp at short
  | succ k ih =>
    by_cases low : total s ((k+1)*w) < total s (k*w) + rate
    · exact ⟨k, by omega, low⟩
    rw [Nat.succ_mul k rate] at short
    obtain ⟨b, lt, hb⟩ := ih (by omega)
    exact ⟨b, by omega, hb⟩

/-- A service floor in every W-slot interval gives a finite deadline.
Choose any block count k with i < k*rate, in particular ceil((i+1)/rate). -/
theorem deadline {q : List Nat} {i d : Nat} (present : q[i]? = some d)
    (a : Arrivals) {s : Service} (w rate k : Nat)
    (floor : ∀ t, total s t + rate ≤ total s (t+w))
    (enough : i < k*rate) :
    (out q a s (k*w))[i]? = some d := by
  apply trace_deadline present a w rate k _ enough
  intro b _
  rw [Nat.succ_mul]
  exact floor _

theorem ceiling {q : List Nat} {i d : Nat} (present : q[i]? = some d)
    (a : Arrivals) {s : Service} (w rate : Nat) (positive : 0 < rate)
    (floor : ∀ t, total s t + rate ≤ total s (t+w)) :
    (out q a s ((i/rate + 1)*w))[i]? = some d := by
  apply deadline present a w rate _ floor
  have rem := Nat.mod_lt i positive
  have split := Nat.div_add_mod i rate
  rw [Nat.succ_mul, Nat.mul_comm (i/rate) rate]
  omega

/-- A new admission at the tail of a bounded lane has rank below capacity. -/
theorem admitted_deadline {q seen : List Nat} {cap d : Nat}
    (admitted : offer cap q seen d = .accept)
    (a : Arrivals) {s : Service} (w rate k : Nat)
    (floor : ∀ t, total s t + rate ≤ total s (t+w))
    (enough : cap ≤ k*rate) :
    (out (q ++ [d]) a s (k*w))[q.length]? = some d := by
  have below := ((accept_iff _ _ _ _).mp admitted).2.2
  exact deadline (by simp) a w rate k floor (Nat.lt_of_lt_of_le below enough)

/-- An admitted token in the actual bounded lane, with arbitrary later
offers, retries, rollbacks and handoffs. This does not assume a service floor. -/
theorem admitted_eventually {q : AgentKernel.Lane.State} {cap d : Nat}
    (safe : AgentKernel.Lane.Safe cap q)
    (admitted : offer cap q.pending q.landed d = .accept)
    (es : AgentKernel.Lane.Stream) (fair : FairService (AgentKernel.Lane.service es)) :
    let after := AgentKernel.Lane.step cap q (.submit d)
    ∃ n, ∀ m ≥ n, d ∈ (AgentKernel.Lane.trace cap after es m).landed ∧
      d ∉ (AgentKernel.Lane.trace cap after es m).pending := by
  intro after
  have atTail : after.pending[q.pending.length]? = some d := by
    simp [after, AgentKernel.Lane.step, AgentKernel.Lane.accepted, admitted]
  obtain ⟨n, served⟩ :=
    eventually atTail (AgentKernel.Lane.arrivals cap after es) fair
  refine ⟨n, ?_⟩
  intro m hm
  have landed : d ∈ (AgentKernel.Lane.trace cap after es m).landed := by
    rw [(AgentKernel.Lane.projects cap after es m).2]
    exact List.mem_append_right _ (List.mem_of_getElem? (served m hm))
  have u := (AgentKernel.Lane.stream_safe
    (AgentKernel.Lane.preserves safe (.submit d)) es m).2
  exact ⟨landed, fun hp => (List.pairwise_append.mp u).2.2 _ landed _ hp rfl⟩

/-- Qualitative fairness alone admits arbitrarily long initial pauses. -/
theorem delayed (delay : Nat) (a : Arrivals) :
    let s := fun t => if t < delay then 0 else 1
    FairService s ∧ (out [7] a s delay)[0]? = none := by
  intro s
  constructor
  · intro t
    exact ⟨t+delay, by omega, by simp [s, show ¬t + delay < delay by omega]⟩
  · have zero (n : Nat) (h : n ≤ delay) : total s n = 0 := by
      induction n with
      | zero => rfl
      | succ n ih => rw [total, ih (by omega)]; simp [s, show n < delay by omega]
    have b := (utilized [7] a s delay).1
    rw [zero _ (Nat.le_refl _)] at b
    exact List.getElem?_eq_none b

theorem stalled (q : List Nat) (a : Arrivals) (n : Nat) :
    out q a (fun _ => 0) n = [] := by
  induction n with
  | zero => rfl
  | succ n ih => simp [out, ih, serve]

/-- Starting at rank 3, a service floor of two per two slots may
require all four slots, independently of any later arrivals. -/
theorem sharp (a : Arrivals) :
    let s := fun t : Nat => if t % 2 = 1 then 2 else 0
    let q := [1,2,3,7]
    (∀ t, total s t + 2 ≤ total s (t+2)) ∧
    (out q a s 3)[3]? = none ∧ (out q a s 4)[3]? = some 7 := by
  intro s q
  have floor (t : Nat) : total s t + 2 ≤ total s (t+2) := by
    change total s t + 2 ≤ total s t + s t + s (t+1)
    simp only [s]
    split <;> split <;> omega
  have bound := (utilized q a s 3).1
  change _ ≤ 2 at bound
  have hit : q[3]? = some 7 := rfl
  exact ⟨floor, List.getElem?_eq_none (by omega), deadline hit a 2 2 2 floor (by decide)⟩

/-- Under a different selection rule, one slot of service per arrival and
a one-item pending can coexist with starvation. New IDs jump before ID 0. -/
def newest : Nat → List Nat
  | 0 => [0]
  | n+1 => wait [n+1] (newest n) 1

theorem bypass (n : Nat) :
    newest n = [0] ∧ serve [n+1] (newest n) 1 = [n+1] ∧
      0 ∉ serve [n+1] (newest n) 1 := by
  have old (k : Nat) : newest k = [0] := by
    induction k with
    | zero => rfl
    | succ k ih => rw [newest, ih]; rfl
  rw [old]
  exact ⟨rfl, rfl, by simp [serve]⟩

end H27.Fair
