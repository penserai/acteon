use acteon_client::{ActeonClient, ListQuotasResponse, QuotaQuery};
use serde_json::Value;
use std::{
    io::{Read, Write},
    net::TcpListener,
};

#[tokio::test]
async fn empty_quota_page_continues_with_opaque_cursor() {
    let fixture: Value = serde_json::from_str(include_str!(
        "../../../clients/contract-fixtures/quota-pagination.json"
    ))
    .unwrap();
    let wire = fixture.clone();
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let address = listener.local_addr().unwrap();
    let server = std::thread::spawn(move || {
        for key in ["empty_page", "page"] {
            let (mut socket, _) = listener.accept().unwrap();
            socket
                .set_read_timeout(Some(std::time::Duration::from_secs(5)))
                .unwrap();
            let mut bytes = Vec::new();
            loop {
                let mut chunk = [0; 4096];
                let n = socket.read(&mut chunk).unwrap();
                assert_ne!(n, 0);
                bytes.extend_from_slice(&chunk[..n]);
                if bytes.windows(4).any(|w| w == b"\r\n\r\n") {
                    break;
                }
            }
            let request = String::from_utf8(bytes).unwrap();
            assert!(request.contains("authorization: Bearer test-key\r\n"));
            let mut expected = reqwest::Url::parse("http://localhost/v1/quotas").unwrap();
            expected
                .query_pairs_mut()
                .append_pair("provider", "email")
                .append_pair("principal", "alice")
                .append_pair("limit", "7")
                .append_pair("offset", "3");
            if key == "page" {
                expected.query_pairs_mut().append_pair(
                    "cursor",
                    wire["empty_page"]["next_cursor"].as_str().unwrap(),
                );
            }
            assert!(
                request.starts_with(&format!(
                    "GET /v1/quotas?{} HTTP/1.1\r\n",
                    expected.query().unwrap()
                )),
                "{request}"
            );
            let body = wire[key].to_string();
            write!(socket, "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len()).unwrap();
        }
    });
    let client = ActeonClient::builder(format!("http://{address}"))
        .api_key("test-key")
        .build()
        .unwrap();
    let mut query = QuotaQuery {
        provider: Some("email".into()),
        principal: Some("alice".into()),
        limit: Some(7),
        offset: Some(3),
        cursor: None,
    };
    let first = client.list_quotas_page(&query).await.unwrap();
    assert!(first.quotas.is_empty() && first.index_migration);
    assert_eq!(first.examined, 3);
    assert_eq!(first.count, 0);
    query.cursor = first.next_cursor;
    let last = client.list_quotas_page(&query).await.unwrap();
    assert!(last.next_cursor.is_none() && !last.index_migration);
    assert_eq!(
        serde_json::to_value(last).unwrap()["quotas"][0]["id"],
        "quota-a"
    );
    server.join().unwrap();
    let legacy: ListQuotasResponse =
        serde_json::from_value(serde_json::json!({"quotas":[],"count":0})).unwrap();
    assert!(legacy.next_cursor.is_none());
}
