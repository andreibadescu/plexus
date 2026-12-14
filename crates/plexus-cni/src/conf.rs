//! What the runtime passes to the plugin: environment variables and the network
//! configuration on stdin.

use std::path::PathBuf;

use plexus_api::{Attachment, PodRef};
use serde::Deserialize;

use crate::{CniError, ErrorCode, SUPPORTED_VERSIONS};

/// The `CNI_*` environment variables.
#[derive(Debug, Clone, Default)]
pub struct Env {
    /// `CNI_COMMAND`.
    pub command: Option<String>,
    /// `CNI_CONTAINERID`.
    pub container_id: Option<String>,
    /// `CNI_NETNS`: path of the pod's network namespace.
    pub netns: Option<String>,
    /// `CNI_IFNAME`: interface name to create inside it.
    pub ifname: Option<String>,
    /// `CNI_ARGS`: `KEY=value` pairs separated by `;`.
    pub args: Option<String>,
}

impl Env {
    /// Reads the variables through `get`.
    pub fn from_lookup(get: impl Fn(&str) -> Option<String>) -> Self {
        Self {
            command: get("CNI_COMMAND"),
            container_id: get("CNI_CONTAINERID"),
            netns: get("CNI_NETNS"),
            ifname: get("CNI_IFNAME"),
            args: get("CNI_ARGS"),
        }
    }

    /// The attachment named by `CNI_CONTAINERID` and `CNI_IFNAME`.
    ///
    /// # Errors
    ///
    /// Returns code 4 if either is missing or empty.
    pub fn attachment(&self) -> Result<Attachment, CniError> {
        Ok(Attachment {
            container_id: required("CNI_CONTAINERID", self.container_id.as_deref())?.into(),
            ifname: required("CNI_IFNAME", self.ifname.as_deref())?.into(),
        })
    }

    /// `CNI_NETNS`.
    ///
    /// # Errors
    ///
    /// Returns code 4 if it is missing or empty.
    pub fn netns(&self) -> Result<&str, CniError> {
        required("CNI_NETNS", self.netns.as_deref())
    }

    /// The pod named in `CNI_ARGS`; missing keys stay empty.
    #[must_use]
    pub fn pod(&self) -> PodRef {
        let mut pod = PodRef::default();
        for pair in self.args.as_deref().unwrap_or_default().split(';') {
            match pair.split_once('=') {
                Some(("K8S_POD_NAMESPACE", v)) => pod.namespace = v.into(),
                Some(("K8S_POD_NAME", v)) => pod.name = v.into(),
                Some(("K8S_POD_UID", v)) => pod.uid = v.into(),
                _ => {}
            }
        }
        pod
    }
}

fn required<'a>(name: &str, value: Option<&'a str>) -> Result<&'a str, CniError> {
    value
        .filter(|v| !v.is_empty())
        .ok_or_else(|| CniError::new(ErrorCode::InvalidEnvironment, format!("{name} is not set")))
}

/// The plugin's network configuration.
#[derive(Debug, Clone, Deserialize)]
pub struct NetConf {
    /// The CNI version the runtime speaks.
    #[serde(rename = "cniVersion")]
    pub cni_version: String,
    /// The agent's socket; defaults to [`plexus_api::DEFAULT_SOCKET`].
    #[serde(default)]
    pub socket: Option<PathBuf>,
    /// MTU of the pod interface; the kernel default (1500) if unset.
    #[serde(default)]
    pub mtu: Option<u32>,
    /// For GC: the attachments the runtime still uses.
    #[serde(default, rename = "cni.dev/valid-attachments")]
    pub valid_attachments: Vec<ValidAttachment>,
}

/// One entry of `cni.dev/valid-attachments`.
#[derive(Debug, Clone, Deserialize)]
pub struct ValidAttachment {
    /// The sandbox container ID.
    #[serde(rename = "containerID")]
    pub container_id: String,
    /// The interface name.
    pub ifname: String,
}

