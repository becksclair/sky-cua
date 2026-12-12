use serde::{Serialize, de::DeserializeOwned};
use serde_json::{Value, json};
use sky_cua_platform::model::{
    APPSHOT_ARTIFACT_DEFAULT_LEASE_MS, ContentPersistence, ContentSource,
    PHONE_CONTENT_DEFAULT_CHUNK_BYTES, PHONE_CONTENT_DEFAULT_LEASE_MS,
    PHONE_CONTROL_MAX_JSON_BYTES, PHONE_CONTROL_PROTOCOL_V2, PHONE_ENROLLMENT_DEFAULT_TTL_MS,
    PHONE_SMS_QUERY_SCHEMA, PhoneDirectControlFrame, PhoneDirectRole, PhoneSmsQueryRequest,
    PhoneSmsQueryResponse, PhoneSmsRecord, PhoneSmsScan,
};

fn round_trip<T: DeserializeOwned + Serialize>(value: &Value) {
    let decoded: T = serde_json::from_value(value.clone()).expect("fixture decodes");
    assert_eq!(serde_json::to_value(decoded).unwrap(), *value);
}

#[test]
fn direct_protocol_matches_shared_limits_and_wire_names() {
    let spec: Value = serde_json::from_str(include_str!(
        "../../../docs/runtime/fixtures/phone-control-v2/protocol.json"
    ))
    .unwrap();
    assert_eq!(spec["protocol"], PHONE_CONTROL_PROTOCOL_V2);
    assert_eq!(
        spec["limits"],
        json!({
            "chunk_bytes": PHONE_CONTENT_DEFAULT_CHUNK_BYTES,
            "max_json_bytes": PHONE_CONTROL_MAX_JSON_BYTES,
            "temporary_phone_lease_ms": PHONE_CONTENT_DEFAULT_LEASE_MS,
            "appshot_artifact_lease_ms": APPSHOT_ARTIFACT_DEFAULT_LEASE_MS,
            "enrollment_ttl_ms": PHONE_ENROLLMENT_DEFAULT_TTL_MS
        })
    );
    round_trip::<Vec<PhoneDirectRole>>(&spec["roles"]);
    round_trip::<Vec<ContentSource>>(&spec["content_sources"]);
    round_trip::<Vec<ContentPersistence>>(&spec["content_persistence"]);
}

#[test]
fn request_frames_require_identity_and_preserve_unsigned_epochs() {
    let fixtures: Value = serde_json::from_str(include_str!(
        "../../../docs/runtime/fixtures/phone-control-v2/control_frames.json"
    ))
    .unwrap();
    let mut request: Value = serde_json::from_str(fixtures["valid"][0].as_str().unwrap()).unwrap();
    round_trip::<PhoneDirectControlFrame>(&request);
    request["link_epoch"] = json!(u64::MAX);
    round_trip::<PhoneDirectControlFrame>(&request);
    for field in [
        "device_id",
        "request_id",
        "link_epoch",
        "idempotent",
        "expires_at_ms",
    ] {
        let mut missing = request.clone();
        missing.as_object_mut().unwrap().remove(field).unwrap();
        assert!(
            serde_json::from_value::<PhoneDirectControlFrame>(missing).is_err(),
            "{field}"
        );
    }
    request["link_epoch"] = json!(u64::MAX.to_string());
    assert!(serde_json::from_value::<PhoneDirectControlFrame>(request).is_err());
}

#[test]
fn sms_page_preserves_nullable_provider_columns_and_scan_state() {
    let request: Value = serde_json::from_str(include_str!(
        "../../../docs/runtime/fixtures/phone-control-v2/sms-query-request.json"
    ))
    .unwrap();
    let response: Value = serde_json::from_str(include_str!(
        "../../../docs/runtime/fixtures/phone-control-v2/sms-query-response.json"
    ))
    .unwrap();
    assert_eq!(request["schema"], PHONE_SMS_QUERY_SCHEMA);
    assert_eq!(response["schema"], PHONE_SMS_QUERY_SCHEMA);
    let query: PhoneSmsQueryRequest = serde_json::from_value(request.clone()).unwrap();
    assert_eq!(query.profile, response["profile"]);
    let mut implicit = request;
    implicit.as_object_mut().unwrap().remove("profile");
    assert!(serde_json::from_value::<PhoneSmsQueryRequest>(implicit).is_err());
    let page = &response["page"];
    assert!(!page["messages"].as_array().unwrap().is_empty());
    round_trip::<Vec<PhoneSmsRecord>>(&page["messages"]);
    round_trip::<PhoneSmsScan>(&page["scan"]);
}

#[test]
fn sms_permission_error_never_returns_a_partial_page() {
    let fixture: Value = serde_json::from_str(include_str!(
        "../../../docs/runtime/fixtures/phone-control-v2/sms-query-error.json"
    ))
    .unwrap();
    assert_eq!(fixture["ok"], false);
    assert_eq!(fixture["error"]["retryable"], false);
    assert!(fixture.get("page").is_none());
    let response: PhoneSmsQueryResponse = serde_json::from_value(fixture).unwrap();
    assert_eq!(response.schema, PHONE_SMS_QUERY_SCHEMA);
    assert_eq!(response.error.unwrap().code, "SMS_PERMISSION_NOT_GRANTED");
    assert!(response.messages.is_empty());
    assert!(response.next_cursor.is_none());
    assert!(response.scan.is_none());
}
