import Peri.Modules.Routing
import Peri.Harness.Ownership

/-!
# 由宿主绑定到 Agent 的一次执行

把路由、上下文移交、部署策略和本批工具准入放在同一个观察点。
比较的是相同逻辑输入下的两种可选部署，不要求两个调度器同时写同一会话。
-/
namespace Peri.Turn

open Modules.Routing Harness Harness.Context

/-- 一次已获准的执行。received 是 Receive 移交的输入，prepare 记录之后
    Compact 和请求准备阶段确认的更新。两者都按原提交顺序重放。 -/
structure Frame where
  disk : Transcript
  hot : Transcript
  handed : Ownership.Reachable ⟨disk, .handedOff hot⟩
  received : List Message
  prepare : List Change
  scope : Loop.Scope
  visible : Loop.Policy
  catalog : Loop.Catalog

/-- requiresLocal 由可信绑定提供，指依赖部署本地能力的工具，如内置或 stdio MCP。
    Mini 仍受冻结和会话约束。Cluster 在此基础上再关闭本地来源。 -/
def deploy (mode : Mode) (requiresLocal : Loop.Policy) (s : Loop.Scope) : Loop.Scope :=
  match mode with
  | .mini => s
  | .cluster =>
    { s with restrictions := (fun t => !requiresLocal t) :: s.restrictions }

def request (mode : Mode) (requiresLocal : Loop.Policy) (f : Frame) : Loop.Request :=
  let changes := Change.append f.received :: f.prepare
  Loop.reason (deploy mode requiresLocal f.scope) f.visible f.catalog (changes.foldl hotStep f.hot)

/-- 在相同历史、输入和已提交变更下，共用相同的上下文来源。
    这项等价只覆盖消息投影的输入，工具目录和最终请求可以不同。 -/
theorem routed_context {roots : Roots} {k s : Nat} {trace : List Node} {mode : Mode}
    (route : Runs roots (.client (.swarm mode k)) trace s)
    (localOnly : Loop.Policy) (frames : Nat → Frame) :
    (roots k).map (fun id => (request mode localOnly (frames id)).context) =
      some (reload ((Change.append (frames s).received :: (frames s).prepare).foldl
        commit (frames s).disk)) := by
  have bound : roots k = some s := route.bound
  simp only [bound, Option.map, request, Ownership.request_consistent (frames s).handed]
  rfl

theorem cluster_closed (localOnly : Loop.Policy) (f : Frame) (events : List Loop.Event)
    (t : Loop.Target)
    (sent : t ∈ (Loop.act (request .cluster localOnly f) f.catalog events).2) :
    localOnly t = false ∧ f.scope.frozen t = true := by
  obtain ⟨frozen, permitted, _⟩ := Loop.batch_authorized _ _ _ _ _ _ sent
  have allowed := permitted (fun target => !localOnly target) List.mem_cons_self
  exact ⟨by simpa using allowed, frozen⟩

-- 同一份冻结上限和候选绑定，部署差异足以改变准入结果。
private theorem deployment_changes_admission :
    let allow : Loop.Policy := fun _ => true
    let empty : Transcript := ⟨[], []⟩
    let read : Loop.Target := ⟨"builtin", "Read"⟩
    let f : Frame := ⟨empty, empty, ((Ownership.Reachable.start empty).next
      (.load _)).next (.beginTurn _ _), [], [], ⟨allow, []⟩, allow, fun _ => some read⟩
    let call : Loop.Attempt := ⟨"1", "Read", true, allow⟩
    let localOnly : Loop.Policy := fun t => t.source == "builtin"
    let sent mode := (Loop.act (request mode localOnly f) f.catalog [.invoke call]).2
    sent .mini = [read] ∧ sent .cluster = [] := by decide

end Peri.Turn
