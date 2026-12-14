//! Agent settings, read from the environment the `DaemonSet` sets.

use std::path::PathBuf;

use anyhow::{Context, bail};
use ipnet::Ipv4Net;

/// Agent settings.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Config {
    /// This node's name (`NODE_NAME`, from the downward API).
    pub node_name: String,
    /// The CIDR all pod CIDRs come from (`PLEXUS_CLUSTER_CIDR`); traffic leaving it is masqueraded.
    pub cluster_cidr: Ipv4Net,
    /// The socket the plugin calls (`PLEXUS_SOCKET`).
    pub socket: PathBuf,
    /// Where the IPAM state lives (`PLEXUS_STATE_DIR`).
    pub state_dir: PathBuf,
    /// The host's CNI binary directory, as mounted (`PLEXUS_CNI_BIN_DIR`).
    pub cni_bin_dir: PathBuf,
    /// The host's CNI configuration directory, as mounted (`PLEXUS_CNI_CONF_DIR`).
    pub cni_conf_dir: PathBuf,
    /// The plugin binary to install (`PLEXUS_PLUGIN`).
    pub plugin: PathBuf,
}

impl Config {
    /// Reads the settings from the process environment.
    ///
    /// # Errors
    ///
    /// Fails when a required variable is missing or invalid.
    pub fn from_env() -> anyhow::Result<Self> {
        Self::from_lookup(|key| std::env::var(key).ok())
    }

    /// Reads the settings through `get`.
    ///
    /// # Errors
    ///
    /// Fails when a required variable is missing or invalid.
    pub fn from_lookup(get: impl Fn(&str) -> Option<String>) -> anyhow::Result<Self> {
        let path =
            |key: &str, default: &str| PathBuf::from(get(key).unwrap_or_else(|| default.into()));
        let node_name = get("NODE_NAME")
            .filter(|n| !n.is_empty())
            .context("NODE_NAME is not set")?;
        let cidr = get("PLEXUS_CLUSTER_CIDR").context("PLEXUS_CLUSTER_CIDR is not set")?;
        let cluster_cidr: Ipv4Net = cidr
            .parse()
            .with_context(|| format!("PLEXUS_CLUSTER_CIDR {cidr:?} is not an IPv4 CIDR"))?;
        if cluster_cidr.trunc() != cluster_cidr {
            bail!("PLEXUS_CLUSTER_CIDR {cidr:?} has host bits set");
        }
        Ok(Self {
            node_name,
            cluster_cidr,
            socket: path("PLEXUS_SOCKET", plexus_api::DEFAULT_SOCKET),
            state_dir: path("PLEXUS_STATE_DIR", "/var/lib/plexus"),
            cni_bin_dir: path("PLEXUS_CNI_BIN_DIR", "/host/opt/cni/bin"),
            cni_conf_dir: path("PLEXUS_CNI_CONF_DIR", "/host/etc/cni/net.d"),
            plugin: path("PLEXUS_PLUGIN", "/usr/local/bin/plexus-cni"),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;

    fn lookup(vars: &[(&str, &str)]) -> impl Fn(&str) -> Option<String> {
        let map: HashMap<String, String> = vars
            .iter()
            .map(|(k, v)| ((*k).into(), (*v).into()))
            .collect();
        move |k| map.get(k).cloned()
    }

    #[test]
    fn defaults_fill_optional_settings() {
        let c = Config::from_lookup(lookup(&[
            ("NODE_NAME", "n1"),
            ("PLEXUS_CLUSTER_CIDR", "10.244.0.0/16"),
        ]))
        .unwrap();
        assert_eq!(c.node_name, "n1");
        assert_eq!(c.socket, PathBuf::from("/var/run/plexus/plexus.sock"));
        assert_eq!(c.cni_conf_dir, PathBuf::from("/host/etc/cni/net.d"));
    }

    #[test]
    fn missing_or_bad_settings_are_errors() {
        assert!(Config::from_lookup(lookup(&[("PLEXUS_CLUSTER_CIDR", "10.244.0.0/16")])).is_err());
        assert!(Config::from_lookup(lookup(&[("NODE_NAME", "n1")])).is_err());
        assert!(
            Config::from_lookup(lookup(&[
                ("NODE_NAME", "n1"),
                ("PLEXUS_CLUSTER_CIDR", "10.244.0.1/16")
            ]))
            .is_err()
        );
        assert!(
            Config::from_lookup(lookup(&[
                ("NODE_NAME", "n1"),
                ("PLEXUS_CLUSTER_CIDR", "fd00::/64")
            ]))
            .is_err()
        );
    }
}
