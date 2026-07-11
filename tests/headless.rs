//! Integration tests: run the real `req send` binary against a local axum
//! server. No network dependency.

use std::io::Write;
use std::net::SocketAddr;
use std::process::Command;

use axum::Router;
use axum::extract::Json;
use axum::http::HeaderMap;
use axum::routing::{get, post};

async fn start_server() -> SocketAddr {
    let app = Router::new()
        .route(
            "/json",
            get(|| async { Json(serde_json::json!({"ok": true, "n": 42})) }),
        )
        .route(
            "/echo",
            post(|headers: HeaderMap, body: String| async move {
                Json(serde_json::json!({
                    "body": body,
                    "content_type": headers
                        .get("content-type")
                        .and_then(|v| v.to_str().ok())
                        .unwrap_or(""),
                }))
            }),
        )
        .route(
            "/teapot",
            get(|| async { (axum::http::StatusCode::IM_A_TEAPOT, "short and stout") }),
        );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        axum::serve(listener, app).await.unwrap();
    });
    addr
}

/// Block on a future from sync test code.
fn rt() -> tokio::runtime::Runtime {
    tokio::runtime::Builder::new_multi_thread()
        .worker_threads(1)
        .enable_all()
        .build()
        .unwrap()
}

fn write_http(dir: &std::path::Path, name: &str, content: &str) -> std::path::PathBuf {
    let path = dir.join(name);
    let mut f = std::fs::File::create(&path).unwrap();
    f.write_all(content.as_bytes()).unwrap();
    path
}

fn req_send(args: &[&str]) -> std::process::Output {
    Command::new(env!("CARGO_BIN_EXE_req"))
        .arg("send")
        .args(args)
        .output()
        .unwrap()
}

#[test]
fn send_first_request_prints_body() {
    let runtime = rt();
    let addr = runtime.block_on(start_server());
    let dir = std::env::temp_dir().join(format!("req-it-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();

    let file = write_http(&dir, "a.http", &format!("GET http://{addr}/json\n"));
    let out = req_send(&[file.to_str().unwrap()]);
    assert!(out.status.success());
    let body: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(body["ok"], true);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(stderr.contains("200 OK"), "{stderr}");
}

#[test]
fn send_by_name_with_env_and_body() {
    let runtime = rt();
    let addr = runtime.block_on(start_server());
    let dir = std::env::temp_dir().join(format!("req-it-env-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(
        dir.join("http-client.env.json"),
        format!(r#"{{ "local": {{ "base": "http://{addr}" }} }}"#),
    )
    .unwrap();

    let file = write_http(
        &dir,
        "b.http",
        "### first\nGET {{base}}/json\n\n### post it\n# @name postit\nPOST {{base}}/echo\nContent-Type: application/json\n\n{\"k\": \"v\"}\n",
    );
    let out = req_send(&["--name", "postit", "--env", "local", file.to_str().unwrap()]);
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let body: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(body["body"], "{\"k\": \"v\"}");
    assert_eq!(body["content_type"], "application/json");
}

#[test]
fn send_include_prints_headers_and_fail_sets_exit_code() {
    let runtime = rt();
    let addr = runtime.block_on(start_server());
    let dir = std::env::temp_dir().join(format!("req-it-fail-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();

    let file = write_http(&dir, "c.http", &format!("GET http://{addr}/teapot\n"));
    let out = req_send(&["--include", "--fail", file.to_str().unwrap()]);
    assert_eq!(out.status.code(), Some(22));
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(stdout.contains("418"), "{stdout}");
    assert!(stdout.to_lowercase().contains("content-type"), "{stdout}");
    assert!(stdout.contains("short and stout"), "{stdout}");
}

#[test]
fn send_var_overrides_file_and_env_vars() {
    let runtime = rt();
    let addr = runtime.block_on(start_server());
    let dir = std::env::temp_dir().join(format!("req-it-var-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(
        dir.join("http-client.env.json"),
        r#"{ "local": { "who": "from-env" } }"#,
    )
    .unwrap();

    let file = write_http(
        &dir,
        "e.http",
        "@base = http://bad-host-from-file:1\nPOST {{base}}/echo\nContent-Type: text/plain\n\nhello {{who}}\n",
    );
    // --var beats both the file-level @base and the env's who.
    let out = req_send(&[
        "--env",
        "local",
        "--var",
        &format!("base=http://{addr}"),
        "--var",
        "who=from-cli",
        file.to_str().unwrap(),
    ]);
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let body: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(body["body"], "hello from-cli");
}

#[test]
fn send_var_without_equals_errors() {
    let dir = std::env::temp_dir().join(format!("req-it-badvar-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let file = write_http(&dir, "f.http", "GET http://localhost:1/x\n");
    let out = req_send(&["--var", "novalue", file.to_str().unwrap()]);
    assert!(!out.status.success());
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(stderr.contains("name=value"), "{stderr}");
}

#[test]
fn list_prints_one_label_per_line() {
    let dir = std::env::temp_dir().join(format!("req-it-list-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let file = write_http(
        &dir,
        "g.http",
        "### login\nGET http://localhost:1/a\n\n### get profile\nGET http://localhost:1/b\n\n###\nGET http://localhost:1/c\n",
    );
    let out = Command::new(env!("CARGO_BIN_EXE_req"))
        .args(["list", file.to_str().unwrap()])
        .output()
        .unwrap();
    assert!(out.status.success());
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert_eq!(
        stdout.lines().collect::<Vec<_>>(),
        vec!["login", "get profile", "GET http://localhost:1/c"]
    );
}

#[test]
fn send_accepts_listed_label_of_unnamed_request() {
    let runtime = rt();
    let addr = runtime.block_on(start_server());
    let dir = std::env::temp_dir().join(format!("req-it-run-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let file = write_http(
        &dir,
        "h.http",
        &format!("### named\nGET http://{addr}/teapot\n\n###\nGET http://{addr}/json\n"),
    );
    // The unnamed request's `req list` label selects it.
    let out = req_send(&[
        "--name",
        &format!("GET http://{addr}/json"),
        file.to_str().unwrap(),
    ]);
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let body: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(body["ok"], true);
}

#[test]
fn send_unknown_name_lists_available() {
    let dir = std::env::temp_dir().join(format!("req-it-name-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let file = write_http(&dir, "d.http", "### alpha\nGET http://localhost:1/x\n");
    let out = req_send(&["--name", "nope", file.to_str().unwrap()]);
    assert!(!out.status.success());
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(stderr.contains("alpha"), "{stderr}");
}
