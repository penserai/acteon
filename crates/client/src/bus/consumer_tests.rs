use super::consumer::*;
use super::*;

#[test]
fn approval_delivery_contract_preserves_blocking_and_uncertainty() {
    let fixture: serde_json::Value = serde_json::from_str(include_str!(
        "../../../../clients/contract-fixtures/bus-approvals.json"
    ))
    .unwrap();
    let legacy: BusApprovalView = serde_json::from_value(fixture["legacy"].clone()).unwrap();
    assert!(legacy.delivery_error.is_none());
    let blocked: BusApprovalView = serde_json::from_value(fixture["blocked"].clone()).unwrap();
    assert_eq!(
        blocked.delivery_error.as_deref(),
        fixture["blocked"]["delivery_error"].as_str()
    );
    let uncertain: BusApprovalDecisionResponse =
        serde_json::from_value(fixture["uncertain"].clone()).unwrap();
    assert_eq!(uncertain.approval.status, BusApprovalStatus::Approving);
    assert_eq!(
        uncertain.approval.decided_by.as_deref(),
        Some("original-operator")
    );
    assert!(uncertain.approval.produced_offset.is_none());
    assert_eq!(uncertain.receipt.unwrap().offset, 42);
}

#[test]
fn backoff_caps_at_max() {
    let cfg = ReconnectConfig {
        initial_backoff_ms: 100,
        max_backoff_ms: 5_000,
        max_attempts: None,
    };
    assert_eq!(backoff_for(0, &cfg), 100);
    assert_eq!(backoff_for(1, &cfg), 200);
    assert_eq!(backoff_for(2, &cfg), 400);
    // Past the cap.
    assert_eq!(backoff_for(20, &cfg), 5_000);
    // Saturating shift handles wild attempt counters cleanly.
    assert_eq!(backoff_for(64, &cfg), 5_000);
}

#[test]
fn parse_subscribe_message_event() {
    let frame = crate::stream::SseFrame {
        event: Some("bus.message".into()),
        id: Some("42".into()),
        data: r#"{"topic":"agents.demo.events","payload":{"k":"v"},"partition":0,"offset":42}"#
            .into(),
    };
    let item = parse_bus_subscribe_envelope(Ok(SseEnvelope::Frame(frame))).unwrap();
    match item {
        BusConsumeItem::Message(m) => {
            assert_eq!(m.topic, "agents.demo.events");
            assert_eq!(m.offset, Some(42));
        }
        other => panic!("unexpected item: {other:?}"),
    }
}

#[test]
fn parse_subscribe_error_event() {
    let frame = crate::stream::SseFrame {
        event: Some("bus.error".into()),
        id: None,
        data: r#"{"error":"broker disconnected"}"#.into(),
    };
    let item = parse_bus_subscribe_envelope(Ok(SseEnvelope::Frame(frame))).unwrap();
    match item {
        BusConsumeItem::Error { message } => assert_eq!(message, "broker disconnected"),
        other => panic!("unexpected item: {other:?}"),
    }
}

#[test]
fn parse_subscribe_keep_alive() {
    let item = parse_bus_subscribe_envelope(Ok(SseEnvelope::KeepAlive)).unwrap();
    assert!(matches!(item, BusConsumeItem::KeepAlive));
}

#[test]
fn parse_stream_chunk_and_end() {
    let chunk_frame = crate::stream::SseFrame {
        event: Some("bus.stream.chunk".into()),
        id: Some("0".into()),
        data: r#"{"stream_id":"s1","chunk_seq":3,"body":{"token":"hi"},"created_at":"2026-05-02T12:00:00Z"}"#
            .into(),
    };
    let end_frame = crate::stream::SseFrame {
        event: Some("bus.stream.end".into()),
        id: Some("1".into()),
        data: r#"{"stream_id":"s1","chunk_seq":4,"status":"complete","created_at":"2026-05-02T12:00:01Z"}"#
            .into(),
    };
    match parse_bus_stream_envelope(Ok(SseEnvelope::Frame(chunk_frame))).unwrap() {
        BusStreamItem::Chunk(c) => {
            assert_eq!(c.stream_id, "s1");
            assert_eq!(c.chunk_seq, 3);
        }
        other => panic!("unexpected item: {other:?}"),
    }
    match parse_bus_stream_envelope(Ok(SseEnvelope::Frame(end_frame))).unwrap() {
        BusStreamItem::End(e) => {
            assert_eq!(e.stream_id, "s1");
        }
        other => panic!("unexpected item: {other:?}"),
    }
}

#[test]
fn parse_stream_error_event_with_plain_data() {
    // Server emits `{"error": "..."}`, but if the JSON is malformed
    // for some reason we still want a useful message back.
    let frame = crate::stream::SseFrame {
        event: Some("bus.stream.error".into()),
        id: None,
        data: "broker disconnected".into(),
    };
    let item = parse_bus_stream_envelope(Ok(SseEnvelope::Frame(frame))).unwrap();
    match item {
        BusStreamItem::Error { message } => assert_eq!(message, "broker disconnected"),
        other => panic!("unexpected item: {other:?}"),
    }
}

#[test]
fn parse_stream_unknown_event_is_error() {
    let frame = crate::stream::SseFrame {
        event: Some("bogus".into()),
        id: None,
        data: "{}".into(),
    };
    let err = parse_bus_stream_envelope(Ok(SseEnvelope::Frame(frame))).unwrap_err();
    assert!(matches!(err, Error::Deserialization(_)));
}
