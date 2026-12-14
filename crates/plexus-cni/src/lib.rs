//! The plexus CNI plugin: the container runtime runs it once per pod network operation,
//! with the operation in `CNI_COMMAND` and the network configuration on stdin.
//! See <https://github.com/containernetworking/cni/blob/main/SPEC.md>.

pub mod commands;
pub mod conf;
pub mod datapath;

use serde::Serialize;

pub use conf::{Env, NetConf};

/// The CNI specification version plexus reports in its own output.
pub const CNI_VERSION: &str = "1.1.0";

/// The CNI specification versions this plugin can speak.
pub const SUPPORTED_VERSIONS: &[&str] = &["1.0.0", "1.1.0"];

/// Error codes defined by the CNI specification.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ErrorCode {
    /// The runtime asked for a CNI version the plugin does not support.
    IncompatibleVersion = 1,
    /// The container is unknown to the plugin.
    UnknownContainer = 3,
    /// A required environment variable is missing or invalid.
    InvalidEnvironment = 4,
    /// Stdin could not be decoded.
    DecodingFailure = 6,
    /// A transient failure; the runtime should retry.
    TryAgainLater = 11,
    /// STATUS: the plugin cannot set up new pods.
    PluginNotAvailable = 50,
    /// plexus: no address is left in the node's pod CIDR.
    Exhausted = 100,
    /// plexus: creating or removing interfaces or routes failed.
    Datapath = 101,
    /// plexus: the agent refused or answered something unexpected.
    Agent = 102,
}

/// A CNI error, printed on stdout as JSON with a non-zero exit status.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct CniError {
    #[serde(rename = "cniVersion")]
    cni_version: &'static str,
    code: u32,
    msg: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    details: Option<String>,
}

impl CniError {
    /// Creates an error with a CNI error code and a short message.
    #[must_use]
    pub fn new(code: ErrorCode, msg: impl Into<String>) -> Self {
        Self {
            cni_version: CNI_VERSION,
            code: code as u32,
            msg: msg.into(),
            details: None,
        }
    }

    /// Adds longer details to the error.
    #[must_use]
    pub fn with_details(mut self, details: impl Into<String>) -> Self {
        self.details = Some(details.into());
        self
    }

    /// The numeric CNI error code.
    #[must_use]
    pub fn code(&self) -> u32 {
        self.code
    }

    /// The short message.
    #[must_use]
    pub fn message(&self) -> &str {
        &self.msg
    }
}

#[derive(Debug, Serialize)]
struct VersionResult {
    #[serde(rename = "cniVersion")]
    cni_version: &'static str,
    #[serde(rename = "supportedVersions")]
    supported_versions: &'static [&'static str],
}

#[derive(Debug, serde::Deserialize)]
struct VersionRequest {
    #[serde(rename = "cniVersion")]
    cni_version: String,
}

/// Runs one CNI operation and returns what to print on stdout, if anything.
///
/// # Errors
///
/// Returns a [`CniError`] for a missing or unknown command, undecodable stdin, an
/// unsupported CNI version or a failed operation. The caller prints it and exits with a
/// non-zero status.
pub fn run(env: &Env, stdin: &[u8]) -> Result<Option<String>, CniError> {
    let Some(command) = env.command.as_deref() else {
        return Err(CniError::new(
            ErrorCode::InvalidEnvironment,
            "CNI_COMMAND is not set",
        ));
    };
    if command == "VERSION" {
        return version(stdin).map(Some);
    }
    if !["ADD", "DEL", "CHECK", "STATUS", "GC"].contains(&command) {
        return Err(CniError::new(
            ErrorCode::InvalidEnvironment,
            format!("unsupported CNI_COMMAND {command:?}"),
        ));
    }
    let conf = NetConf::parse(stdin)?;
    match command {
        "ADD" => commands::add(env, &conf).map(Some),
        "DEL" => commands::del(env, &conf).map(|()| None),
        "CHECK" => commands::check(env, &conf).map(|()| None),
        "STATUS" => commands::status(&conf).map(|()| None),
        _ => commands::gc(&conf).map(|()| None),
    }
}

fn version(stdin: &[u8]) -> Result<String, CniError> {
    // The runtime sends the version it speaks; an empty stdin is accepted for manual use.
    if !stdin.iter().all(u8::is_ascii_whitespace) {
        let request: VersionRequest = serde_json::from_slice(stdin).map_err(|e| {
            CniError::new(ErrorCode::DecodingFailure, "cannot decode stdin")
                .with_details(e.to_string())
        })?;
        if !SUPPORTED_VERSIONS.contains(&request.cni_version.as_str()) {
            return Err(CniError::new(
                ErrorCode::IncompatibleVersion,
                format!("CNI version {:?} is not supported", request.cni_version),
            )
            .with_details(format!(
                "supported versions: {}",
                SUPPORTED_VERSIONS.join(", ")
            )));
        }
    }
    to_json(&VersionResult {
        cni_version: CNI_VERSION,
        supported_versions: SUPPORTED_VERSIONS,
    })
}

/// Serializes a CNI result or error.
///
/// # Errors
///
/// Returns a decoding error if serialization fails, which cannot happen for plexus types.
pub fn to_json(value: &impl Serialize) -> Result<String, CniError> {
    serde_json::to_string(value).map_err(|e| {
        CniError::new(ErrorCode::DecodingFailure, "cannot encode result")
            .with_details(e.to_string())
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn command(name: &str) -> Env {
        Env {
            command: Some(name.into()),
            ..Env::default()
        }
    }

    #[test]
    fn version_lists_supported_versions() {
        let out = run(&command("VERSION"), br#"{"cniVersion":"1.0.0"}"#).unwrap();
        assert_eq!(
            out.as_deref(),
            Some(r#"{"cniVersion":"1.1.0","supportedVersions":["1.0.0","1.1.0"]}"#)
        );
    }

    #[test]
    fn version_accepts_empty_stdin() {
        assert!(run(&command("VERSION"), b"\n").is_ok());
    }

    #[test]
    fn version_rejects_unknown_version() {
        let err = run(&command("VERSION"), br#"{"cniVersion":"0.3.1"}"#).unwrap_err();
        assert_eq!(err.code(), 1);
    }

    #[test]
    fn version_rejects_bad_json() {
        let err = run(&command("VERSION"), b"{").unwrap_err();
        assert_eq!(err.code(), 6);
    }

    #[test]
    fn missing_and_unknown_commands_are_rejected() {
        assert_eq!(run(&Env::default(), b"").unwrap_err().code(), 4);
        assert_eq!(run(&command("FROB"), b"").unwrap_err().code(), 4);
    }

    #[test]
    fn network_commands_check_the_configuration_first() {
        assert_eq!(
            run(&command("ADD"), br#"{"cniVersion":"0.3.1"}"#)
                .unwrap_err()
                .code(),
            1
        );
        assert_eq!(run(&command("DEL"), b"[]").unwrap_err().code(), 6);
    }

    #[test]
    fn add_needs_the_pod_environment() {
        let err = run(&command("ADD"), br#"{"cniVersion":"1.1.0"}"#).unwrap_err();
        assert_eq!(err.code(), 4);
    }
}
