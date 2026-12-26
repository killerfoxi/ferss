//! End-to-end binary tests for the `ferss` CLI.

use std::io::Write;
use std::process::{Command, Stdio};

use ferss_web::{PasswordHash, verify_password};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;
use tokio::sync::watch;

struct MockFeedServer {
    feed_url: String,
    shutdown: watch::Sender<bool>,
}

impl MockFeedServer {
    async fn start(xml: &'static str) -> Self {
        let Ok(listener) = TcpListener::bind("127.0.0.1:0").await else {
            panic!("failed to bind mock feed server");
        };
        let Ok(addr) = listener.local_addr() else {
            panic!("failed to read mock feed server address");
        };
        let (tx, mut rx) = watch::channel(false);

        tokio::spawn(async move {
            loop {
                tokio::select! {
                    _ = rx.changed() => break,
                    accepted = listener.accept() => {
                        let Ok((mut socket, _)) = accepted else { break };
                        tokio::spawn(async move {
                            let mut buf = [0u8; 2048];
                            let Ok(n) = socket.read(&mut buf).await else { return };
                            if n == 0 { return; }
                            let resp = format!(
                                "HTTP/1.1 200 OK\r\nContent-Type: application/atom+xml\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{xml}",
                                xml.len()
                            );
                            let _ = socket.write_all(resp.as_bytes()).await;
                        });
                    }
                }
            }
        });

        Self {
            feed_url: format!("http://{addr}/feed.xml"),
            shutdown: tx,
        }
    }
}

impl Drop for MockFeedServer {
    fn drop(&mut self) {
        let _ = self.shutdown.send(true);
    }
}

const SAMPLE_ATOM: &str = r#"<?xml version="1.0" encoding="utf-8"?>
<feed xmlns="http://www.w3.org/2005/Atom">
  <title>Rust Dispatch</title>
  <id>urn:uuid:rust-dispatch</id>
  <updated>2026-01-01T12:00:00Z</updated>
  <entry>
    <title>Fearless Turso Storage</title>
    <id>urn:uuid:entry-1</id>
    <link href="https://example.org/turso-storage"/>
    <updated>2026-01-01T12:00:00Z</updated>
    <summary>Embedded pure-Rust databases power fast keyword search with Tantivy.</summary>
  </entry>
</feed>"#;

#[test]
fn hash_password_subcommand_outputs_verifiable_argon2id_hash() {
    let Ok(mut child) = Command::new(env!("CARGO_BIN_EXE_ferss"))
        .arg("hash-password")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
    else {
        panic!("failed to spawn ferss hash-password");
    };

    if let Some(mut stdin) = child.stdin.take()
        && let Err(err) = writeln!(stdin, "my-lan-passphrase")
    {
        panic!("failed to write password to stdin: {err}");
    }

    let Ok(output) = child.wait_with_output() else {
        panic!("failed to wait for ferss hash-password");
    };
    assert!(
        output.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );

    let hash_str = String::from_utf8_lossy(&output.stdout).trim().to_owned();
    assert!(hash_str.starts_with("$argon2id$"), "got: {hash_str}");
    let Ok(parsed) = hash_str.parse::<PasswordHash>() else {
        panic!("hash should parse as PasswordHash");
    };
    assert!(verify_password("my-lan-passphrase", &parsed));
    assert!(!verify_password("wrong", &parsed));
}

#[tokio::test]
async fn cli_add_refresh_and_search_end_to_end() {
    let server = MockFeedServer::start(SAMPLE_ATOM).await;
    let Ok(tmp) = tempfile::tempdir() else {
        panic!("tempdir should create");
    };
    let data_dir = tmp.path().to_path_buf();
    let feed_url = server.feed_url.clone();

    let data_dir_add = data_dir.clone();
    let feed_url_add = feed_url.clone();
    let add_out = tokio::task::spawn_blocking(move || {
        Command::new(env!("CARGO_BIN_EXE_ferss"))
            .args(["add", &feed_url_add, "--folder", "Rust", "--data-dir"])
            .arg(&data_dir_add)
            .output()
    })
    .await;
    let Ok(Ok(add_out)) = add_out else {
        panic!("ferss add failed to run");
    };
    assert!(
        add_out.status.success(),
        "add stderr: {}",
        String::from_utf8_lossy(&add_out.stderr)
    );
    let add_stdout = String::from_utf8_lossy(&add_out.stdout);
    assert!(add_stdout.contains("Rust Dispatch"), "got: {add_stdout}");
    assert!(add_stdout.contains("Entries added: 1"), "got: {add_stdout}");

    let data_dir_refresh = data_dir.clone();
    let refresh_out = tokio::task::spawn_blocking(move || {
        Command::new(env!("CARGO_BIN_EXE_ferss"))
            .args(["refresh", "--data-dir"])
            .arg(&data_dir_refresh)
            .output()
    })
    .await;
    let Ok(Ok(refresh_out)) = refresh_out else {
        panic!("ferss refresh failed to run");
    };
    assert!(
        refresh_out.status.success(),
        "refresh stderr: {}",
        String::from_utf8_lossy(&refresh_out.stderr)
    );
    let refresh_stdout = String::from_utf8_lossy(&refresh_out.stdout);
    assert!(
        refresh_stdout.contains("Rust Dispatch"),
        "got: {refresh_stdout}"
    );

    let data_dir_search = data_dir.clone();
    let search_out = tokio::task::spawn_blocking(move || {
        Command::new(env!("CARGO_BIN_EXE_ferss"))
            .args(["search", "Tantivy", "--unread", "--data-dir"])
            .arg(&data_dir_search)
            .output()
    })
    .await;
    let Ok(Ok(search_out)) = search_out else {
        panic!("ferss search failed to run");
    };
    assert!(
        search_out.status.success(),
        "search stderr: {}",
        String::from_utf8_lossy(&search_out.stderr)
    );
    let search_stdout = String::from_utf8_lossy(&search_out.stdout);
    assert!(
        search_stdout.contains("Fearless Turso Storage"),
        "got: {search_stdout}"
    );
    assert!(search_stdout.contains("[unread]"), "got: {search_stdout}");
    assert!(
        search_stdout.contains("https://example.org/turso-storage"),
        "got: {search_stdout}"
    );
}
