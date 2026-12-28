use super::oauth_delivery;
use super::oauth_delivery::OAuthDeliveryPolicy;

#[test]
fn test_oauth_delivery_policy_keeps_safe_and_extension_caps_independent() {
    let safe_only = peri_acp_types::PeriCaps {
        oauth: true,
        ..Default::default()
    };
    assert_eq!(
        oauth_delivery::oauth_delivery_policy(&safe_only),
        OAuthDeliveryPolicy {
            safe: true,
            extension: false
        }
    );
    let extension_only = peri_acp_types::PeriCaps {
        event_schema: Some(2),
        agent_event: true,
        ..Default::default()
    };
    assert_eq!(
        oauth_delivery::oauth_delivery_policy(&extension_only),
        OAuthDeliveryPolicy {
            safe: false,
            extension: true
        }
    );
}
