import H32.FileChange

namespace H32.FileChange
namespace Cases

def script (p : Profile) (rs : List Request) : Strategy :=
  ⟨p,fun h => rs[h.length]?⟩

def one (i : Path) (tool : Tool) : Job := ⟨[],[⟨i,.modify tool⟩]⟩

/-- Read a source and destination. A different actor may have updated
the source between Read and Edit. After a conflict, read the pair again. -/
def syncTask : Task := {
  readable := [0,1], writable := [1], goals := [.same 0 1]
  finalCheck := [.same 0 1] }

def pairRead := Request.read [⟨0,.window 0 1⟩,⟨1,.whole⟩]

def sync : Strategy := ⟨⟨.claude,false⟩, fun h =>
  match h.getLast? with
  | none => some pairRead
  | some (_, .read [⟨a,.window 0 [v]⟩,⟨b,.whole old⟩]) =>
    some (.submit [⟨[(0,a),(1,b)],[⟨1,.modify (.literal old [v] false)⟩]⟩])
  | some (_, .submit [ack]) =>
    some (if ack.wrote then .verify [.same 0 1] else pairRead)
  | _ => none⟩

def stable : World :=
  {initial := fun p => ⟨0, if p = 0 then some [3] else some [1]⟩}

def raced : World :=
  {stable with before := fun k s p => if k = 1 ∧ p = 0 then ⟨1,some [4]⟩ else s p}

theorem recover :
    feasible syncTask [stable,raced] 5 sync ∧
    (sync.run syncTask stable 5).frames.length = 3 ∧
    (sync.run syncTask raced 5).frames.length = 5 ∧
    ((sync.run syncTask raced 5).frames.map Frame.exchange)[1]?.map Prod.snd =
      some (.submit [⟨false,[]⟩]) ∧
    (sync.run syncTask raced 5).final 1 = ⟨1,some [4]⟩ ∧
    ¬ feasible syncTask [stable,raced] 4 sync := by decide +kernel

/-- Two sites, one partial success. Never replay a successful edit.
The required observation cannot be replaced by a cheaper direct rewrite. -/
def localWorld : World :=
  {initial := fun p => ⟨0, if p = 0 then some [1,2,3] else none⟩}

def localTask : Task := {
  readable := [0], writable := [0], goals := [.body 0 (some [5,8,3])]
  milestones := [.read ⟨0,.window 0 2⟩ ⟨1,.window 0 [5,2]⟩] }

def partialPlan : Strategy := ⟨⟨.exact,false⟩, fun h =>
  match h.getLast? with
  | none => some (.read [⟨0,.whole⟩])
  | some (_, .read [⟨r,.whole doc⟩]) =>
    some (.submit [one 0 (.edit (.batch ⟨r,doc⟩ [([1],[5]),([4],[8])]))])
  | some (_, .submit [⟨true,[(0,[true,false])]⟩]) =>
    some (.read [⟨0,.window 0 2⟩])
  | some (_, .read [⟨r,.window 0 [5,2]⟩]) =>
    some (.submit [one 0 (.edit (.batch ⟨r,[5,2,3]⟩ [([2],[8])]))])
  | _ => none⟩

theorem partial_and_read :
    let direct := script ⟨.claude,false⟩
      [.submit [one 0 (.literal [1,2] [5,8] false)]]
    feasible localTask [localWorld] 4 partialPlan ∧
    (partialPlan.run localTask localWorld 4).final 0 = ⟨2,some [5,8,3]⟩ ∧
    (direct.run localTask localWorld 4).final 0 = ⟨1,some [5,8,3]⟩ ∧
    ¬ feasible localTask [localWorld] 4 direct ∧
    feasible {localTask with milestones := []} [localWorld] 4 direct := by decide +kernel

