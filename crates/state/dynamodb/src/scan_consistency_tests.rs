use super::*;
use aws_sdk_dynamodb::config::{Credentials, Region};
use tokio::io::{AsyncReadExt, AsyncWriteExt};

async fn request_body(stream: &mut tokio::net::TcpStream) -> serde_json::Value {
    let mut bytes = Vec::new();
    loop {
        let mut chunk = [0; 4096];
        let count = stream.read(&mut chunk).await.unwrap();
        assert!(count > 0, "request ended before its body");
        bytes.extend_from_slice(&chunk[..count]);
        assert!(bytes.len() < 65_536, "unexpected oversized test request");
        if let Some(end) = bytes.windows(4).position(|window| window == b"\r\n\r\n") {
            let headers = std::str::from_utf8(&bytes[..end]).unwrap();
            let length: usize = headers
                .lines()
                .find_map(|line| {
                    let (name, value) = line.split_once(':')?;
                    name.eq_ignore_ascii_case("content-length")
                        .then(|| value.trim().parse().unwrap())
                })
                .expect("SDK sends a JSON content length");
            if bytes.len() >= end + 4 + length {
                return serde_json::from_slice(&bytes[end + 4..end + 4 + length]).unwrap();
            }
        }
    }
}

#[tokio::test]
async fn every_canonical_scan_requests_strong_consistency() {
    // DynamoDB Local cannot reliably reproduce eventual-read lag. Inspect the
    // real SDK requests: a strong revision read cannot fence a stale scan.
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let requests = tokio::spawn(async move {
        let mut bodies = vec![];
        for _ in 0..6 {
            let (mut stream, _) = listener.accept().await.unwrap();
            bodies.push(request_body(&mut stream).await);
            let body = r#"{"Items":[],"Count":0,"ScannedCount":0}"#;
            let response = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/x-amz-json-1.0\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
            stream.write_all(response.as_bytes()).await.unwrap();
            stream.shutdown().await.unwrap();
        }
        bodies
    });
    let config = aws_sdk_dynamodb::config::Builder::new()
        .behavior_version_latest()
        .region(Region::new("us-east-1"))
        .credentials_provider(Credentials::new("test", "test", None, None, "scan-test"))
        .endpoint_url(format!("http://{address}"))
        .build();
    let store = DynamoStateStore {
        client: Client::from_conf(config),
        table_name: "test".into(),
        prefix: "test".into(),
    };
    tokio::time::timeout(Duration::from_secs(10), async {
        store
            .scan_keys("ns", "tenant", KeyKind::Template, None)
            .await
            .unwrap();
        store
            .scan_keys_page("ns", "tenant", KeyKind::Template, None, None, 5)
            .await
            .unwrap();
        store
            .scan_keys_page_bounded("ns", "tenant", KeyKind::Template, None, None, 5)
            .await
            .unwrap();
        store.scan_keys_by_kind(KeyKind::Template).await.unwrap();
        store
            .scan_keys_by_kind_page(KeyKind::Template, None, 5)
            .await
            .unwrap();
        store
            .scan_keys_by_kind_page_bounded(KeyKind::Template, None, 5)
            .await
            .unwrap();
        for body in requests.await.unwrap() {
            assert_eq!(
                body["ConsistentRead"], true,
                "revision-fenced scans need strong reads: {body}"
            );
        }
    })
    .await
    .expect("all six SDK requests finish");
}
