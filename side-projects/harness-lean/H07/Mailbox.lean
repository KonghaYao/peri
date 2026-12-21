import AgentKernel.Mailbox

/-! Compatibility exports. The definitions and proofs live in AgentKernel. -/
namespace H07.Mailbox

export AgentKernel.Mailbox (Phase Entry State empty Receipt receipt Event confirms step
  confirmations valid_iff stale_rejects_all requires_projection fresh_commit admits admissions
  step_balance balance single_admission handoffs admissions_le_handoffs unique_handoff
  covered_absorbs retained_at_most_once Protected protect_step survives retry_and_replay
  retirement_requires_dedup)

namespace Phase
export AgentKernel.Mailbox.Phase (missing ready flight blocked suspended covered live)
end Phase

namespace Entry
export AgentKernel.Mailbox.Entry (mk phase raw)
end Entry

namespace Receipt
export AgentKernel.Mailbox.Receipt (mk attempt ids valid)
end Receipt

namespace Event
export AgentKernel.Mailbox.Event (receive capture act full block suspend resume)
end Event

end H07.Mailbox
