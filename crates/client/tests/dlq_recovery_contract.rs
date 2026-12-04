use acteon_client::*;
use serde_json::Value;
use std::{
    io::{Read, Write},
    net::TcpListener,
};

#[tokio::test]
async fn recovery_contract_covers_every_operation_and_preserves_uncertainty() {
    let fixture: Value = serde_json::from_str(include_str!(
        "../../../clients/contract-fixtures/dlq-recovery.json"
    ))
    .unwrap();
    let server_fixture = fixture.clone();
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let address = listener.local_addr().unwrap();
    let server = std::thread::spawn(move || {
        for (method, suffix, body_key, response_key) in [
            (
                "GET",
                "?cursor=opaque%3Anext%2Fpage&limit=7&include_resolved=true",
                "",
                "empty_page",
            ),
            ("GET", "/a%2Fb", "", "record"),
            ("POST", "/a%2Fb/claim", "claim_request", "claim"),
            ("POST", "/a%2Fb/replay", "token_request", "record"),
            (
                "POST",
                "/a%2Fb/acknowledge",
                "acknowledge_request",
                "record",
            ),
            ("POST", "/a%2Fb/discard", "discard_request", "record"),
            ("POST", "/a%2Fb/resolve", "resolve_request", "record"),
            ("POST", "/a%2Fb/replay", "token_request", "conflict"),
        ] {
            let (mut stream, _) = listener.accept().unwrap();
            stream
                .set_read_timeout(Some(std::time::Duration::from_secs(5)))
                .unwrap();
            let mut request = Vec::new();
            loop {
                let mut chunk = [0; 4096];
                let n = stream.read(&mut chunk).unwrap();
                assert_ne!(n, 0);
                request.extend_from_slice(&chunk[..n]);
                let text = String::from_utf8_lossy(&request);
                if let Some((head, body)) = text.split_once("\r\n\r\n") {
                    let length: usize = head
                        .lines()
                        .find_map(|line| line.strip_prefix("content-length: "))
                        .unwrap_or("0")
                        .parse()
                        .unwrap();
                    if body.len() == length {
                        break;
                    }
                }
            }
            let request = String::from_utf8(request).unwrap();
            let (head, body) = request.split_once("\r\n\r\n").unwrap();
            assert!(
                head.starts_with(&format!("{method} /v1/dlq/entries{suffix} HTTP/1.1")),
                "{head}"
            );
            assert!(head.contains("authorization: Bearer test-key"));
            if !body_key.is_empty() {
                assert_eq!(
                    serde_json::from_str::<Value>(body).unwrap(),
                    server_fixture[body_key]
                );
            }
            if suffix.ends_with("replay") {
                let header = head
                    .lines()
                    .find_map(|line| line.strip_prefix("x-acteon-execution-permits: "))
                    .unwrap();
                assert_eq!(
                    serde_json::from_str::<Value>(header).unwrap(),
                    server_fixture["permits"]
                );
            }
            let (status, body) = if response_key == "conflict" {
                ("409 Conflict", "{\"error\":\"uncertain\"}".into())
            } else {
                ("200 OK", server_fixture[response_key].to_string())
            };
            write!(stream, "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len()).unwrap();
        }
    });
    let client = ActeonClient::builder(format!("http://{address}"))
        .api_key("test-key")
        .build()
        .unwrap();
    let page = client
        .dlq_entries(&ListDlqParams {
            cursor: Some("opaque:next/page".into()),
            limit: 7,
            include_resolved: true,
        })
        .await
        .unwrap();
    assert!(page.entries.is_empty());
    assert_eq!(page.next_cursor.as_deref(), Some("opaque:next/page"));
    let record = client.dlq_entry("a/b").await.unwrap();
    assert_eq!(record.action.as_ref().unwrap().payload["value"], "original");
    assert!(
        record.replay_outcome.as_ref().unwrap()["body"]
            .get("Failed")
            .is_some()
    );
    let claim = client
        .dlq_claim(
            "a/b",
            &serde_json::from_value(fixture["claim_request"].clone()).unwrap(),
        )
        .await
        .unwrap();
    let permits: Vec<PermitReference> = serde_json::from_value(fixture["permits"].clone()).unwrap();
    client
        .dlq_replay("a/b", &claim.claim_token, Some(&permits))
        .await
        .unwrap();
    client
        .dlq_acknowledge(
            "a/b",
            &serde_json::from_value(fixture["acknowledge_request"].clone()).unwrap(),
        )
        .await
        .unwrap();
    client
        .dlq_discard(
            "a/b",
            &serde_json::from_value(fixture["discard_request"].clone()).unwrap(),
        )
        .await
        .unwrap();
    client
        .dlq_resolve(
            "a/b",
            &serde_json::from_value(fixture["resolve_request"].clone()).unwrap(),
        )
        .await
        .unwrap();
    assert!(matches!(
        client
            .dlq_replay("a/b", &claim.claim_token, Some(&permits))
            .await,
        Err(Error::Http { status: 409, .. })
    ));
    server.join().unwrap();
    let stats: DlqStatsResponse = serde_json::from_value(fixture["stats"].clone()).unwrap();
    assert!(stats.recoverable && !stats.count_is_exact);
}
