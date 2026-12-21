import AgentKernel.MQ

/-! Compatibility exports. The definitions and proofs live in AgentKernel. -/
namespace H07.MQ

export AgentKernel.MQ (Kind Body Row Cell empty Op Result step persists committed_from committed
  retry existing pending_conflict already_handed_off history_conflict stale suppressed
  already_present receive_conflict cancel_user cancel_terminal rollback_unchanged
  insert_commit_replay stamp_reuse)

namespace Kind
export AgentKernel.MQ.Kind (terminal userPrompt other)
end Kind

namespace Body
export AgentKernel.MQ.Body (mk thread payload metadata kind)
end Body

namespace Row
export AgentKernel.MQ.Row (mk body stamp)
end Row

namespace Cell
export AgentKernel.MQ.Cell (mk pending history)
end Cell

namespace Op
export AgentKernel.MQ.Op (enqueue receive cancel external rollback)
end Op

namespace Result
export AgentKernel.MQ.Result (inserted existing alreadyHandedOff conflict committed alreadyPresent
  suppressed missing cancelled notFound forbidden written unchanged rolledBack)
end Result

end H07.MQ
