use xpanel_state::{types::SecFloodPolicy, validate::validate_sec_flood_policy};

#[test]
fn the_preview_and_compiler_preserve_explicit_traffic_limits() {
    let mut policy: SecFloodPolicy = serde_json::from_str(
        r#"{"enabled":true,"networkReviewed":true,"adaptive":true,"newConnectionsPerSecond":123,"webRequestBurst":0}"#,
    )
    .unwrap();
    let effective = validate_sec_flood_policy(&policy).unwrap().effective();
    assert_eq!(effective.new_connections_per_second, Some(123));
    assert_eq!(effective.web_request_burst, Some(0));
    assert_eq!(effective.udp_packets_per_second, Some(120));
    assert_eq!(effective.effective(), effective);
    policy.enabled = false;
    assert_eq!(policy.effective(), SecFloodPolicy::default());
}

#[test]
fn malformed_traffic_limits_cannot_be_applied() {
    for value in [
        r#"{"enabled": true}"#,
        r#"{"enabled": true, "adaptive":true, "udpPacketsPerSecond":0}"#,
        r#"{"enabled": true, "pingPerSecond":100001}"#,
        r#"{"enabled": true, "webRequestBurst":2}"#,
        r#"{"enabled": true, "newConnectionsBurst":1}"#,
        r#"{"enabled": true, "adaptive":true, "newConnectionsBurst":100001}"#,
    ] {
        let policy = serde_json::from_str(value).unwrap();
        assert!(validate_sec_flood_policy(&policy).is_err());
    }
    assert!(
        serde_json::from_str::<SecFloodPolicy>(r#"{"enabled":true,"customRule":"anything"}"#)
            .is_err()
    );
}

#[test]
fn stored_limits_require_a_review_before_the_first_network_apply() {
    use xpanel_state::validate::validate_stored_flood_policy;
    let mut saved: SecFloodPolicy = serde_json::from_str(
        r#"{"enabled":true,"pingPerSecond":50,"newConnectionsPerSecond":220}"#,
    )
    .unwrap();
    assert_eq!(validate_stored_flood_policy(&saved).unwrap(), saved);
    assert_eq!(saved.effective(), SecFloodPolicy::default());
    saved.web_connections_per_address = Some(81);
    assert_eq!(saved.effective().web_connections_per_address, Some(81));
    assert_eq!(saved.effective().ping_per_second, None);
    saved.network_reviewed = true;
    assert_eq!(saved.effective().new_connections_per_second, Some(220));
    saved.ping_per_second = Some(0);
    assert!(validate_stored_flood_policy(&saved).is_err());
    saved.network_reviewed = false;
    assert!(validate_stored_flood_policy(&saved).is_ok());
    assert!(validate_sec_flood_policy(&saved).is_err());
}
