//! Runs the plugin binary the way a container runtime does.
#![allow(
    clippy::unwrap_used,
    reason = "a test should panic on any unexpected error"
)]

use std::io::Write;
use std::process::{Command, Stdio};

/// A configuration pointing at a socket nothing listens on.
const NO_AGENT: &str =
    r#"{"cniVersion":"1.1.0","name":"plexus","type":"plexus","socket":"/nonexistent/plexus.sock"}"#;

fn plugin(env: &[(&str, &str)], stdin: &str) -> (bool, Option<serde_json::Value>) {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_plexus-cni"));
    cmd.env_clear()
        .envs(env.iter().copied())
        .stdin(Stdio::piped())
        .stdout(Stdio::piped());
    let mut child = cmd.spawn().unwrap();
    child
        .stdin
        .take()
        .unwrap()
        .write_all(stdin.as_bytes())
        .unwrap();
    let out = child.wait_with_output().unwrap();
    let json = (!out.stdout.is_empty()).then(|| serde_json::from_slice(&out.stdout).unwrap());
    (out.status.success(), json)
}

fn error_code(env: &[(&str, &str)], stdin: &str) -> serde_json::Value {
    let (ok, out) = plugin(env, stdin);
    assert!(!ok, "expected a failure exit status");
    let out = out.unwrap();
    assert_eq!(out["cniVersion"], "1.1.0");
    out["code"].clone()
}

const POD: [(&str, &str); 4] = [
    ("CNI_CONTAINERID", "0123456789abcdef"),
    ("CNI_NETNS", "/var/run/netns/test"),
    ("CNI_IFNAME", "eth0"),
    ("CNI_ARGS", "K8S_POD_NAMESPACE=default;K8S_POD_NAME=web"),
];

fn with_command<'a>(command: &'a str, rest: &[(&'a str, &'a str)]) -> Vec<(&'a str, &'a str)> {
    let mut env = vec![("CNI_COMMAND", command)];
    env.extend_from_slice(rest);
    env
}

#[test]
fn version_command_reports_supported_versions() {
    let (ok, out) = plugin(&[("CNI_COMMAND", "VERSION")], r#"{"cniVersion":"1.1.0"}"#);
    assert!(ok);
    assert_eq!(
        out.unwrap()["supportedVersions"],
        serde_json::json!(["1.0.0", "1.1.0"])
    );
}

#[test]
fn unsupported_version_exits_with_code_1() {
    let code = error_code(&[("CNI_COMMAND", "VERSION")], r#"{"cniVersion":"0.3.1"}"#);
    assert_eq!(code, 1);
}

#[test]
fn missing_command_prints_cni_error() {
    assert_eq!(error_code(&[], ""), 4);
}

#[test]
fn status_without_agent_is_code_50() {
    assert_eq!(error_code(&with_command("STATUS", &[]), NO_AGENT), 50);
}

#[test]
fn add_without_agent_asks_to_retry() {
    assert_eq!(error_code(&with_command("ADD", &POD), NO_AGENT), 11);
}

#[test]
fn del_without_agent_asks_to_retry() {
    assert_eq!(error_code(&with_command("DEL", &POD), NO_AGENT), 11);
}

/// Serves one connection on a fresh socket with a fixed answer; returns the socket path.
fn fake_agent(name: &str, answer: &'static str) -> std::path::PathBuf {
    use std::io::Read;
    let dir = std::env::temp_dir().join(format!("plexus-cli-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("agent.sock");
    let listener = std::os::unix::net::UnixListener::bind(&path).unwrap();
    std::thread::spawn(move || {
        let (mut conn, _) = listener.accept().unwrap();
        let mut request = Vec::new();
        conn.read_to_end(&mut request).unwrap();
        conn.write_all(answer.as_bytes()).unwrap();
    });
    path
}

#[test]
fn exhausted_pool_is_code_100() {
    let socket = fake_agent(
        "exhausted",
        r#"{"result":"error","kind":"exhausted","message":"no free address left in 10.244.1.0/24"}"#,
    );
    let conf = format!(
        r#"{{"cniVersion":"1.1.0","name":"plexus","type":"plexus","socket":"{}"}}"#,
        socket.display()
    );
    assert_eq!(error_code(&with_command("ADD", &POD), &conf), 100);
}
