//! Agent 公共路径与 prelude 必须继续导出同一组契约类型和转换函数。

use peri_acp_types::event_v2::AttemptErrorReason;
use peri_acp_types::event_v2::Event;
use peri_acp_types::event_v2::EventBus;
use peri_acp_types::event_v2::EventBusConfig;
use peri_acp_types::event_v2::EventHandles;
use peri_acp_types::event_v2::ObserveEvent;
use peri_acp_types::event_v2::RenderEvent;
use peri_acp_types::event_v2::StateEvent;
use std::any::TypeId;

fn assert_same_type<T: 'static, U: 'static>() {
    assert_eq!(TypeId::of::<T>(), TypeId::of::<U>());
}

#[test]
fn test_events_v2_public_paths_keep_contract_type_identity() {
    use peri_acp_types::event_v2 as contract;
    assert_same_type::<Event, contract::Event>();
    assert_same_type::<RenderEvent, contract::RenderEvent>();
    assert_same_type::<StateEvent, contract::StateEvent>();
    assert_same_type::<ObserveEvent, contract::ObserveEvent>();
    assert_same_type::<AttemptErrorReason, contract::AttemptErrorReason>();
    assert_same_type::<EventBus, contract::EventBus>();
    assert_same_type::<EventBusConfig, contract::EventBusConfig>();
    assert_same_type::<EventHandles, contract::EventHandles>();
    assert_same_type::<crate::prelude::Event, contract::Event>();
    assert_same_type::<crate::prelude::RenderEvent, contract::RenderEvent>();
    assert_same_type::<crate::prelude::StateEvent, contract::StateEvent>();
    assert_same_type::<crate::prelude::ObserveEvent, contract::ObserveEvent>();
    assert_same_type::<crate::prelude::AttemptErrorReason, contract::AttemptErrorReason>();
    assert_same_type::<crate::prelude::EventBus, contract::EventBus>();
    assert_same_type::<crate::prelude::EventBusConfig, contract::EventBusConfig>();
    assert_same_type::<crate::prelude::EventHandles, contract::EventHandles>();
    let _: fn(contract::RenderEvent) -> Option<peri_acp_types::event::ExecutorEvent> =
        peri_acp_types::event_v2::render_event_to_executor;
    let _: fn(contract::StateEvent) -> Option<peri_acp_types::event::ExecutorEvent> =
        peri_acp_types::event_v2::state_event_to_executor;
    let _: fn(contract::ObserveEvent) -> Option<peri_acp_types::event::ExecutorEvent> =
        peri_acp_types::event_v2::observe_event_to_executor;
}
