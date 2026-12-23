import AgentKernel.Dispatch

/-! Compatibility exports. The definitions and proofs live in AgentKernel. -/
namespace H07.Dispatch

export AgentKernel.Dispatch (Call Target Catalog Permit Batch Grant idGate idGate_iff check
  dispatch Authorized check_sound dispatch_iff batch_authorized ready_sublist ready_count
  duplicate_rejected Policy View pin visible_authorized Event requests collect publications_inert
  rebind_witness latest_lookup_false duplicate_witness append_preserves_readiness_false
  middleware_witness)

namespace Call
export AgentKernel.Dispatch.Call (mk id name args)
end Call

namespace Target
export AgentKernel.Dispatch.Target (mk source policyName)
end Target

namespace Batch
export AgentKernel.Dispatch.Batch (mk pinned calls permit)
end Batch

namespace Grant
export AgentKernel.Dispatch.Grant (mk raw target applied)
end Grant

namespace Authorized
export AgentKernel.Dispatch.Authorized (mk present valid_id bound allowed stable_id stable_name)
end Authorized

namespace View
export AgentKernel.Dispatch.View (mk resolve frozen derived visible)
end View

namespace Event
export AgentKernel.Dispatch.Event (publish request)
end Event

end H07.Dispatch
