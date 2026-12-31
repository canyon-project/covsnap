use std::{
    fs,
    path::{Path, PathBuf},
    process::{Output, Stdio},
    time::Duration,
};

use reqwest::{Client, Response, StatusCode};
use serde_json::{Value, json};
use tempfile::tempdir;
use tokio::{
    io::{AsyncBufReadExt, BufReader},
    process::{Child, ChildStderr, Command},
    task::JoinHandle,
    time::{sleep, timeout},
};

const COVSNAP: &str = env!("CARGO_BIN_EXE_covsnap");
const TEST_TIMEOUT: Duration = Duration::from_secs(8);

struct Server {
    device: String,
    control: String,
    client: Client,
    child: Child,
    _stderr: BufReader<ChildStderr>,
}

impl Server {
    async fn start(output_dir: &Path) -> Self {
        let mut child = Command::new(COVSNAP)
            .args([
                "serve",
                "--listen",
                "127.0.0.1:0",
                "--control-listen",
                "127.0.0.1:0",
                "--poll-timeout",
                "50ms",
                "--output-dir",
            ])
            .arg(output_dir)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true)
            .spawn()
            .expect("spawn covsnap serve");
        let mut stderr = BufReader::new(child.stderr.take().unwrap());
        let (device, control) = timeout(TEST_TIMEOUT, async {
            let mut line = String::new();
            loop {
                assert_ne!(
                    stderr
                        .read_line(&mut line)
                        .await
                        .expect("read serve stderr"),
                    0,
                    "covsnap exited before readiness; stderr: {line}"
                );
                if let Some(urls) = line
                    .lines()
                    .last()
                    .and_then(|line| line.strip_prefix("covsnap listening: device="))
                {
                    let (device, control) = urls.split_once(" control=").expect("two origins");
                    return (device.to_owned(), control.to_owned());
                }
            }
        })
        .await
        .expect("covsnap did not listen before the test deadline");
        assert_ne!(device, control);
        let client = Client::builder()
            .no_proxy()
            .timeout(TEST_TIMEOUT)
            .build()
            .unwrap();
        Self {
            device,
            control,
            client,
            child,
            _stderr: stderr,
        }
    }

    async fn poll(&self) -> Response {
        self.client
            .get(format!("{}/v1/commands", self.device))
            .send()
            .await
            .expect("poll device commands")
    }

    async fn next_request_id(&self) -> String {
        // The next poll might start before the control client sends its POST.
        timeout(TEST_TIMEOUT, async {
            loop {
                let response = self.poll().await;
                match response.status() {
                    StatusCode::OK => {
                        let command: Value = response.json().await.expect("device command JSON");
                        assert_eq!(command["type"], "snapshot");
                        return command["requestId"]
                            .as_str()
                            .filter(|id| !id.is_empty())
                            .expect("snapshot request ID")
                            .to_owned();
                    }
                    StatusCode::NO_CONTENT => sleep(Duration::from_millis(5)).await,
                    status => panic!("unexpected device poll status {status}"),
                }
            }
        })
        .await
        .expect("did not receive a snapshot command before the test deadline")
    }

    async fn post_snapshot(&self, body: Value) -> StatusCode {
        self.client
            .post(format!("{}/v1/snapshots", self.device))
            .json(&body)
            .send()
            .await
            .expect("post app snapshot")
            .status()
    }

    fn start_take(&self, label: &str, timeout_ms: u64) -> JoinHandle<Response> {
        let request = self
            .client
            .post(format!("{}/v1/take", self.control))
            .json(&json!({"label": label, "timeoutMs": timeout_ms}));
        tokio::spawn(async move { request.send().await.expect("post control take") })
    }

    fn cli_take(&self, label: &str, request_timeout: &str) -> JoinHandle<Output> {
        let mut command = Command::new(COVSNAP);
        command.args([
            "take",
            "--control-url",
            &self.control,
            "--label",
            label,
            "--timeout",
            request_timeout,
        ]);
        tokio::spawn(command_output(command))
    }

    async fn assert_no_stdout(mut self) {
        self.child.start_kill().expect("stop this serve process");
        let output = timeout(TEST_TIMEOUT, self.child.wait_with_output())
            .await
            .expect("serve process did not exit")
            .expect("read serve stdout");
        assert!(output.stdout.is_empty(), "serve stdout: {output:?}");
    }
}

async fn command_output(mut command: Command) -> Output {
    command.kill_on_drop(true).stdin(Stdio::null());
    timeout(TEST_TIMEOUT, command.output())
        .await
        .expect("command did not exit before the test deadline")
        .expect("run command")
}

