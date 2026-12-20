import Peri.Comparison.Scenarios

namespace Peri.Comparison

private theorem gemini_boundary :
    geminiCut {size := 62000, userCuts := [0], toolCall := true} = 0 ∧
    geminiCut {size := 62000, userCuts := [0]} = 62000 ∧
    geminiCut {size := 62000, userCuts := [0, 40000, 50000]} = 50000 := by decide

private def inflated : State :=
  let s : State := {history := {size := 81000, userCuts := [0, 1000], toolCall := true}
                    lastPrompt := 65000}
  s.check .gemini {}

private theorem rejection_is_charged :
    inflated.history.size = 81000 ∧ inflated.suppress = true ∧
    inflated.meter.auxCalls = 2 ∧ inflated.meter.auxInput = 2250 ∧
    inflated.meter.applied = 0 ∧ inflated.meter.discarded = 1 ∧
    (inflated.check .gemini {}).meter.auxCalls = 2 := by decide

private theorem open_code_can_start_at_end :
    let s := runTurn .openCode {} {} ⟨104000, [], 800, 10, 0⟩
    s.job.isSome = true ∧ s.meter.wait = 0 ∧ s.meter.applied = 0 := by decide

private theorem codex_uses_whole_snapshot :
    let h : History := { size := 112000, users := 32000 }
    quote .codexLocal {} h false = ⟨1, 112000, 2048, 22048⟩ ∧
    quote .codexRemote {} h false = ⟨1, 112000, 2048, 34048⟩ ∧
    quote .codexAsync {} h true = quote .codexRemote {} h false := by decide

-- 末条回复只有 16k 时，Pi 要保留上一整条用户消息，根本没有可摘要的前缀。
private theorem no_split_inside_user_message :
    (run .pi {} [⟨92000, [], 16000, 200, 0⟩]).meter.launched = 0 := by decide

private theorem terminal_checkpoints :
    let t : Turn := ⟨92000, [], 20000, 200, 0⟩
    (run .pi {} [t]).meter.applied = 1 ∧
    (run .periAsync {} [t]).meter.discarded = 1 ∧
    (run .periAsync {} [t]).meter.wait = 0 ∧
    (run .codexRemote {} [t]).meter.launched = 0 ∧
    (run .codexAsync {} [t]).meter.discarded = 1 := by decide

private theorem aider_checks_whole_messages :
    let t : Turn := ⟨2400, [], 2400, 10, 180⟩
    let first := (run .aider {} [t, t, t]).meter
    let second := (run .aider {} [t, t, t, t]).meter
    first.auxInput = 9600 ∧ first.applied = 1 ∧ first.discarded = 0 ∧
    second.auxInput = 21248 ∧ second.discarded = 1 := by decide

private theorem failed_work_is_visible :
    (run .aider {} [⟨1, List.replicate 4 ⟨1, 1, 0, 1⟩, 1, 0, 0⟩]).stop =
      some .reflections ∧
    (run .pi {} [⟨124000, [], 1, 1, 0⟩]).stop = some .window := by decide

/-- 同一个回合先到软门槛，随后到硬门槛。只调整一次可重叠的时长。 -/
private def trial (p : Profile) (work : Nat) : Meter :=
  (run p {} [⟨92000, [⟨1000, 25000, 20000, work⟩], 800, 0, 0⟩]).meter

private theorem async_does_not_dominate :
    (trial .peri 10).micro = 1 ∧ (trial .peri 10).wait = 0 ∧
    (trial .periAsync 10).wait = 108 ∧ (trial .periAsync 118).wait = 0 ∧
    (trial .periAsync 118).service = (trial .periAsync 10).service := by decide

end Peri.Comparison
