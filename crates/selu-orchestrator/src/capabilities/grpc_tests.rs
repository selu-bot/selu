use super::grpc::CapabilityGrpcClient;

#[test]
fn legacy_error_result_is_not_treated_as_success() {
    let result = CapabilityGrpcClient::validate_result_json(
        "pim",
        "send_email",
        r#"{"error":"SMTP authentication failed with secret material"}"#.to_string(),
    )
    .expect_err("legacy error payload must fail");

    let message = result.to_string();
    assert!(message.contains("reported an error"));
    assert!(!message.contains("secret material"));
    assert!(!format!("{result:#}").contains("secret material"));
    assert!(!format!("{result:?}").contains("secret material"));
    assert!(!format!("{result:#?}").contains("secret material"));
    // What the tool wrote travels beside the error, for the model alone.
    let said = super::failure::said_of(&result).expect("what the tool said");
    assert_eq!(
        said.error,
        "SMTP authentication failed with secret material"
    );
    assert_eq!(said.data, None);
}

#[test]
fn what_else_a_failed_result_holds_is_kept_beside_its_error() {
    let failed = CapabilityGrpcClient::validate_result_json(
        "reader",
        "run_script",
        r#"{"error":"return not in function","snapshot":"<the page>","url":"https://example.org/a"}"#
            .to_string(),
    )
    .expect_err("an error result fails the call");
    assert_eq!(
        failed.to_string(),
        "Capability 'reader' tool 'run_script' reported an error"
    );
    let said = super::failure::said_of(&failed).expect("what the tool said");
    assert_eq!(said.error, "return not in function");
    let data: serde_json::Value =
        serde_json::from_str(said.data.as_deref().expect("the rest")).unwrap();
    assert_eq!(
        data,
        serde_json::json!({"snapshot": "<the page>", "url": "https://example.org/a"})
    );

    // An error that is not text is given as it was written.
    let failed = CapabilityGrpcClient::validate_result_json(
        "reader",
        "open",
        r#"{"error":{"code":"timeout","after_ms":30000}}"#.to_string(),
    )
    .expect_err("an error result fails the call");
    let said = super::failure::said_of(&failed).expect("what the tool said");
    let error: serde_json::Value = serde_json::from_str(&said.error).unwrap();
    assert_eq!(
        error,
        serde_json::json!({"code": "timeout", "after_ms": 30000})
    );
}

#[test]
fn successful_and_empty_error_results_are_preserved() {
    for payload in [
        r#"{"ok":true,"message_id":"example"}"#,
        r#"{"error":null,"messages":[]}"#,
        r#"{"error":"","messages":[]}"#,
    ] {
        let result =
            CapabilityGrpcClient::validate_result_json("pim", "search_emails", payload.to_string())
                .expect("non-error payload should succeed");
        assert_eq!(result, payload);
    }
}
