import Init

/-! H26.2. Non-overlapping token classes, priced in integer units.
The unit may be scaled to clear any common rate denominator.
A trace is a finite observation window, not a bound on the Agent lifetime. -/
namespace H26.Cost

structure Usage where
  fresh : Nat
  read : Nat
  write : Nat
  output : Nat
  deriving DecidableEq

def input (u : Usage) := u.fresh + u.read + u.write

/-- Peri's reported input already includes cache reads and writes.
Only call this on observed or independently resolved counters. -/
def normalize (total read write output : Nat) : Option Usage :=
  if read + write ≤ total then some ⟨total - (read + write), read, write, output⟩
  else none

theorem normalize_iff (i r w o : Nat) (u : Usage) :
    normalize i r w o = some u ↔
      input u = i ∧ u.read = r ∧ u.write = w ∧ u.output = o := by
  cases u
  unfold normalize
  split <;> simp [input] <;> omega

/-- Frozen tariff with read ≤ fresh ≤ write. The last two input rates
are described as increments; no token is charged twice. -/
structure Rates where
  read : Nat
  missPremium : Nat
  writePremium : Nat
  output : Nat

def miss (p : Rates) := p.read + p.missPremium

def charge (p : Rates) (u : Usage) :=
  miss p * u.fresh + p.read * u.read + (miss p + p.writePremium) * u.write +
    p.output * u.output

def total (xs : List Usage) (metric : Usage → Nat) := (xs.map metric).sum

def bill (p : Rates) (xs : List Usage) := total xs (charge p)

/-- Missing cache details leave an interval, even with known input/output totals. -/
theorem bounds (p : Rates) (u : Usage) :
    p.read * input u + p.output * u.output ≤ charge p u ∧
    charge p u ≤ (miss p + p.writePremium) * input u + p.output * u.output := by
  simp only [charge, input, miss, Nat.mul_add, Nat.add_mul]
  omega

/-- Reads discount the reference price. Writes add only their surcharge
to that same price. This identity survives arbitrary finite accumulation. -/
theorem ledger (p : Rates) (xs : List Usage) :
    bill p xs + p.missPremium * total xs Usage.read =
      miss p * total xs input + p.writePremium * total xs Usage.write +
        p.output * total xs Usage.output := by
  induction xs with
  | nil => simp [bill, total]
  | cons u xs ih =>
    simp only [bill, total, List.map_cons, List.sum_cons, Nat.mul_add] at *
    have single : charge p u + p.missPremium * u.read =
        miss p * input u + p.writePremium * u.write + p.output * u.output := by
      simp only [charge, miss, input, Nat.add_mul, Nat.mul_add]
      ac_rfl
    omega

/-- Fewer main-input tokens can coexist with more cache writes and output.
The overhead covers all separately billed work, e.g. summary regeneration.
The four nonnegative differences below need not be uniform across calls. -/
structure Change (base compact : List Usage) where
  saved : Nat
  lostReads : Nat
  extraWrites : Nat
  extraOutput : Nat
  inputs : total base input = total compact input + saved
  reads : total base Usage.read = total compact Usage.read + lostReads
  writes : total compact Usage.write = total base Usage.write + extraWrites
  outputs : total compact Usage.output = total base Usage.output + extraOutput

def penalties {base compact : List Usage} (p : Rates) (d : Change base compact) :=
  p.missPremium * d.lostReads + p.writePremium * d.extraWrites + p.output * d.extraOutput

theorem balance {base compact : List Usage} (p : Rates) (d : Change base compact) :
    bill p compact + miss p * d.saved = bill p base + penalties p d := by
  have old := ledger p base
  have new := ledger p compact
  rw [d.inputs, d.reads, Nat.mul_add, Nat.mul_add] at old
  rw [d.writes, d.outputs, Nat.mul_add, Nat.mul_add] at new
  unfold penalties
  omega

theorem cheaper_iff {base compact : List Usage} (p : Rates) (d : Change base compact)
    (overhead : Nat) :
    bill p compact + overhead < bill p base ↔
      penalties p d + overhead < miss p * d.saved := by
  have h := balance p d
  omega

theorem costlier_iff {base compact : List Usage} (p : Rates) (d : Change base compact)
    (overhead : Nat) :
    bill p base < bill p compact + overhead ↔
      miss p * d.saved < penalties p d + overhead := by
  have h := balance p d
  omega

/-- One transition, then n further uses of a stable prefix. -/
def horizon (p : Rates) (first warm : Usage) (extra n : Nat) :=
  charge p first + extra + n * charge p warm

theorem payback_iff (p : Rates) (b₀ b c₀ c : Usage) (extra n : Nat)
    (upfront : charge p b₀ ≤ charge p c₀ + extra)
    (gain : charge p c < charge p b) :
    horizon p c₀ c extra n < horizon p b₀ b 0 n ↔
      (charge p c₀ + extra - charge p b₀) / (charge p b - charge p c) < n := by
  rw [Nat.div_lt_iff_lt_mul (by omega), Nat.mul_sub]
  unfold horizon
  omega

theorem no_payback (p : Rates) (b₀ b c₀ c : Usage) (extra n : Nat)
    (upfront : charge p b₀ ≤ charge p c₀ + extra)
    (warm : charge p b ≤ charge p c) :
    horizon p b₀ b 0 n ≤ horizon p c₀ c extra n := by
  have h := Nat.mul_le_mul_left n warm
  unfold horizon
  omega

/-- Synthetic scaled rates, not a provider quote. -/
def prices : Rates := ⟨1, 9, 2, 20⟩
def original : Usage := ⟨10, 90, 0, 5⟩
def rebuild : Usage := ⟨50, 0, 10, 5⟩
def warm : Usage := ⟨10, 50, 0, 5⟩
def summary : Usage := ⟨10, 90, 0, 5⟩

theorem ambiguous :
    let a : Usage := ⟨0, 60, 0, 5⟩
    let b : Usage := ⟨0, 0, 60, 5⟩
    input a = input b ∧ a.output = b.output ∧
    charge prices a = 160 ∧ charge prices b = 820 ∧
    charge prices a < charge prices original ∧ charge prices original < charge prices b := by
  decide

theorem reversal :
    input original = 100 ∧ input rebuild = 60 ∧
    charge prices original = 290 ∧ charge prices rebuild + charge prices summary = 1010 ∧
    charge prices warm = 250 ∧
    horizon prices original original 0 17 < horizon prices rebuild warm (charge prices summary) 17 ∧
    horizon prices original original 0 18 = horizon prices rebuild warm (charge prices summary) 18 ∧
    horizon prices rebuild warm (charge prices summary) 19 < horizon prices original original 0 19 :=
  by decide

theorem threshold (n : Nat) :
    horizon prices rebuild warm (charge prices summary) n <
      horizon prices original original 0 n ↔ 19 ≤ n := by
  rw [payback_iff _ _ _ _ _ _ _ (by decide) (by decide)]
  change 18 < n ↔ _
  omega

end H26.Cost
