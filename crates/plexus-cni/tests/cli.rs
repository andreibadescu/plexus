//! Runs the plugin binary the way a container runtime does.
#![allow(
    clippy::unwrap_used,
    reason = "a test should panic on any unexpected error"
)]

use std::io::Write;
use std::process::{Command, Stdio};

fn plugin(command: Option<&str>, stdin: &str) -> (bool, serde_json::Value) {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_plexus-cni"));
    cmd.env_clear().stdin(Stdio::piped()).stdout(Stdio::piped());
    if let Some(command) = command {
        cmd.env("CNI_COMMAND", command);
    }
    let mut child = cmd.spawn().unwrap();
    child
        .stdin
        .take()
        .unwrap()
        .write_all(stdin.as_bytes())
        .unwrap();
    let out = child.wait_with_output().unwrap();
    (
        out.status.success(),
        serde_json::from_slice(&out.stdout).unwrap(),
    )
}

#[test]
fn version_command_reports_supported_versions() {
    let (ok, out) = plugin(Some("VERSION"), r#"{"cniVersion":"1.1.0"}"#);
    assert!(ok);
    assert_eq!(
        out["supportedVersions"],
        serde_json::json!(["1.0.0", "1.1.0"])
    );
}

#[test]
fn missing_command_prints_cni_error() {
    let (ok, out) = plugin(None, "");
    assert!(!ok);
    assert_eq!(out["code"], 4);
    assert_eq!(out["cniVersion"], "1.1.0");
}