fn istanbul() -> Value {
    let location = json!({"start": {"line": 1, "column": 0}, "end": {"line": 1, "column": 8}});
    json!({
        "src/app.js": {
            "path": "src/app.js",
            "statementMap": {"0": location},
            "fnMap": {"0": {"name": "main", "decl": location, "loc": location, "line": 1}},
            "branchMap": {"0": {"type": "if", "loc": location, "locations": [location, location], "line": 1}},
            "s": {"0": 3},
            "f": {"0": 2},
            "b": {"0": [1, 0]},
            "hash": "istanbul-hash"
        }
    })
}

fn canyon() -> Value {
    json!({
        "src/app.js": {
            "path": "src/app.js",
            "buildHash": "canyon-build",
            "s": {"0": 9},
            "f": {"0": 4},
            "b": {"0": [3, 1]}
        }
    })
}

fn assert_snapshot(path: &Path, output_dir: &Path, expected: &Value) {
    assert!(path.is_absolute(), "relative saved path: {path:?}");
    assert_eq!(
        path.canonicalize().unwrap().parent().unwrap(),
        output_dir.canonicalize().unwrap()
    );
    let actual: Value = serde_json::from_slice(&fs::read(path).unwrap()).unwrap();
    assert_eq!(&actual, expected);
}

#[tokio::test]
async fn native_take_persists_istanbul_and_keeps_device_and_control_separate() {
    let temp = tempdir().unwrap();
    let output_dir = temp.path().join("nested").join("coverage data");
    let server = Server::start(&output_dir).await;
    assert_eq!(
        server
            .client
            .get(format!("{}/healthz", server.control))
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::NO_CONTENT
    );
    assert_eq!(
        server
            .client
            .post(format!("{}/v1/take", server.device))
            .json(&json!({"label": "wrong-port", "timeoutMs": 200}))
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::NOT_FOUND
    );
    assert_eq!(
        server
            .client
            .get(format!("{}/v1/commands", server.control))
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::NOT_FOUND
    );
    assert_eq!(
        server
            .client
            .post(format!("{}/v1/snapshots", server.control))
            .json(&json!({"requestId": "wrong-port", "coverage": istanbul()}))
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::NOT_FOUND
    );
    assert_eq!(server.poll().await.status(), StatusCode::NO_CONTENT);

    let take = server.cli_take("native-cli", "2s");
    let request_id = server.next_request_id().await;
    assert_eq!(server.next_request_id().await, request_id);
    let coverage = istanbul();
    assert_eq!(
        server
            .post_snapshot(json!({"requestId": request_id, "coverage": coverage}))
            .await,
        StatusCode::NO_CONTENT
    );

    let output = take.await.unwrap();
    assert!(output.status.success(), "take failed: {output:?}");
    let stdout = std::str::from_utf8(&output.stdout).unwrap();
    let lines: Vec<_> = stdout.lines().collect();
    assert_eq!(lines.len(), 1, "take stdout: {stdout:?}");
    let path = Path::new(lines[0]);
    assert_snapshot(path, &output_dir, &coverage);

    // Retrying the same request must not replace the saved snapshot.
    assert_eq!(
        server
            .post_snapshot(json!({"requestId": request_id, "coverage": canyon()}))
            .await,
        StatusCode::NO_CONTENT
    );
    assert_snapshot(path, &output_dir, &coverage);
    assert_eq!(fs::read_dir(&output_dir).unwrap().count(), 1);
    assert_eq!(server.poll().await.status(), StatusCode::NO_CONTENT);
    server.assert_no_stdout().await;
}

#[tokio::test]
async fn curl_can_take_a_mapless_canyon_snapshot() {
    let temp = tempdir().unwrap();
    let server = Server::start(temp.path()).await;
    let mut curl = Command::new("curl");
    curl.args([
        "--disable", // Ignore developer-specific curl settings.
        "--silent",
        "--show-error",
        "--fail",
        "--noproxy",
        "*",
        "--max-time",
        "7",
        "--header",
        "Content-Type: application/json",
        "--data",
        r#"{"label":"shell","timeoutMs":5000}"#,
    ])
    .arg(format!("{}/v1/take", server.control));
    let take = tokio::spawn(command_output(curl));
    let request_id = server.next_request_id().await;
    let coverage = canyon();
    assert_eq!(
        server
            .post_snapshot(json!({"requestId": request_id, "coverage": coverage}))
            .await,
        StatusCode::NO_CONTENT
    );
    let output = take.await.unwrap();
    assert!(output.status.success(), "curl failed: {output:?}");
    let result: Value = serde_json::from_slice(&output.stdout).expect("curl take response JSON");
    let path = PathBuf::from(
        result["path"]
            .as_str()
            .expect("saved path in take response"),
    );
    assert_snapshot(&path, temp.path(), &coverage);
}

