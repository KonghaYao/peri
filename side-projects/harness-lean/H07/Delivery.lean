import AgentKernel.Delivery
import H07.MQ
import H07.Mailbox

/-! Compatibility exports. The definitions and proofs live in AgentKernel. -/
namespace H07.Delivery

export AgentKernel.Delivery (Store empty Event next hist hist_bit fresh writes signal observe log
  commits erases insertion_cost one_step gated registration ledger accounting at_most_once
  cold_replay coldTotals cold_totals_bound)

namespace Event
export AgentKernel.Delivery.Event (tx erase capture act full block suspend resume)
end Event

end H07.Delivery
