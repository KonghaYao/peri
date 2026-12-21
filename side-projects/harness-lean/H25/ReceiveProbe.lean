import H07.Receive

/-! H25 · Receive's first matching index versus H07's maximal FIFO prefix. -/
namespace H25.ReceiveProbe
open H07.Receive

def splitAtFirst (w : Option Mark) (xs : List Row) : Choice :=
  let i := xs.findIdx (hold (bound w xs))
  ⟨xs.any active, xs.take i, xs.drop i⟩

theorem split_eq (w : Option Mark) (xs : List Row) :
    splitAtFirst w xs = select w xs := by
  have aux (p : Row → Bool) (ys : List Row) :
      ys.take (ys.findIdx p) = ys.takeWhile (fun x => !p x) ∧
      ys.drop (ys.findIdx p) = ys.dropWhile (fun x => !p x) := by
    induction ys with
    | nil => exact ⟨rfl, rfl⟩
    | cons a as ih =>
      cases ha : p a <;>
        simp [List.findIdx_cons, List.takeWhile_cons, List.dropWhile_cons, ha, ih.1, ih.2]
  have eq := aux (hold (bound w xs)) xs
  simp [splitAtFirst, select, eq.1, eq.2]

private def decodeMark : Char → Option (Option Mark)
  | 'n' => some none
  | '0' => some (some ⟨0, 0⟩)
  | '1' => some (some ⟨0, 1⟩)
  | '2' => some (some ⟨0, 2⟩)
  | '3' => some (some ⟨1, 3⟩)
  | '9' => some (some ⟨0, 9⟩)
  | _ => none

private def encodeIds (xs : List Row) : String :=
  String.intercalate "," (xs.map fun x => toString x.key.id)

def probe (line : String) : Option String := do
  let 'R' :: m :: codes := line.toList | none
  let w ← decodeMark m
  guard (codes.all ("peohcstau".toList.contains ·))
  let xs : List Row := codes.zipIdx.map fun (c, i) =>
    ⟨⟨i / 2, i+1⟩, "sta".toList.contains c, c == 't' || c == 'a', c == 'e'⟩
  let r := select w xs
  return (if r.stop then "R1|" else "R0|") ++ encodeIds r.consumed ++ "|" ++
    encodeIds r.deferred ++ "|" ++ toString r.count

def run : IO Unit := do
  let stream ← IO.getStdin
  repeat
    let line ← stream.getLine
    if line.isEmpty then break
    let some result := probe (line.dropRight 1)
      | throw (IO.userError "invalid Receive probe input")
    IO.println result

end H25.ReceiveProbe