impl NetConf {
    /// Decodes and checks the configuration.
    ///
    /// # Errors
    ///
    /// Returns code 6 for undecodable stdin and code 1 for an unsupported CNI version.
    pub fn parse(stdin: &[u8]) -> Result<Self, CniError> {
        let conf: Self = serde_json::from_slice(stdin).map_err(|e| {
            CniError::new(
                ErrorCode::DecodingFailure,
                "cannot decode the network configuration",
            )
            .with_details(e.to_string())
        })?;
        if !SUPPORTED_VERSIONS.contains(&conf.cni_version.as_str()) {
            return Err(CniError::new(
                ErrorCode::IncompatibleVersion,
                format!("CNI version {:?} is not supported", conf.cni_version),
            )
            .with_details(format!(
                "supported versions: {}",
                SUPPORTED_VERSIONS.join(", ")
            )));
        }
        Ok(conf)
    }

    /// The agent's socket.
    #[must_use]
    pub fn socket(&self) -> PathBuf {
        self.socket
            .clone()
            .unwrap_or_else(|| plexus_api::DEFAULT_SOCKET.into())
    }
}

/// Interface names for one attachment, derived from it so DEL finds what ADD created.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Names {
    /// The host side of the veth pair.
    pub host: String,
    /// The pod side's name until it is moved into the pod and renamed.
    pub temp: String,
}

impl Names {
    /// Names for `attachment`: a fixed prefix and 48 bits of an FNV-1a hash, 15 characters,
    /// the kernel's limit.
    #[must_use]
    pub fn new(attachment: &Attachment) -> Self {
        let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
        for byte in attachment
            .container_id
            .bytes()
            .chain(*b"/")
            .chain(attachment.ifname.bytes())
        {
            hash ^= u64::from(byte);
            hash = hash.wrapping_mul(0x0100_0000_01b3);
        }
        let hash = hash & 0xffff_ffff_ffff;
        Self {
            host: format!("plx{hash:012x}"),
            temp: format!("plt{hash:012x}"),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pod_comes_from_cni_args() {
        let env = Env {
            args: Some(
                "IgnoreUnknown=1;K8S_POD_NAMESPACE=default;K8S_POD_NAME=web;K8S_POD_UID=123".into(),
            ),
            ..Env::default()
        };
        assert_eq!(
            env.pod(),
            PodRef {
                namespace: "default".into(),
                name: "web".into(),
                uid: "123".into()
            }
        );
        assert_eq!(Env::default().pod(), PodRef::default());
    }

    #[test]
    fn missing_variables_are_code_4() {
        let env = Env {
            container_id: Some("abc".into()),
            ifname: Some(String::new()),
            ..Env::default()
        };
        assert_eq!(env.attachment().unwrap_err().code(), 4);
        assert_eq!(env.netns().unwrap_err().code(), 4);
    }

    #[test]
    fn config_parses_and_checks_the_version() {
        let conf =
            NetConf::parse(br#"{"cniVersion":"1.1.0","name":"plexus","type":"plexus","mtu":1450}"#)
                .unwrap();
        assert_eq!(conf.mtu, Some(1450));
        assert_eq!(conf.socket(), PathBuf::from(plexus_api::DEFAULT_SOCKET));
        assert_eq!(
            NetConf::parse(br#"{"cniVersion":"0.4.0"}"#)
                .unwrap_err()
                .code(),
            1
        );
        assert_eq!(NetConf::parse(b"nope").unwrap_err().code(), 6);
    }

    #[test]
    fn gc_attachments_parse() {
        let conf = NetConf::parse(
            br#"{"cniVersion":"1.1.0","cni.dev/valid-attachments":[{"containerID":"a","ifname":"eth0"}]}"#,
        )
        .unwrap();
        assert_eq!(conf.valid_attachments[0].container_id, "a");
    }

    #[test]
    fn names_are_stable_short_and_distinct() {
        let a = Attachment {
            container_id: "0123456789abcdef".repeat(4),
            ifname: "eth0".into(),
        };
        let names = Names::new(&a);
        assert_eq!(names, Names::new(&a));
        assert_eq!(names.host.len(), 15);
        assert!(names.host.starts_with("plx") && names.temp.starts_with("plt"));
        let other = Attachment {
            ifname: "eth1".into(),
            ..a
        };
        assert_ne!(Names::new(&other).host, names.host);
    }
}
