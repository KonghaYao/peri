import AgentKernel.Lane

/-! Counts of accepted IDs and available FIFO service slots over [0,n).
No cancellations, suppression, hidden retries or eligibility changes in this lane.
Unused service expires. A successful handoff says nothing about model coverage. -/
namespace H31.Backlog

open AgentKernel
open AgentKernel.Queue (total pending)

abbrev Flow := Nat → Nat

def depth (q : Nat) (a s : Flow) : Nat → Nat
  | 0 => q
  | n+1 => Queue.next (depth q a s n) (a n) (s n)

def done (q : Nat) (a s : Flow) (n : Nat) := min (s n) (depth q a s n + a n)

/-- The count model is the projection of actual FIFO list operations. -/
theorem projection (initial : List Nat) (accepted : Nat → List Nat) (s : Flow) (n : Nat) :
    let a := fun i => (accepted i).length
    let q := pending initial accepted s n
    q.length = depth initial.length a s n ∧
    (Queue.serve q (accepted n) (s n)).length = done initial.length a s n := by
  induction n with
  | zero => exact ⟨rfl, Queue.serve_length _ _ _⟩
  | succ n ih =>
    dsimp only at ih ⊢
    simp [pending, depth, Queue.wait_length, Queue.serve_length, done, ih.1]

theorem conservation (q : Nat) (a s : Flow) (n : Nat) :
    depth q a s n + total (done q a s) n = q + total a n := by
  induction n with
  | zero => rfl
  | succ n ih =>
    have h := Queue.balance (depth q a s n) (a n) (s n)
    rw [depth, total, total, done]
    omega

/-- Every suffix of the observation imposes a lower bound on the final backlog. -/
theorem lower (q : Nat) (a s : Flow) (n : Nat) :
    q + total a n ≤ depth q a s n + total s n ∧
    ∀ i ≤ n, total a n + total s i ≤ depth q a s n + total a i + total s n := by
  induction n with
  | zero =>
    simp [depth, total]
  | succ n ih =>
    rw [depth, Queue.next, total, total]
    refine ⟨by omega, ?_⟩
    intro i hi
    by_cases endPoint : i = n+1
    · subst i
      rw [total, total]
      omega
    · have prev := ih.2 i (by omega)
      omega

/-- Either initial work is still relevant, or some cut realizes the exact
backlog. An empty queue creates such a cut, even after excess service. -/
theorem tight (q : Nat) (a s : Flow) (n : Nat) :
    q + total a n = depth q a s n + total s n ∨
    ∃ i ≤ n, total a n + total s i = depth q a s n + total a i + total s n := by
  induction n with
  | zero => exact .inl rfl
  | succ n ih =>
    by_cases idle : depth q a s (n+1) = 0
    · exact .inr ⟨n+1, Nat.le_refl _, by rw [idle]; omega⟩
    rw [depth, Queue.next] at idle
    rw [depth, Queue.next, total, total]
    rcases ih with start | ⟨i, hi, cut⟩
    · exact .inl (by omega)
    · exact .inr ⟨i, by omega, by omega⟩

theorem limit_iff (q : Nat) (a s : Flow) (n B : Nat) :
    depth q a s n ≤ B ↔
      q + total a n ≤ B + total s n ∧
      ∀ i ≤ n, total a n + total s i ≤ B + total a i + total s n := by
  constructor
  · intro h
    obtain ⟨start, cuts⟩ := lower q a s n
    refine ⟨by omega, ?_⟩
    intro i hi
    have here := cuts i hi
    omega
  · rintro ⟨start, cuts⟩
    rcases tight q a s n with exactStart | ⟨i, hi, exactCut⟩
    · omega
    · have here := cuts i hi
      omega

def Excess (a s : Flow) (B : Nat) : Prop :=
  ∀ i n, i ≤ n → total a n + total s i ≤ B + total a i + total s n

theorem bounded_iff (q : Nat) (a s : Flow) :
    (∃ B, ∀ n, depth q a s n ≤ B) ↔ ∃ D, Excess a s D := by
  constructor
  · rintro ⟨B, ok⟩
    exact ⟨B, fun i n h => ((limit_iff q a s n B).mp (ok n)).2 i h⟩
  · rintro ⟨D, cuts⟩
    refine ⟨q + D, fun n => (limit_iff q a s n _).mpr ?_⟩
    have start := cuts 0 n (Nat.zero_le _)
    simp only [total] at start
    refine ⟨by omega, ?_⟩
    intro i hi
    have cut := cuts i n hi
    omega

