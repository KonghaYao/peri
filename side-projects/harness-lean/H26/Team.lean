import Init

/-! H26.4. A wave of independent workers and one lead. The list is the
lead's fixed service order. All times are integer ticks. Queueing, staggered
starts and transport delay count toward wall time but not active work. -/
namespace H26.Team

structure Branch where
  useful : Nat
  extra : Nat
  delay : Nat
  review : Nat

def Branch.ready (b : Branch) := b.useful + b.extra + b.delay

def work (xs : List Branch) := (xs.map Branch.useful).sum
def reviews (xs : List Branch) := (xs.map Branch.review).sum
def extras (xs : List Branch) := (xs.map Branch.extra).sum

/-- The parent can start each review once both it and the result are ready. -/
def finish (clock : Nat) : List Branch → Nat
  | [] => clock
  | b :: bs => finish (max clock b.ready + b.review) bs

/-- Each cut charges the release time of its worker and the remaining
serial reviews including that worker's own. -/
def critical : List Branch → Nat
  | [] => 0
  | b :: bs => max (b.ready + b.review + reviews bs) (critical bs)

theorem finish_formula (xs : List Branch) (clock : Nat) :
    finish clock xs = max (clock + reviews xs) (critical xs) := by
  induction xs generalizing clock with
  | nil => simp [finish, critical, reviews]
  | cons b bs ih =>
    rw [finish, ih, critical]
    have h : reviews (b :: bs) = b.review + reviews bs := by simp [reviews]
    rw [h]
    omega

theorem wave_time (xs : List Branch) : finish 0 xs = critical xs := by
  cases xs with
  | nil => rfl
  | cons b bs =>
    rw [finish, finish_formula, critical]
    omega

/-- A real lead may be busy even after both prerequisites hold. -/
inductive Feasible : Nat → List Branch → Nat → Prop where
  | done (t : Nat) : Feasible t [] t
  | next {t s endTime : Nat} {b : Branch} {bs : List Branch}
      (free : t ≤ s) (arrived : b.ready ≤ s)
      (later : Feasible (s + b.review) bs endTime) : Feasible t (b :: bs) endTime

theorem earliest (xs : List Branch) (t : Nat) :
    Feasible t xs (finish t xs) ∧ ∀ u, Feasible t xs u → finish t xs ≤ u := by
  induction xs generalizing t with
  | nil =>
    refine ⟨.done t, ?_⟩
    intro u h
    cases h
    exact Nat.le_refl _
  | cons b bs ih =>
    rw [finish]
    refine ⟨.next (Nat.le_max_left _ _) (Nat.le_max_right _ _) (ih _).1, ?_⟩
    intro u h
    cases h with
    | next free arrived later =>
      have bound := (ih _).2 _ later
      rw [finish_formula] at bound ⊢
      omega

/-- Test every suffix directly, without using the recursive clock. -/
theorem cuts_iff (xs : List Branch) (limit : Nat) :
    critical xs < limit ↔ 0 < limit ∧
      ∀ pre b post, xs = pre ++ b :: post → b.ready + b.review + reviews post < limit := by
  induction xs with
  | nil => simp [critical]
  | cons x xs ih =>
    rw [critical]
    constructor
    · intro h
      refine ⟨by omega, ?_⟩
      rintro (_ | ⟨y, ys⟩) b post eq
      · simp at eq
        obtain ⟨rfl, rfl⟩ := eq
        omega
      · have tail : xs = ys ++ b :: post := (List.cons.inj eq).2
        exact (ih.mp (by omega)).2 ys b post tail
    · rintro ⟨pos, all⟩
      have head := all [] x xs rfl
      have tail : critical xs < limit := ih.mpr
        ⟨pos, fun pre b post h => all (x :: pre) b post (by simp [h])⟩
      omega

/-- Shared setup and final synthesis, which cannot overlap this wave.
Solo bookkeeping and idle time are separate to keep the comparison honest. -/
structure Plan where
  jobs : List Branch
  setup : Nat
  synthesis : Nat
  soloExtra : Nat
  soloIdle : Nat

