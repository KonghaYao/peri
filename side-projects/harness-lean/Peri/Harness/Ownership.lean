import Peri.Harness.Loop

/-!
# ACP Host 与 Agent 移交有效上下文

只取单会话的串行观察点。用和类型限制有效正文只有一位逻辑持有者。
disk 表示存储最终可读的历史，只有通过持久化屏障才允许重新装载。
见 peri-acp/src/host/{ownership,prompt/effective_context,prompt/prompt_turn}.rs。
-/

namespace Peri.Harness.Ownership

open Context

inductive Owner where
  | deferred
  | resident (hot : Transcript)
  | handedOff (hot : Transcript)
  | reloadRequired

structure State where
  disk : Transcript
  owner : Owner

/-- 只描述获准的移交。只读窗口可独立读取历史，不触发执行权转移。 -/
inductive Step : State → State → Prop where
  | load (d) : Step ⟨d, .deferred⟩ ⟨d, .resident (reload d)⟩
  | recover (d) : Step ⟨d, .reloadRequired⟩ ⟨d, .resident (reload d)⟩
  | beginTurn (d h) : Step ⟨d, .resident h⟩ ⟨d, .handedOff h⟩
  | confirmed (d h) (cs : List Change) :
      Step ⟨d, .handedOff h⟩ ⟨cs.foldl commit d, .handedOff (cs.foldl hotStep h)⟩
  | adopt (d h) : Step ⟨d, .handedOff h⟩ ⟨d, .resident h⟩
  -- 在途执行失活或写入结果不明。对存储最终保留下来的内容不做任何假设。
  | lost (d h actual) : Step ⟨d, .handedOff h⟩ ⟨actual, .reloadRequired⟩
  | barrierFailed (d h actual) : Step ⟨d, .resident h⟩ ⟨actual, .reloadRequired⟩

def Coherent (s : State) : Prop :=
  match s.owner with
  | .deferred | .reloadRequired => True
  | .resident h | .handedOff h => reload h = reload s.disk

theorem Step.preserves {s t : State} (step : Step s t) (h : Coherent s) : Coherent t := by
  cases step with
  | load d | recover d => exact cold_replay d []
  | confirmed d hot cs => exact replay d hot cs h
  | beginTurn | adopt => exact h
  | lost | barrierFailed => trivial

inductive Reachable : State → Prop where
  | start (d) : Reachable ⟨d, .deferred⟩
  | next {s t} (prev : Reachable s) (step : Step s t) : Reachable t

theorem Reachable.coherent {s : State} (path : Reachable s) : Coherent s := by
  induction path with
  | start => trivial
  | next _ step ih => exact step.preserves ih

/-- 即使之前有任意次移交和失活，Agent 在相同目录、策略和本轮更新下得到
    的请求，仍等于从存储有效历史构造的请求。 -/
theorem request_consistent {d hot : Transcript} (path : Reachable ⟨d, .handedOff hot⟩)
    (s : Loop.Scope) (vis : Loop.Policy) (live : Loop.Catalog) (changes : List Change) :
    Loop.reason s vis live (changes.foldl hotStep hot) =
      Loop.reason s vis live (changes.foldl commit d) :=
  Loop.same_request s vis live d hot path.coherent changes

/-- 不确定状态的下一步必须重读；不能直接把空容器移交给下一轮。 -/
theorem reload_before_use {d : Transcript} {s : State} (step : Step ⟨d, .reloadRequired⟩ s) :
    s = ⟨d, .resident (reload d)⟩ := by
  cases step
  rfl

-- 已提交的历史可能和丢失的热态不同，恢复后仍可执行。
private theorem recover_changed_history (d changed : Transcript) : Reachable ⟨changed, .handedOff (reload changed)⟩ := by
  exact (((((Reachable.start d).next (.load _)).next (.beginTurn _ _)).next
    (.lost _ _ changed)).next (.recover _)).next (.beginTurn _ _)

end Peri.Harness.Ownership