/-- Apply the interval test to the *same* bounded execution. Rejected
offers are excluded from the arrival stream. No fairness is required. -/
theorem admitted_excess {cap : Nat} {q : Lane.State} (safe : Lane.Safe cap q)
    (e : Lane.Stream) :
    Excess (fun t => (Lane.arrivals cap q e t).length) (Lane.service e) cap := by
  intro i n hi
  have bounded := (Lane.stream_safe safe e n).1
  rw [(Lane.projects cap q e n).1, (projection _ _ _ n).1] at bounded
  exact ((limit_iff _ _ _ _ _).mp bounded).2 i hi

/-- Token-bucket arrivals and a rate-latency service lower bound.
Rates use integer slots in the same unit as arrivals. -/
def Envelope (a : Flow) (burst rate : Nat) :=
  ∀ i n, i ≤ n → total a n ≤ total a i + burst + rate * (n-i)

def Capacity (s : Flow) (speed latency : Nat) :=
  ∀ i n, i ≤ n → total s i + speed * (n-i-latency) ≤ total s n

theorem rate_latency {a s : Flow} {burst rate speed latency : Nat}
    (arr : Envelope a burst rate) (cap : Capacity s speed latency) (sufficient : rate ≤ speed) :
    Excess a s (burst + rate * latency) := by
  intro i n hi
  have top := arr i n hi
  have base := cap i n hi
  have slow := Nat.mul_le_mul_right (n-i-latency) sufficient
  have decomp := Nat.mul_le_mul_left rate
    (show n-i ≤ latency + (n-i-latency) from by omega)
  rw [Nat.mul_add] at decomp
  omega

theorem post_and_peak {a s : Flow} {burst rate speed latency : Nat}
    (arr : Envelope a burst rate) (cap : Capacity s speed latency) (sufficient : rate ≤ speed)
    (q n : Nat) :
    depth q a s n ≤ q + burst + rate * latency ∧
    depth q a s n + a n ≤ q + burst + rate * (latency+1) := by
  have extended : ∀ i ≤ n, total a (n+1) + total s i ≤
      burst + rate * (latency+1) + total a i + total s n := by
    intro i hi
    have top := arr i (n+1) (by omega)
    have base := cap i n hi
    have slow := Nat.mul_le_mul_right (n-i-latency) sufficient
    have decomp := Nat.mul_le_mul_left rate
      (show n+1-i ≤ latency+1 + (n-i-latency) from by omega)
    rw [Nat.mul_add] at decomp
    omega
  constructor
  · apply (limit_iff q a s n _).mpr
    have cuts := rate_latency arr cap sufficient
    have start := cuts 0 n (Nat.zero_le _)
    simp only [total] at start
    refine ⟨by omega, ?_⟩
    intro i hi
    have cut := cuts i n hi
    omega
  · rcases tight q a s n with start | ⟨i, hi, cut⟩
    · have top := extended 0 (Nat.zero_le _)
      simp only [total] at top
      omega
    · have top := extended i hi
      rw [total] at top
      omega

theorem excess_growth (q : Nat) (a s : Flow) (gap : Nat)
    (over : ∀ i, s i + gap ≤ a i) (n : Nat) : q + n * gap ≤ depth q a s n := by
  induction n with
  | zero => simp [depth]
  | succ n ih =>
    have h := over n
    rw [depth, Queue.next, Nat.succ_mul]
    omega

theorem overload (q : Nat) (a s : Flow) (gap : Nat) (positive : 0 < gap)
    (over : ∀ i, s i + gap ≤ a i) :
    ∀ B, ∃ n, B < depth q a s n := by
  intro B
  refine ⟨B+1, ?_⟩
  have h := excess_growth q a s gap over (B+1)
  have hgap := Nat.mul_le_mul_left (B+1) (show 1 ≤ gap from positive)
  rw [Nat.mul_one] at hgap
  omega

/- For d = 10^k, emit two IDs per tick over [9d,10d) and none over [d,9d). -/
def busy (t : Nat) : Prop := ∃ k : Nat, 9 * 10^k ≤ t ∧ t < 10^(k+1)

open Classical in
noncomputable def pulse (t : Nat) := if busy t then 2 else 0

