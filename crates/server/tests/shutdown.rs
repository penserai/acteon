//! Exercise the binary's signal wiring with a live subscriber and real workers.
#![cfg(unix)]

use std::{
    path::PathBuf,
    process::{Child, Command, Stdio},
    time::Duration,
};

struct ServerProcess {
    child: Child,
    directory: PathBuf,
}

impl Drop for ServerProcess {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
        let _ = std::fs::remove_dir_all(&self.directory);
    }
}

#[tokio::test]
async fn sigterm_drains_live_sse_and_background_workers_over_http_and_https() {
    for tls in [false, true] {
        let port = std::net::TcpListener::bind("127.0.0.1:0")
            .unwrap()
            .local_addr()
            .unwrap()
            .port();
        let directory =
            std::env::temp_dir().join(format!("acteon-shutdown-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir(&directory).unwrap();
        let config_path = directory.join("server.toml");
        let mut config = format!(
            r#"
[server]
host = "127.0.0.1"
port = {port}
shutdown_timeout_seconds = 1
[state]
backend = "memory"
[background]
enabled = true
[[providers]]
name = "log"
type = "log"
"#
        );
        let mut client = reqwest::Client::builder().timeout(Duration::from_secs(3));
        if tls {
            let rcgen::CertifiedKey { cert, signing_key } =
                rcgen::generate_simple_self_signed(vec!["localhost".into()]).unwrap();
            let cert_path = directory.join("cert.pem");
            let key_path = directory.join("key.pem");
            std::fs::write(&cert_path, cert.pem()).unwrap();
            std::fs::write(&key_path, signing_key.serialize_pem()).unwrap();
            config.push_str(&format!("\n[tls]\nenabled = true\n[tls.server]\ncert_path = {cert_path:?}\nkey_path = {key_path:?}\n"));
            client = client.add_root_certificate(
                reqwest::Certificate::from_pem(cert.pem().as_bytes()).unwrap(),
            );
        }
        std::fs::write(&config_path, config).unwrap();
        let child = Command::new(env!("CARGO_BIN_EXE_acteon-server"))
            .arg("-c")
            .arg(&config_path)
            .env("RUST_LOG", "error")
            .stdout(Stdio::null())
            .stderr(Stdio::inherit())
            .spawn()
            .unwrap();
        let mut server = ServerProcess { child, directory };
        let client = client.build().unwrap();
        let scheme = if tls { "https" } else { "http" };
        let url = format!("{scheme}://localhost:{port}");
        tokio::time::timeout(Duration::from_secs(5), async {
            loop {
                assert!(
                    server.child.try_wait().unwrap().is_none(),
                    "server exited during startup"
                );
                if client.get(format!("{url}/health")).send().await.is_ok() {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .unwrap();
        let response = client.get(format!("{url}/v1/stream")).send().await.unwrap();
        assert!(response.status().is_success());
        let status = Command::new("kill")
            .arg("-TERM")
            .arg(server.child.id().to_string())
            .status()
            .unwrap();
        assert!(status.success());
        tokio::time::timeout(Duration::from_secs(2), async {
            loop {
                if let Some(status) = server.child.try_wait().unwrap() {
                    assert!(status.success(), "shutdown must exit normally: {status}");
                    break;
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .unwrap();
        // The live stream closes normally before the process exits.
        assert!(response.text().await.unwrap().is_empty());
    }
}
