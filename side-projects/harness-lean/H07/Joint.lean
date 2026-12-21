import AgentKernel.Joint
import H07.Control
import H07.Dispatch
import H07.Delivery

/-! Compatibility exports. The definitions and proofs live in AgentKernel. -/
namespace H07.Joint

export AgentKernel.Joint (Answer Packet bind Row record Exit Session Trace Checked composed
  no_erase end_to_end can_act stopped_cleanup)

namespace Answer
export AgentKernel.Joint.Answer (mk batch attempt snapshot projected)
end Answer

namespace Packet
export AgentKernel.Joint.Packet (mk batch receipt)
end Packet

namespace Exit
export AgentKernel.Joint.Exit (cancelled error settlementDue unhandledError cleanup)
end Exit

namespace Session
export AgentKernel.Joint.Session (mk owner store mailbox visible current)
end Session

namespace Trace
export AgentKernel.Joint.Trace (start advance transaction full answer applied interrupted)
end Trace

end H07.Joint
