use super::*;
use serde_json::json;

fn config() -> GoogleConfig {
    GoogleConfig {
        base_url: "http://localhost:1/v1beta".into(),
        api_key: Some("fixture".into()),
        headers: Default::default(),
        provider: "google".into(),
        model: "gemini-3-flash-preview".into(),
        display_name: None,
        context_window: 128_000,
        max_tokens: 8192,
        idle_timeout: std::time::Duration::from_secs(1),
        thinking: Default::default(),
        stream: true,
    }
}

#[test]
fn prompt_feedback_without_a_finish_reason_is_a_provider_error() {
    let mut reply = Reply::new(&config());
    let chunk = json!({"promptFeedback":{
        "blockReason":"SAFETY", "blockReasonMessage":"blocked",
        "safetyRatings":[{"category":"HARM_CATEGORY_DANGEROUS_CONTENT", "probability":"HIGH"}]
    }});
    reply.push_chunk(&chunk, &mut |_| {}).unwrap();
    let error = reply.finish().unwrap_err();
    assert!(matches!(error, ModelError::Api(message)
        if message == "Google prompt blocked: SAFETY. blocked. Safety rating: HARM_CATEGORY_DANGEROUS_CONTENT (HIGH)"));
}

#[test]
fn stream_without_finish_reason_reports_received_chunk_count() {
    let mut reply = Reply::new(&config());
    for _ in 0..2 {
        let chunk = json!({"candidates":[]});
        reply.push_chunk(&chunk, &mut |_| {}).unwrap();
    }
    assert!(matches!(reply.finish(), Err(ModelError::Response(message))
        if message == "Google stream ended without a finish reason after receiving 2 chunks"));
}

#[test]
fn unsupported_finish_reasons_fail_with_the_provider_value() {
    assert!(
        matches!(map_stop_reason("FUTURE_REASON"), Err(ModelError::Response(message))
        if message == "Unhandled stop reason: FUTURE_REASON")
    );
}
