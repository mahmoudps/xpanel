use xpanel_state::{types::SecFloodPolicy, validate::validate_sec_flood_policy};

#[test]
fn the_preview_and_compiler_preserve_explicit_traffic_limits() {
    let mut policy: SecFloodPolicy = serde_json::from_str(
        r#"{"enabled":true,"adaptive":true,"newConnectionsPerSecond":123,"webRequestBurst":0}"#,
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