/-- Same two paths and postcondition. Changing visibility alone rules
out a separate pair of otherwise independent jobs. -/
theorem publish_boundary :
    let world : World := {initial := fun _ => ⟨0,some [7]⟩}
    let goal : Task := {
      readable := [0,1], writable := [0,1],
      goals := [.body 0 (some [8]),.body 1 (some [8])] }
    let tight := { goal with invariant := [.same 0 1] }
    let a := one 0 (.literal [7] [8] false)
    let b := one 1 (.literal [7] [8] false)
    let apart := script ⟨.claude,false⟩ [.submit [a,b]]
    let together := script ⟨.claude,false⟩ [.submit [⟨[],a.changes ++ b.changes⟩]]
    feasible goal [world] 1 apart ∧ ¬ feasible tight [world] 1 apart ∧
      feasible tight [world] 1 together := by decide +kernel

/-! A controlled comparison. Initial content is a task premise, so these
particular plans need no paid Read. All must preserve file existence.
Independent jobs run in parallel. One grouped job prepares its changes serially.
Every parameter is synthetic; no timings or tokenizer are assumed. -/
def pairWorld : World :=
  {initial := fun i => ⟨0, if i = 0 then some (List.range' 1 12) else some [7]⟩}

def pairTask : Task := {
  readable := [0,1], writable := [0,1]
  goals := [.body 0 (some (List.replicate 12 0)),.body 1 (some [8])]
  invariant := [.same 0 0,.same 1 1] }

def bulk := one 0 (.literal (List.range' 1 12) (List.replicate 12 0) false)
def tiny := one 1 (.literal [7] [8] false)
def generate := one 0 (.bash ⟨.seq 1 12,[.fill 0]⟩)
def scripted := one 1 (.bash ⟨.literal [7],[.fill 8]⟩)

def nativeOnly := script ⟨.claude,false⟩ [.submit [bulk,tiny]]
def shellOnly := script ⟨.off,true⟩ [.submit [generate,scripted]]
def mixed := script ⟨.claude,true⟩ [.submit [generate,tiny]]
def tooLittle := script ⟨.claude,false⟩ [.submit [tiny]]

def grouped := script ⟨.claude,false⟩ [.submit [⟨[],bulk.changes ++ tiny.changes⟩]]

/-- Constructed field widths. No command receives a zero-payload fallback. -/
def priceChange (program startup : Nat) (c : Change) : Cost.Charge :=
  let edit := fun selector old new context =>
    Cost.Charge.mk (.edit 10 selector old new context 2) 0 1 false
  match c.op with
  | .create d => edit 0 0 (10*d.length) 0
  | .remove => edit 0 0 0 0
  | .copy _ => edit 2 0 0 0
  | .modify (.literal x y _) => edit 0 (10*x.length) (10*y.length) 0
  | .modify (.edit cmd) =>
    match cmd with
    | .claude h => edit 0 10 10 (20*h.ctx.length)
    | .codex hs => edit (2*hs.length) (10*hs.length) (10*hs.length)
        (10*(hs.map fun h => h.ctx.length).sum)
    | .row .. => edit 8 0 10 0
    | .snapshot base .. => edit (2+10*base.length) 0 10 0
    | .strict base xs | .batch base xs =>
      edit (1+10*base.doc.length) (10*(xs.map fun x => x.1.length).sum)
        (10*(xs.map fun x => x.2.length).sum) 0
  | .modify (.bash b) =>
    let guard := match b.input with
      | .literal d => 10*d.length
      | .seq .. => 20
    let values := (b.steps.map fun r => match r with | .erase .. => 20 | _ => 10).sum
    {item := .bash 10 (program*b.steps.length) 0 guard values 2, startup, work := 1}

def readPayload (e : Evidence) := 1 + match e.result with
  | .whole d | .window _ d => 10*d.length
  | .matches xs => 2*xs.length
  | .tags xs => 4*xs.length
  | .meta _ => 1
  | .missing => 0

/-- In this tariff a group pays each member's envelope and payload.
Guards and returned bitmap entries are separate from those envelopes. -/
def exampleRate (exposure program startup : Nat) : Tariff where
  exposure p := if p.shell then exposure else 0
  read _ qs es := {
    item := .read (10*qs.length + (qs.map fun q => match q.mode with
      | .matches d => 10*d.length | .tags xs => 2*xs.length | _ => 0).sum)
      (es.map readPayload).sum
    work := 1 }
  verify _ ts _ := {
    item := .verify (10*ts.length + (ts.map fun t => match t with
      | .body _ (some d) => 10*d.length | _ => 0).sum) 2
    work := 1 }
  job _ j a :=
    let cs := j.changes.map (priceChange program startup)
    { item := .group (2*j.guards.length) (cs.map Cost.Charge.tokens).sum
        (a.items.map fun pair => pair.2.length).sum
      startup := (cs.map Cost.Charge.startup).sum
      work := (cs.map Cost.Charge.work).sum }

/-- Only this recovery policy always rereads the pair then resubmits
immediately after rejection. Attribute just those two calls to recovery. -/
def recoveryRate : Tariff :=
  let rate := exampleRate 8 20 4
  let rejected := fun h : History => match h.getLast? with
    | some (_, .submit [⟨false,[]⟩]) => true
    | _ => false
  { rate with
    read := fun h qs es => {rate.read h qs es with retry := rejected h}
    job := fun h j a => {rate.job h j a with retry := rejected h.dropLast} }

theorem retry_bill :
    let steady := sync.run syncTask stable 5
    let conflict := sync.run syncTask raced 5
    steady.total recoveryRate sync.tools = ⟨90,3⟩ ∧
    conflict.total recoveryRate sync.tools = ⟨168,5⟩ ∧
    Cost.retryTokens (ledger recoveryRate [] steady.frames) = 0 ∧
    Cost.retryTokens (ledger recoveryRate [] conflict.frames) = 78 := by decide +kernel

theorem invalid_revision :
    let slipped := {stable with before := fun k s p =>
        if k = 1 ∧ p = 0 then ⟨0,some [4]⟩ else s p}
    (sync.run syncTask slipped 5).stop = .invalidWorld ∧
    (sync.run syncTask slipped 5).frames.length = 1 ∧
    ¬ feasible syncTask [slipped] 5 sync := by decide +kernel

def bill (a : Strategy) (e p t : Nat) :=
  (a.run pairTask pairWorld 1).total (exampleRate e p t) a.tools

theorem mixed_boundary (e p t : Nat) :
    (bill mixed e p t).tokens < (bill nativeOnly e p t).tokens ↔ e + p < 210 := by
  change (0 + (10 + p * 1 + 0 + 20 + 10 + 2) + 32) + e < 284 ↔ e + p < 210
  omega

theorem task_ranking :
    let plans := [tooLittle,nativeOnly,shellOnly,mixed,grouped]
    let rate := exampleRate 8 20 4
    ¬ feasible pairTask [pairWorld] 1 tooLittle ∧
    feasible pairTask [pairWorld] 1 nativeOnly ∧
    feasible pairTask [pairWorld] 1 shellOnly ∧
    feasible pairTask [pairWorld] 1 mixed ∧
    feasible pairTask [pairWorld] 1 grouped ∧ bill grouped 8 20 4 = ⟨284,2⟩ ∧
    bill nativeOnly 8 20 4 = ⟨284,1⟩ ∧ bill shellOnly 8 20 4 = ⟨122,5⟩ ∧
    bill mixed 8 20 4 = ⟨102,5⟩ ∧
    optimum pairTask [pairWorld] 1 rate Cost.Total.tokens plans = some 102 ∧
    optimum pairTask [pairWorld] 1 rate Cost.Total.ticks plans = some 1 := by decide +kernel

end Cases
end H32.FileChange

/-! File-change tasks with competing policies. Scripted requests below use known
initial bodies. World-dependent values in the fan-out policy come from replies. -/
namespace H32.FileChange.Scenarios

open Cases (one script)

private def single (xs : List Nat) : World :=
  {initial := fun i => ⟨0, if i = 0 then some xs else none⟩}

private def desired (xs : List Nat) : Task :=
  {readable := [0], writable := [0], goals := [.body 0 (some xs)]}

private def write (op : Tool) := Request.submit [one 0 op]

/-- The editor capability controls read evidence as well as writes.
The same scope admits a full read but rejects unavailable tags, illegal
paths, attempts to smuggle a second editor and an unlicensed shell. -/
theorem scope_checks :
    let w := single [1]
    let t := desired [1]
    let act := fun r => ((script ⟨.claude,false⟩ [r]).run t w 1).stop
    act (.read [⟨0,.whole⟩]) = .done ∧
    act (.read [⟨0,.tags [0]⟩]) = .blocked ∧
    act (.read [⟨1,.whole⟩]) = .blocked ∧
    act (.verify [.same 0 1]) = .blocked ∧
    act (.submit [⟨[(1,0)],[⟨0,.remove⟩]⟩]) = .blocked ∧
    act (write (.edit (.row 0 1 2))) = .blocked ∧
    act (write (.bash ⟨.seq 1 1,[.add 1]⟩)) = .blocked ∧
    act (.submit [one 1 (.literal [1] [2] false)]) = .blocked := by decide +kernel

/-- Preserve both the order and the grouping of submit receipts. -/
def receipts (trace : Trace) : List (List Bool) :=
  trace.frames.filterMap fun f =>
    match f.exchange.2 with
    | .submit replies => some (replies.map Ack.wrote)
    | _ => none

private def fanTask : Task := {
  readable := [0,1,2], writable := [1,2]
  goals := [.same 0 1,.same 0 2], finalCheck := [.same 0 1,.same 0 2] }

private def derived (p rev value : Nat) : Job :=
  ⟨[(0,rev),(p,0)],[⟨p,.modify (.literal [1] [value] false)⟩]⟩

private def fan : Strategy := ⟨⟨.claude,false⟩, fun h =>
  match h.getLast? with
  | none => some (.read [⟨0,.window 0 1⟩])
  | some (_, .read [⟨rev,.window 0 [v]⟩]) =>
      some (.submit [derived 1 rev v,derived 2 rev v])
  | some (_, .submit _) => some (.verify fanTask.finalCheck)
  | _ => none⟩

/-- F01–F02. Both destinations depend on the same source read. Changing
the source invalidates both writes. Changing one destination spares the other. -/
theorem shared_source :
    let a : World := {initial := fun p => ⟨0,if p = 0 then some [3] else some [1]⟩}
    let b : World := {initial := fun p => ⟨0,if p = 0 then some [4] else some [1]⟩}
    let disturb := fun i : Path =>
      {a with before := fun k s p => if k = 1 ∧ p = i then ⟨1,some [9]⟩ else s p}
    feasible fanTask [a,b] 3 fan ∧
    receipts (fan.run fanTask a 3) = [[true,true]] ∧
    receipts (fan.run fanTask (disturb 0) 3) = [[false,false]] ∧
    receipts (fan.run fanTask (disturb 2) 3) = [[true,false]] ∧
    (fan.run fanTask (disturb 2) 3).final 1 = ⟨1,some [3]⟩ ∧
    ¬ feasible fanTask [disturb 2] 3 fan := by decide +kernel

/-- F03. Copying a new version requires a later round. An independent
wave is blocked, and one atomic job really does copy the old source. -/
theorem ordered_copy :
    let w := single [3]
    let t : Task := {
      readable := [0,1], writable := [0,1]
      goals := [.same 0 1,.body 0 (some [4])]}
    let update := one 0 (.literal [3] [4] false)
    let copy : Job := ⟨[],[⟨1,.copy 0⟩]⟩
    let plan := script ⟨.claude,false⟩
    let wave := plan [.submit [update,copy]]
    let atomic := plan [.submit [⟨[],update.changes ++ copy.changes⟩]]
    let later := plan [.submit [update],.submit [copy]]
    (wave.run t w 1).stop = .blocked ∧
    receipts (atomic.run t w 1) = [[true]] ∧
    (atomic.run t w 1).final 1 = ⟨1,some [3]⟩ ∧
    ¬ feasible t [w] 1 atomic ∧ feasible t [w] 2 later := by decide +kernel

/-- F06. A suffix occurrence at offset i survives a prefix replacement.
The stale address succeeds exactly on tag equality. For a nontrivial
edit the intended result is obtained exactly when the prefix length holds.
This applies pointwise to every queued address against the same live body. -/
theorem suffix_target (oldLen rev i old value : Nat) (front tail : List Nat)
    (seen : tail[i]? = some old) (changed : old ≠ value) :
    let live := front ++ tail
    let run := (Tool.edit (.row (oldLen+i) old value)).run ⟨rev,live⟩
    (run.isSome ↔ live[oldLen+i]? = some old) ∧
    (run = some (live.set (front.length+i) value,[]) ↔ oldLen = front.length) := by
  dsimp only
  refine ⟨Tool.edit_iff ..,?_⟩
  have good : (front ++ tail)[front.length+i]? = some old := by
    rw [List.getElem?_append_right (by omega), Nat.add_sub_cancel_left, seen]
  by_cases e : oldLen = front.length
  · simp [e,Tool.run,Edit.execute,Edit.reply,Edit.write,Locator.row,Locator.put,good]
  have ne : oldLen + i ≠ front.length + i := by omega
  have diff : (front ++ tail).set (oldLen+i) value ≠ (front ++ tail).set (front.length+i) value := by
    intro eq
    have h := congrArg (fun t => t[front.length+i]?) eq
    dsimp only at h
    rw [List.getElem?_set_ne ne,List.getElem?_set_self (List.getElem?_eq_some_iff.mp good).choose,
      good] at h
    exact changed (Option.some.inj h)
  simp at diff
  by_cases h : (front ++ tail)[oldLen+i]? = some old <;>
    simp [Tool.run,Edit.execute,Edit.reply,Edit.write,Locator.row,Locator.put,e,h,diff]

/-- F06. Deleting at least as many rows as remain puts every old suffix
coordinate past the end, regardless of the tag or the replacement. -/
theorem prefix_cut (tail : List Nat) (cut : Nat) (short : tail.length ≤ cut) :
    ∀ i tag value : Nat,
      ((Tool.edit (.row (cut+i) tag value)).run ⟨1,tail⟩).isSome = false := by
  intro i tag value
  have miss : tail[cut+i]? = none := List.getElem?_eq_none (by omega)
  apply Bool.eq_false_iff.mpr
  intro hit
  have bad := (Tool.edit_iff ..).mp hit
  change tail[cut+i]? = some tag at bad
  simp [miss] at bad

/-- Both profiles use the same prefix deletion. The two stale probes
are submitted serially. Rebinding known positions needs no new read here. -/
theorem shifted_block :
    let w := single [0,1,2,3]
    let t := desired [8,9]
    let cut := write (.bash ⟨.seq 0 4,[.erase 0 2]⟩)
    let rows := fun i => script ⟨.hashline,true⟩
      [.read [⟨0,.tags [2,3]⟩],cut,write (.edit (.row i 2 8)),write (.edit (.row (i+1) 3 9))]
    let block := script ⟨.claude,true⟩
      [.read [⟨0,.whole⟩],cut,write (.literal [2,3] [8,9] false)]
    receipts ((rows 2).run t w 4) = [[true],[false],[false]] ∧
    ¬ feasible t [w] 4 (rows 2) ∧ feasible t [w] 4 (rows 0) ∧
    feasible t [w] 3 block := by decide +kernel

/-- F06. An equal-length change creates a duplicate. The same row address
works. Literal replacement needs a unique block, and a first-match patch
can report success while modifying the wrong occurrence. -/
theorem duplicate :
    let w := single [1,2,3]
    let t := desired [2,8,3]
    let literal := fun old new => script ⟨.claude,false⟩
      [write (.literal [1] [2] false),write (.literal old new false)]
    let bare := literal [2] [8]
    let row := script ⟨.hashline,false⟩
      [write (.edit (.row 0 1 2)),write (.edit (.row 1 2 8))]
    let patch := fun ctx => script ⟨.codex,false⟩
      [write (.edit (.codex [⟨[],1,2⟩])),write (.edit (.codex [⟨ctx,2,8⟩]))]
    receipts (bare.run t w 2) = [[true],[false]] ∧ ¬ feasible t [w] 2 bare ∧
    feasible t [w] 2 (literal [2,3] [8,3]) ∧ feasible t [w] 2 row ∧
    receipts ((patch []).run t w 2) = [[true],[true]] ∧
    ((patch []).run t w 2).final 0 = ⟨2,some [8,2,3]⟩ ∧
    ¬ feasible t [w] 2 (patch []) ∧ feasible t [w] 2 (patch [2]) := by decide +kernel

/-- F07. A required intermediate document and a required observation of
that document are different contracts, even with a predictable new tag. -/
theorem repeat_site :
    let w := single [1]
    let q : Query := ⟨0,.tags [0]⟩
    let t := {desired [3] with milestones := [.state [.body 0 (some [2])]]}
    let observed := {t with milestones := [.read q ⟨1,.tags [(0,some 2)]⟩]}
    let plan := script ⟨.hashline,false⟩
    let a := write (.edit (.row 0 1 2))
    let b := write (.edit (.row 0 2 3))
    let reuse := plan [a,b]
    feasible t [w] 2 reuse ∧ ¬ feasible observed [w] 2 reuse ∧
    feasible observed [w] 3 (plan [a,.read [q],b]) ∧
    ¬ feasible t [w] 1 (plan [write (.edit (.row 0 1 3))]) := by decide +kernel

/-- F09. The task targets the first surviving 2. Stale coordinates can
still match the ideal tag on a different row. A one-row read at the old
position sees the same value. A revision guard catches the shift. -/
theorem silent_target :
    let w := single [1,2,2,3]
    let t := desired [8,2,3]
    let cut := write (.bash ⟨.literal [1,2,2,3],[.erase 0 1]⟩)
    let q : Query := ⟨0,.window 1 1⟩
    let stale := one 0 (.edit (.row 1 2 8))
    let plan := fun j => script ⟨.hashline,true⟩ [.read [q],cut,.read [q],.submit [j]]
    let wrong := plan stale
    (q.observe w.initial).result = (q.observe (cut.effect w.initial)).result ∧
    receipts (wrong.run t w 4) = [[true],[true]] ∧
    (wrong.run t w 4).final 0 = ⟨2,some [2,8,3]⟩ ∧ ¬ feasible t [w] 4 wrong ∧
    receipts ((plan {stale with guards := [(0,0)]}).run t w 4) = [[true],[false]] ∧
    feasible t [w] 4 (plan (one 0 (.edit (.row 0 2 8)))) := by decide +kernel

/-- F10. Moving to a free destination publishes a copy and a tombstone
together. If even an empty destination exists, the source is retained. -/
theorem move :
    let empty := single [5]
    let occupied : World := {initial := fun i => ⟨0,if i = 0 then some [5] else some []⟩}
    let t : Task := {
      readable := [0,1], writable := [0,1]
      goals := [.body 0 none,.body 1 (some [5]),.version 0 1,.version 1 1]}
    let m := script ⟨.off,false⟩ [.submit [⟨[],[⟨0,.remove⟩,⟨1,.copy 0⟩]⟩]]
    feasible t [empty] 1 m ∧ ¬ feasible t [occupied] 1 m ∧
    receipts (m.run t occupied 1) = [[false]] ∧
    (m.run t occupied 1).final 0 = ⟨0,some [5]⟩ ∧
    (m.run t occupied 1).final 1 = ⟨0,some []⟩ := by decide +kernel

end H32.FileChange.Scenarios
