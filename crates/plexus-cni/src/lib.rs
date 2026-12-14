//! The plexus CNI plugin: the container runtime runs it once per pod network operation,
//! with the operation in `CNI_COMMAND` and the network configuration on stdin.
//! See <https://github.com/containernetworking/cni/blob/main/SPEC.md>.

use serde::Serialize;

/// The CNI specification version plexus reports in its own output.
pub const CNI_VERSION: &str = "1.1.0";

/// The CNI specification versions this plugin can speak.
pub const SUPPORTED_VERSIONS: &[&str] = &["1.0.0", "1.1.0"];

/// Error codes defined by the CNI specification.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ErrorCode {
    /// The runtime asked for a CNI version the plugin does not support.
    IncompatibleVersion = 1,
    /// A required environment variable is missing or invalid.
    InvalidEnvironment = 4,
    /// Stdin could not be decoded.
    DecodingFailure = 6,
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

/// Runs one CNI operation and returns the JSON to print on stdout.
///
/// # Errors
///
/// Returns a [`CniError`] for a missing or unknown command, undecodable stdin or an
/// unsupported CNI version. The caller prints it and exits with a non-zero status.
pub fn run(command: Option<&str>, stdin: &[u8]) -> Result<String, CniError> {
    match command {
        Some("VERSION") => version(stdin),
        Some(other) => Err(CniError::new(
            ErrorCode::InvalidEnvironment,
            format!("unsupported CNI_COMMAND {other:?}"),
        )),
        None => Err(CniError::new(
            ErrorCode::InvalidEnvironment,
            "CNI_COMMAND is not set",
        )),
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

    #[test]
    fn version_lists_supported_versions() {
        let out = run(Some("VERSION"), br#"{"cniVersion":"1.0.0"}"#).unwrap();
        assert_eq!(
            out,
            r#"{"cniVersion":"1.1.0","supportedVersions":["1.0.0","1.1.0"]}"#
        );
    }

    #[test]
    fn version_accepts_empty_stdin() {
        assert!(run(Some("VERSION"), b"\n").is_ok());
    }

    #[test]
    fn version_rejects_unknown_version() {
        let err = run(Some("VERSION"), br#"{"cniVersion":"0.3.1"}"#).unwrap_err();
        assert_eq!(err.code(), 1);
    }

    #[test]
    fn version_rejects_bad_json() {
        let err = run(Some("VERSION"), b"{").unwrap_err();
        assert_eq!(err.code(), 6);
    }

    #[test]
    fn missing_and_unknown_commands_are_rejected() {
        assert_eq!(run(None, b"").unwrap_err().code(), 4);
        assert_eq!(run(Some("FROB"), b"").unwrap_err().code(), 4);
    }
}
