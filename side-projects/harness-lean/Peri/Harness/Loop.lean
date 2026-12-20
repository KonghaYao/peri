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
  id : String
  name : String
  complete : Bool
  /-- 对本次参数、目标和调用身份执行权限及审批检查后的判定。 -/
  approved : Policy

/-- 与 tool_dispatcher.rs 一致，先剔除空 ID 和同批重号的每一次调用。
    返回值只表示准入，执行结果和外部副作用在模型之外。 -/
def dispatch (r : Request) (call : Attempt) (ids : List String) : Option Target :=
  if call.complete && call.id != "" && ids.count call.id == 1 then
    (r.pinned call.name).filter call.approved
  else none

theorem dispatch_iff (s : Scope) (vis : Policy) (live : Catalog) (hot : Transcript)
    (call : Attempt) (ids : List String) (t : Target) :
    dispatch (reason s vis live hot) call ids = some t ↔
      call.complete = true ∧ call.id ≠ "" ∧ ids.count call.id = 1 ∧
      live call.name = some t ∧ s.frozen t = true ∧
      (∀ p ∈ s.restrictions, p t = true) ∧ vis t = true ∧ call.approved t = true := by
  unfold dispatch
  split <;> simp_all [reason, permit_iff, and_assoc]

/-- Loader、重连等可以改变下一轮目录。同一批中的调用仍使用 Reason 的绑定。 -/
inductive Event where
  | publish (catalog : Catalog)
  | invoke (call : Attempt)

/-- 整批完整调用先统计 ID。即使后续无法解析目标，该 ID 也参与重号判定。 -/
def callIds (events : List Event) : List String :=
  events.filterMap fun e => match e with
    | .publish _ => none
    | .invoke call => if call.complete then some call.id else none

/-- 无论中间穿插哪些调用或目录更新，同批中两个完整调用冲突时都不能进入执行。 -/
theorem duplicate_rejected (r : Request) (a b : Attempt) (same : a.id = b.id)
    (ha : a.complete = true) (hb : b.complete = true) (xs ys zs : List Event) :
    let ids := callIds (xs ++ .invoke a :: (ys ++ .invoke b :: zs))
    dispatch r a ids = none ∧ dispatch r b ids = none := by
  intro ids
  have repeats : ids.count b.id ≠ 1 := by
    simp [ids, callIds, ha, hb, same]
    omega
  simp [dispatch, same, repeats]

private def runBatch (r : Request) (ids : List String) (live : Catalog) :
    List Event → Catalog × List Target
  | [] => (live, [])
  | .publish next :: events => runBatch r ids next events
  | .invoke call :: events =>
    let (next, targets) := runBatch r ids live events
    (next, (dispatch r call ids).toList ++ targets)

def act (r : Request) (live : Catalog) (events : List Event) : Catalog × List Target :=
  runBatch r (callIds events) live events

/-- 目录发布不影响本批准入或顺序。不同 ID 可以合法调用同一工具。 -/
theorem batch_pinned (r : Request) (live : Catalog) (events : List Event) :
    (act r live events).2 = events.filterMap (fun e => match e with
      | .publish _ => none
      | .invoke call => dispatch r call (callIds events)) := by
  unfold act
  generalize callIds events = ids
  induction events generalizing live with
  | nil => rfl
  | cons e rest ih =>
    cases e with
    | publish next => exact ih next
    | invoke call =>
      cases hd : dispatch r call ids <;> simp [runBatch, hd, ih, List.filterMap_cons]

/-- 批量结论将固定绑定与单次调用的检查合并。即使发布任意新目录，
    每个准入的目标仍能追溯到原目录和一个已获准的完整调用。 -/
theorem batch_authorized (s : Scope) (vis : Policy) (live : Catalog) (hot : Transcript)
    (events : List Event) (t : Target)
    (sent : t ∈ (act (reason s vis live hot) live events).2) :
    s.frozen t = true ∧ (∀ p ∈ s.restrictions, p t = true) ∧ vis t = true ∧
      ∃ call, .invoke call ∈ events ∧ call.complete = true ∧
        call.id ≠ "" ∧ (callIds events).count call.id = 1 ∧
        live call.name = some t ∧ call.approved t = true := by
  rw [batch_pinned, List.mem_filterMap] at sent
  obtain ⟨e, mem, result⟩ := sent
  cases e with
  | publish => contradiction
  | invoke call =>
    obtain ⟨complete, nonempty, unique, binding, frozen, restricted, visible, approved⟩ :=
      (dispatch_iff s vis live hot call (callIds events) t).mp result
    exact ⟨frozen, restricted, visible, call, mem, complete, nonempty, unique, binding, approved⟩

/-- 即使同名目标被换绑，当前批次也不得把旧来源的审批迁到新来源。 -/
private theorem rebind_does_not_transfer_approval :
    let localTool : Target := ⟨"builtin", "Read"⟩
    let remote : Target := ⟨"external", "Read"⟩
    let allow : Policy := fun _ => true
    let call : Attempt := ⟨"1", "Read", true, (· == localTool)⟩
    let old : Catalog := fun _ => some localTool
    let request := reason ⟨allow, []⟩ allow old ⟨[], []⟩
    let (live, sent) := act request old [.publish (fun _ => some remote), .invoke call]
    sent = [localTool] ∧ (act (reason ⟨allow, []⟩ allow live ⟨[], []⟩) live [.invoke call]).2 = [] := by
  decide

-- 两条重号调用跨目录更新且目标不同，均需拒绝。保留另两条独立的同名调用。
private theorem reject_conflicting_ids_only :
    let read : Target := ⟨"builtin", "Read"⟩
    let cat : Catalog := fun name => some ⟨"builtin", name⟩
    let allow : Policy := fun _ => true
    let request := reason ⟨allow, []⟩ allow cat ⟨[], []⟩
    let call (id name : String) : Event := .invoke ⟨id, name, true, allow⟩
    (act request cat [call "dup" "Read", call "1" "Read", .publish (fun _ => none),
        call "dup" "Bash", call "" "Read", call "2" "Read"]).2 = [read, read] := by decide

end Peri.Harness.Loop
