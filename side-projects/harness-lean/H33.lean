import H33.Control
import H33.Queue
import H33.Durable
import H33.History
import H07.Durable.Host
import H07.Durable.Stop

/-! H33 uses H07 as the object under review. The release experiment matches
only a projection: starts, live calls and stopped reentry. Tickets are ghost
state and the local test provider holds each recovery request open. -/
namespace H33
open DurableRecovery.Host

def checkpoints : List (List Event) :=
  let k := Key.mk 1 7
  let owner := launch k 1
  let blocked := owner ++ [⟨k, 2, .acquire .prepare true⟩]
  let dead := blocked ++ [⟨k, 1, .close 1⟩]
  let successor := dead ++ [
    ⟨k, 3, .acquire .prepare true⟩, ⟨k, 3, .enqueue 2 true⟩, ⟨k, 3, .close 2⟩,
    ⟨k, 3, .acquire .execute true⟩, ⟨k, 3, .dispatch 3 true⟩]
  [owner, blocked, dead, successor, successor ++ [⟨k, 3, .close 3⟩]]

def observeHost (es : List Event) : List Nat :=
  let key := Key.mk 1 7
  [count true key .start empty es, live (slot (run true empty es) key).phase]

theorem process_witness :
    checkpoints.map observeHost = [[1,1], [1,1], [1,0], [2,1], [2,0]] := by decide

open DurableRecovery.Stop in
theorem stop_reopen :
    Observation.selected ∉ (DurableRecovery.Stop.run guarded
      (DurableRecovery.Stop.run guarded initial [.explicit, .check, .stop]).1
      [.crash, .check, .check, .check]).2 := by
  exact fixed [.explicit, .check] [.crash, .check, .check, .check] (by decide)

end H33