theorem quiet (k t : Nat) (lo : 10^k ≤ t) (hi : t < 9 * 10^k) : pulse t = 0 := by
  apply if_neg
  rintro ⟨j, active, stop⟩
  by_cases early : j < k
  · have := Nat.pow_le_pow_right (n := 10) (by decide) early
    omega
  · have := Nat.pow_le_pow_right (n := 10) (by decide) (show k ≤ j by omega)
    omega

theorem quiet_sum (k : Nat) (n : Nat) (lo : 10^k ≤ n) (hi : n ≤ 9*10^k) :
    total pulse n = total pulse (10^k) := by
  induction n with
  | zero => rw [show 0 = 10^k by omega]
  | succ n ih =>
    by_cases same : n+1 = 10^k
    · rw [same]
    rw [total, quiet k n (by omega) (by omega), ih (by omega) (by omega), Nat.add_zero]

theorem pulse_sum (k : Nat) :
    total pulse (10^(k+1)) = total pulse (10^k) + 2 * 10^k := by
  have run (n : Nat) (lo : 9*10^k ≤ n) (hi : n ≤ 10^(k+1)) :
      total pulse n = total pulse (10^k) + 2 * (n - 9*10^k) := by
    induction n with
    | zero => rw [quiet_sum k 0 (by omega) (by omega)]; omega
    | succ n ih =>
      by_cases same : n+1 = 9*10^k
      · rw [quiet_sum k (n+1) (by omega) (by omega)]; omega
      have hot : pulse n = 2 := if_pos (show busy n from ⟨k, by omega, by omega⟩)
      rw [total, hot, ih (by omega) (by omega)]
      omega
  have endPoint := run (10^(k+1)) (by rw [Nat.pow_succ]; omega) (Nat.le_refl _)
  rw [endPoint, Nat.pow_succ]
  omega

theorem low_average (n : Nat) : 2 * total pulse n ≤ n := by
  have edge (k : Nat) : 2 * total pulse (10^k) ≤ 10^k := by
    induction k with
    | zero =>
      have noPulse : pulse 0 = 0 := by
        apply if_neg
        rintro ⟨j, h, _⟩
        have := Nat.pow_pos (n := j) (show 0 < 10 by decide)
        omega
      simp [total, noPulse]
    | succ k ih =>
      rw [pulse_sum, Nat.pow_succ]
      omega
  have monotone (u v : Nat) (h : u ≤ v) : total pulse u ≤ total pulse v := by
    induction v with
    | zero => rw [show u = 0 by omega]; exact Nat.le_refl _
    | succ v ih =>
      by_cases last : u = v+1
      · rw [last]; exact Nat.le_refl _
      have := ih (by omega)
      change total pulse u ≤ total pulse v + pulse v
      omega
  induction n with
  | zero => simp [total]
  | succ n ih =>
    by_cases hot : busy n
    · obtain ⟨k, lo, hi⟩ := hot
      have upto := monotone (n+1) (10^(k+1)) hi
      rw [pulse_sum] at upto
      have := edge k
      omega
    · have zero : pulse n = 0 := if_neg hot
      rw [total, zero]
      omega

/-- Constant service and bounded individual batches. Even every prefix
average is low, but there is no finite bound on this one infinite flow. -/
theorem spikes :
    (∀ n, pulse n ≤ 2) ∧ (∀ n, 2 * total pulse n ≤ n) ∧
    ∀ B, ∃ n, B < depth 0 pulse (fun _ => 1) n := by
  refine ⟨fun n => by unfold pulse; split <;> decide, low_average, ?_⟩
  have ticks (t : Nat) : total (fun _ => 1) t = t := by
    induction t with
    | zero => rfl
    | succ t ih => rw [total, ih]
  have large (k : Nat) : k < 10^k := by
    induction k with
    | zero => decide
    | succ k ih =>
      rw [Nat.pow_succ]
      omega
  intro B
  refine ⟨10^(B+1), ?_⟩
  have h := (lower 0 pulse (fun _ => 1) (10^(B+1))).2 (9*10^B) (by rw [Nat.pow_succ]; omega)
  rw [ticks, ticks, pulse_sum] at h
  have resting := quiet_sum B (9*10^B) (by omega) (by omega)
  rw [resting] at h
  have := large B
  have hv : 10^(B+1) = 10^B * 10 := Nat.pow_succ _ _
  omega

end H31.Backlog