def soloTime (p : Plan) := work p.jobs + p.soloExtra + p.soloIdle
def teamTime (p : Plan) := p.setup + finish 0 p.jobs + p.synthesis
def soloWork (p : Plan) := work p.jobs + p.soloExtra
def teamWork (p : Plan) :=
  p.setup + (p.jobs.map (fun b => b.useful + b.extra + b.review)).sum + p.synthesis

theorem faster_iff (p : Plan) :
    teamTime p < soloTime p ↔ p.setup + p.synthesis < soloTime p ∧
      ∀ pre b post, p.jobs = pre ++ b :: post →
        p.setup + b.ready + b.review + reviews post + p.synthesis < soloTime p := by
  rw [teamTime, wave_time]
  have limit : p.setup + critical p.jobs + p.synthesis < soloTime p ↔
      critical p.jobs < soloTime p - (p.setup + p.synthesis) := by omega
  rw [limit, cuts_iff]
  exact and_congr (by omega) (forall_congr' fun _ => forall_congr' fun _ =>
    forall_congr' fun _ => forall_congr' fun _ => by omega)

theorem active_balance (xs : List Branch) :
    (xs.map (fun b => b.useful + b.extra + b.review)).sum =
      work xs + extras xs + reviews xs := by
  induction xs with
  | nil => rfl
  | cons b bs ih =>
    simp only [work, extras, reviews, List.map_cons, List.sum_cons] at *
    omega

theorem cheaper_iff (p : Plan) :
    teamWork p < soloWork p ↔
      p.setup + extras p.jobs + reviews p.jobs + p.synthesis < p.soloExtra := by
  rw [teamWork, active_balance, soloWork]
  omega

theorem work_bound (xs : List Branch) : work xs ≤ xs.length * critical xs := by
  induction xs with
  | nil => exact Nat.zero_le _
  | cons b bs ih =>
    have part := Nat.mul_le_mul_left bs.length
      (Nat.le_max_right (b.ready + b.review + reviews bs) (critical bs))
    have h : work (b :: bs) = b.useful + work bs := by simp [work]
    rw [h, List.length_cons, Nat.succ_mul, critical]
    have rel : b.useful ≤ b.ready := by unfold Branch.ready; omega
    omega

/-- A barrier between waves prevents overlap. With at most k jobs per
wave, the total useful work cannot exceed k times their elapsed time. -/
theorem width_bound (waves : List Plan) (k : Nat)
    (bounded : ∀ p ∈ waves, p.jobs.length ≤ k) :
    (waves.map (fun p => work p.jobs)).sum ≤ k * (waves.map teamTime).sum := by
  induction waves with
  | nil => simp
  | cons p ps ih =>
    have h := bounded p (by simp)
    have tail := ih (fun q mem => bounded q (by simp [mem]))
    have elapsed : critical p.jobs ≤ teamTime p := by rw [teamTime, wave_time]; omega
    have head := Nat.le_trans (work_bound p.jobs)
      (Nat.le_trans (Nat.mul_le_mul_right _ h) (Nat.mul_le_mul_left k elapsed))
    simp only [List.map_cons, List.sum_cons, Nat.mul_add]
    exact Nat.add_le_add head tail

/-- Same useful work, same final arrival, different opportunity for early
review. These are synthetic witnesses, not production timings. -/
def exampleWave (early mid : Nat) : Plan :=
  ⟨[⟨4, 0, early, 1⟩, ⟨8, 0, mid, 1⟩, ⟨12, 0, 0, 1⟩], 9, 1, 0, 0⟩

def lastArrival (p : Plan) := (p.jobs.map Branch.ready).foldl max 0

theorem overlap_reversal :
    let a := exampleWave 0 0
    let b := exampleWave 8 4
    lastArrival a = 12 ∧ lastArrival b = 12 ∧
    soloTime a = 24 ∧ soloTime b = 24 ∧ teamTime a = 23 ∧ teamTime b = 25 ∧
    teamWork a = 37 ∧ teamWork b = 37 ∧ teamWork a > soloWork a ∧
    teamTime a < soloTime a ∧ soloTime b < teamTime b := by decide

theorem less_work_can_be_slower :
    let p : Plan := ⟨[⟨4, 0, 20, 1⟩, ⟨8, 0, 16, 1⟩], 1, 1, 6, 0⟩
    teamWork p < soloWork p ∧ soloTime p < teamTime p := by decide

end H26.Team