#[tokio::test]
async fn timed_out_take_releases_the_slot_and_rejects_late_snapshots() {
    let temp = tempdir().unwrap();
    let server = Server::start(temp.path()).await;
    let first = server.start_take("expires", 1500);
    let expired_id = server.next_request_id().await;
    assert_eq!(
        server.start_take("overlap", 300).await.unwrap().status(),
        StatusCode::CONFLICT
    );
    assert_eq!(first.await.unwrap().status(), StatusCode::GATEWAY_TIMEOUT);
    assert_eq!(server.poll().await.status(), StatusCode::NO_CONTENT);

    let second = server.start_take("after-expiry", 5000);
    let request_id = server.next_request_id().await;
    assert_ne!(request_id, expired_id);
    assert_eq!(
        server
            .post_snapshot(json!({"requestId": expired_id, "coverage": istanbul()}))
            .await,
        StatusCode::GONE
    );
    assert_eq!(
        server
            .post_snapshot(json!({"requestId": request_id, "coverage": istanbul()}))
            .await,
        StatusCode::NO_CONTENT
    );
    assert_eq!(second.await.unwrap().status(), StatusCode::OK);

    let output = server.cli_take("without-app", "150ms").await.unwrap();
    assert!(
        !output.status.success(),
        "unexpected take success: {output:?}"
    );
    assert!(output.stdout.is_empty(), "failed take stdout: {output:?}");
    assert!(
        !output.stderr.is_empty(),
        "failed take had no error message"
    );
}

#[tokio::test]
async fn invalid_snapshot_fails_take_and_request_limits_are_enforced() {
    let temp = tempdir().unwrap();
    let server = Server::start(temp.path()).await;
    assert_eq!(
        server.post_snapshot(json!({"coverage": canyon()})).await,
        StatusCode::BAD_REQUEST
    );
    assert_eq!(
        server
            .post_snapshot(
                json!({"requestId": "00000000-0000-4000-8000-000000000000", "coverage": canyon()})
            )
            .await,
        StatusCode::GONE
    );

    let take = server.start_take("invalid", 5000);
    let request_id = server.next_request_id().await;
    let mut invalid = istanbul();
    invalid["src/app.js"]["b"]["0"][0] = json!(-1);
    assert_eq!(
        server
            .post_snapshot(json!({"requestId": request_id, "coverage": invalid}))
            .await,
        StatusCode::UNPROCESSABLE_ENTITY
    );
    assert_eq!(
        take.await.unwrap().status(),
        StatusCode::UNPROCESSABLE_ENTITY
    );

    // Pad valid JSON so the status depends on size rather than deserialization.
    let mut oversized =
        serde_json::to_vec(&json!({"requestId": request_id, "coverage": istanbul()})).unwrap();
    oversized.resize(16 * 1024 * 1024 + 1, b' ');
    assert_eq!(
        server
            .client
            .post(format!("{}/v1/snapshots", server.device))
            .header("Content-Type", "application/json")
            .body(oversized)
            .send()
            .await
            .expect("post oversized snapshot")
            .status(),
        StatusCode::PAYLOAD_TOO_LARGE
    );
    assert_eq!(fs::read_dir(temp.path()).unwrap().count(), 0);
}

#[tokio::test]
async fn write_error_reaches_both_app_and_control_clients() {
    let temp = tempdir().unwrap();
    let output_dir = temp.path().join("blocked");
    let server = Server::start(&output_dir).await;
    if output_dir.is_dir() {
        fs::remove_dir(&output_dir).unwrap();
    }
    // A regular file can't be used as a directory even on privileged CI runners.
    fs::write(&output_dir, b"not a directory").unwrap();

    let take = server.start_take("write-error", 5000);
    let request_id = server.next_request_id().await;
    assert_eq!(
        server
            .post_snapshot(json!({"requestId": request_id, "coverage": canyon()}))
            .await,
        StatusCode::INTERNAL_SERVER_ERROR
    );
    assert_eq!(
        take.await.unwrap().status(),
        StatusCode::INTERNAL_SERVER_ERROR
    );
    assert_eq!(fs::read(&output_dir).unwrap(), b"not a directory");
}
