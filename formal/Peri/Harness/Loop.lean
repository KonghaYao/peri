import Peri.Harness.Context

/-!
# Reason 与 Act 的请求边界（ARC-FROZEN-001、ARC-TOOLS-001）

只观察成功到达 Reason 的迭代。Receive 的原子移交、Compact 与请求准备产生的
已提交变更由 Context.Change 表示。模型输出按完整调用与未完成片段区分。
只考虑由模型发起的调用，名字冲突、别名与 ToolInvoke 已解析为规范目标。
-/

namespace Peri.Harness.Loop

open Context

/-- 同名工具按来源实例与原名区分，source 包含区分实现所需的代次。 -/
structure Target where
  source : String
  original : String
  deriving DecidableEq

abbrev Policy := Target → Bool
abbrev Catalog := String → Option Target

structure Scope where
  frozen : Policy
  restrictions : List Policy

/-- restrictions 是当前部署、派生执行面和会话过滤器对继承能力施加的约束。 -/
def Scope.permit (s : Scope) : Policy :=
  s.restrictions.foldl (fun previous limit t => previous t && limit t) s.frozen

theorem permit_iff (s : Scope) (t : Target) :
    s.permit t = true ↔ s.frozen t = true ∧ ∀ p ∈ s.restrictions, p t = true := by
  rcases s with ⟨base, limits⟩
  unfold Scope.permit
  induction limits generalizing base with
  | nil => simp
  | cons limit rest ih => simp [ih, and_assoc]

/-- 只取消息投影的输入和模型可达的工具，省略后续 provider 编码。 -/
structure Request where
  context : Transcript
  pinned : Catalog

def reason (scope : Scope) (visible : Policy) (live : Catalog) (hot : Transcript) : Request :=
  { context := reload hot
    pinned := fun name => (live name).filter fun t => scope.permit t && visible t }

/-- 只替换历史的加载方式，保持本次执行环境及其目录相同。 -/
theorem same_request (s : Scope) (vis : Policy) (live : Catalog) (disk hot : Transcript)
    (coherent : reload hot = reload disk) (changes : List Change) :
    reason s vis live (changes.foldl hotStep hot) =
    reason s vis live (changes.foldl commit disk) := by
  simp only [reason, replay disk hot changes coherent]

structure Attempt where
  name : String
  complete : Bool
  /-- 对本次参数、目标和调用身份执行权限及审批检查后的判定。 -/
  approved : Policy

/-- 返回可进入执行器的目标。调用成功、被取消和外部副作用均在此边界之后。 -/
def dispatch (r : Request) (call : Attempt) : Option Target :=
  if call.complete then (r.pinned call.name).filter call.approved else none

theorem dispatch_iff (s : Scope) (vis : Policy) (live : Catalog) (hot : Transcript)
    (call : Attempt) (t : Target) :
    dispatch (reason s vis live hot) call = some t ↔
      call.complete = true ∧ live call.name = some t ∧ s.frozen t = true ∧
      (∀ p ∈ s.restrictions, p t = true) ∧ vis t = true ∧ call.approved t = true := by
  cases hc : call.complete <;> simp [dispatch, hc, reason, Option.filter_eq_some, permit_iff, and_assoc]

/-- Loader、重连等可以改变下一轮目录。同一批中的调用仍使用 Reason 的绑定。 -/
inductive Event where
  | publish (catalog : Catalog)
  | invoke (call : Attempt)

def act (r : Request) (live : Catalog) : List Event → Catalog × List Target
  | [] => (live, [])
  | .publish next :: events => act r next events
  | .invoke call :: events =>
    let (next, targets) := act r live events
    (next, (dispatch r call).toList ++ targets)

/-- 对全部交错顺序，实际准入列表恰好是固定请求对各调用的独立判定，保留重复调用。 -/
theorem batch_pinned (r : Request) (live : Catalog) (events : List Event) :
    (act r live events).2 = events.filterMap (fun e => match e with
      | .publish _ => none
      | .invoke call => dispatch r call) := by
  induction events generalizing live with
  | nil => rfl
  | cons e rest ih =>
    cases e with
    | publish next => exact ih next
    | invoke call =>
      cases hd : dispatch r call <;> simp [act, hd, ih, List.filterMap_cons]

/-- 批量结论将固定绑定与单次调用的检查合并。即使发布任意新目录，
    每个准入的目标仍能追溯到原目录和一个已获准的完整调用。 -/
theorem batch_authorized (s : Scope) (vis : Policy) (live : Catalog) (hot : Transcript)
    (events : List Event) (t : Target)
    (sent : t ∈ (act (reason s vis live hot) live events).2) :
    s.frozen t = true ∧ (∀ p ∈ s.restrictions, p t = true) ∧ vis t = true ∧
      ∃ call, .invoke call ∈ events ∧ call.complete = true ∧
        live call.name = some t ∧ call.approved t = true := by
  rw [batch_pinned, List.mem_filterMap] at sent
  obtain ⟨e, mem, result⟩ := sent
  cases e with
  | publish => contradiction
  | invoke call =>
    obtain ⟨complete, binding, frozen, restricted, visible, approved⟩ :=
      (dispatch_iff s vis live hot call t).mp result
    exact ⟨frozen, restricted, visible, call, mem, complete, binding, approved⟩

/-- 即使同名目标被换绑，当前批次也不得把旧来源的审批迁到新来源。 -/
example :
    let localTool : Target := ⟨"builtin", "Read"⟩
    let remote : Target := ⟨"external", "Read"⟩
    let allow : Policy := fun _ => true
    let call : Attempt := ⟨"Read", true, (· == localTool)⟩
    let old : Catalog := fun _ => some localTool
    let request := reason ⟨allow, []⟩ allow old ⟨[], []⟩
    let (live, sent) := act request old [.publish (fun _ => some remote), .invoke call]
    sent = [localTool] ∧ dispatch (reason ⟨allow, []⟩ allow live ⟨[], []⟩) call = none := by
  decide

end Peri.Harness.Loop
