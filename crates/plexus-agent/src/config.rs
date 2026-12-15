//! Agent settings, read from the environment the `DaemonSet` sets. Every setting has a
//! default except the cluster CIDR; docs/configuration.md lists them.

use std::net::{Ipv4Addr, SocketAddr, SocketAddrV4};
use std::path::PathBuf;
use std::time::Duration;

use anyhow::{Context, bail};
use ipnet::Ipv4Net;

/// How logs are written.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LogFormat {
    /// Human-readable lines.
    Text,
    /// One JSON object per line, for log pipelines.
    Json,
}

/// Who balances Services.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ServiceProxy {
    /// kube-proxy, or whatever else the cluster runs.
    KubeProxy,
    /// plexus, in eBPF.
    Plexus,
}

/// How pod traffic reaches other nodes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Routing {
    /// Each node's pod CIDR via its `InternalIP`: the network between the nodes carries pod
    /// addresses.
    Native,
    /// In Geneve between the nodes' `InternalIP`s, on this UDP port.
    Geneve {
        /// The UDP port of the overlay.
        port: u16,
    },
    /// Encrypted in WireGuard between the nodes' `InternalIP`s, listening on this UDP port.
    WireGuard {
        /// The UDP port WireGuard listens on, on every node.
        port: u16,
    },
}

impl Routing {
    /// The mode's name, as in the settings.
    #[must_use]
    pub const fn name(self) -> &'static str {
        match self {
            Self::Native => "native",
            Self::Geneve { .. } => "geneve",
            Self::WireGuard { .. } => "wireguard",
        }
    }
}

/// The Geneve port IANA assigned, the default.
pub const GENEVE_PORT: u16 = 6081;

/// The default WireGuard port: not WireGuard's customary 51820, so a tunnel the operator runs
/// on the node does not collide with the CNI's.
pub const WIREGUARD_PORT: u16 = 51871;

/// A BGP peer: where to connect and the AS it must speak as.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BgpPeer {
    /// Its address and TCP port (179 unless set).
    pub addr: SocketAddrV4,
    /// Its AS number.
    pub asn: u32,
}

/// BGP settings: the node announces its pod CIDR to these peers.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Bgp {
    /// The AS every node speaks as.
    pub asn: u32,
    /// The routers every node peers with.
    pub peers: Vec<BgpPeer>,
}

/// The BGP port.
pub const BGP_PORT: u16 = 179;

/// `AS_TRANS`, which stands in for 4-octet AS numbers in 2-octet fields; no speaker uses it.
pub const AS_TRANS: u32 = 23456;

/// Parses an AS number: 1 to 4294967295, except `AS_TRANS`.
fn asn(text: &str) -> Option<u32> {
    text.trim()
        .parse::<u32>()
        .ok()
        .filter(|a| *a != 0 && *a != AS_TRANS)
}

/// Parses `ASN@ADDRESS[:PORT]`, comma-separated.
fn bgp_peers(text: &str) -> Result<Vec<BgpPeer>, String> {
    let mut peers: Vec<BgpPeer> = Vec::new();
    for item in text.split(',').map(str::trim).filter(|i| !i.is_empty()) {
        let (number, address) = item
            .split_once('@')
            .ok_or_else(|| format!("{item:?} is not ASN@ADDRESS[:PORT]"))?;
        let asn = asn(number).ok_or_else(|| {
            format!("{item:?}: the AS must be a number from 1 to 4294967295 other than 23456")
        })?;
        let addr = match address.parse::<SocketAddrV4>() {
            Ok(addr) => addr,
            Err(_) => SocketAddrV4::new(
                address.parse::<Ipv4Addr>().map_err(|_| {
                    format!("{item:?}: {address:?} is not an IPv4 address or IPv4:PORT")
                })?,
                BGP_PORT,
            ),
        };
        if addr.port() == 0 || addr.ip().is_unspecified() {
            return Err(format!(
                "{item:?}: needs an address and a port from 1 to 65535"
            ));
        }
        if peers.iter().any(|p| p.addr == addr) {
            return Err(format!("{addr} is listed twice"));
        }
        peers.push(BgpPeer { addr, asn });
    }
    Ok(peers)
}

/// The BGP settings: on when `PLEXUS_BGP_PEERS` lists peers, which need `PLEXUS_BGP_ASN`.
fn bgp(get: &impl Fn(&str) -> Option<String>) -> anyhow::Result<Option<Bgp>> {
    let Some(text) = get("PLEXUS_BGP_PEERS") else {
        return Ok(None);
    };
    let peers = bgp_peers(&text).map_err(|e| anyhow::anyhow!("PLEXUS_BGP_PEERS: {e}"))?;
    let local = get("PLEXUS_BGP_ASN")
        .context("PLEXUS_BGP_ASN is not set; BGP peers need the AS the nodes speak as")?;
    let asn = asn(&local).with_context(|| {
        format!("PLEXUS_BGP_ASN {local:?} must be a number from 1 to 4294967295 other than 23456")
    })?;
    Ok((!peers.is_empty()).then_some(Bgp { asn, peers }))
}

/// Agent settings.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Config {
    /// This node's name (`NODE_NAME`, from the downward API).
    pub node_name: String,
    /// The CIDR all pod CIDRs come from (`PLEXUS_CLUSTER_CIDR`); traffic leaving it is masqueraded.
    pub cluster_cidr: Ipv4Net,
    /// Whether to masquerade traffic leaving the cluster CIDR (`PLEXUS_MASQUERADE`, default true).
    pub masquerade: bool,
    /// MTU of pod interfaces (`PLEXUS_MTU`); when unset, the kernel default (1500) with native
    /// routing and the node's interface MTU minus the overlay's headers with Geneve or
    /// WireGuard.
    pub mtu: Option<u32>,
    /// How pod traffic reaches other nodes (`PLEXUS_ROUTING`: `native`, the default, `geneve`
    /// or `wireguard`; `PLEXUS_GENEVE_PORT`, default 6081; `PLEXUS_WIREGUARD_PORT`, default
    /// 51871).
    pub routing: Routing,
    /// Where `/metrics` and `/healthz` are served (`PLEXUS_METRICS_ADDR`, default
    /// `0.0.0.0:9965`; `off` disables them).
    pub metrics_addr: Option<SocketAddr>,
    /// Log filter (`PLEXUS_LOG_LEVEL`, default `info`), in `tracing` filter syntax.
    pub log_level: String,
    /// Log format (`PLEXUS_LOG_FORMAT`: `text`, the default, or `json`).
    pub log_format: LogFormat,
    /// How often routes and masquerade rules are re-applied without changes
    /// (`PLEXUS_RESYNC_SECONDS`, default 30, at least 5).
    pub resync: Duration,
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
    /// Whether the eBPF flow observer runs (`PLEXUS_FLOWS`, default true).
    pub flows: bool,
    /// Whether network policies are enforced in eBPF (`PLEXUS_POLICY`, default true).
    pub policy: bool,
    /// Who balances Services: plexus with `PLEXUS_SERVICES=true`, kube-proxy otherwise.
    pub service_proxy: ServiceProxy,
    /// The root of the node's cgroup v2 hierarchy, as mounted (`PLEXUS_CGROUP_DIR`).
    pub cgroup_dir: PathBuf,
    /// BGP, on when `PLEXUS_BGP_PEERS` lists peers (`ASN@ADDRESS[:PORT]`, comma-separated),
    /// spoken as AS `PLEXUS_BGP_ASN`.
    pub bgp: Option<Bgp>,
}

impl Config {
    /// Whether plexus balances Services.
    #[must_use]
    pub fn services(&self) -> bool {
        self.service_proxy == ServiceProxy::Plexus
    }

    /// Reads the settings from the process environment.
    ///
    /// # Errors
    ///
    /// Fails when a required variable is missing or any value is invalid.
    pub fn from_env() -> anyhow::Result<Self> {
        Self::from_lookup(|key| std::env::var(key).ok())
    }

    /// Reads the settings through `get`. Empty values count as unset.
    ///
    /// # Errors
    ///
    /// Fails when a required variable is missing or any value is invalid.
    pub fn from_lookup(get: impl Fn(&str) -> Option<String>) -> anyhow::Result<Self> {
        let get = |key: &str| get(key).filter(|v| !v.trim().is_empty());
        let path =
            |key: &str, default: &str| PathBuf::from(get(key).unwrap_or_else(|| default.into()));

        let node_name = get("NODE_NAME").context("NODE_NAME is not set")?;
        let cidr = get("PLEXUS_CLUSTER_CIDR").context("PLEXUS_CLUSTER_CIDR is not set")?;
        let cluster_cidr: Ipv4Net = cidr
            .parse()
            .with_context(|| format!("PLEXUS_CLUSTER_CIDR {cidr:?} is not an IPv4 CIDR"))?;
        if cluster_cidr.trunc() != cluster_cidr {
            bail!("PLEXUS_CLUSTER_CIDR {cidr:?} has host bits set");
        }

        // Switches that are on unless set to false.
        let on = |key: &str| match get(key).as_deref() {
            None | Some("true") => Ok(true),
            Some("false") => Ok(false),
            Some(other) => Err(anyhow::anyhow!("{key} {other:?} must be true or false")),
        };
        let masquerade = on("PLEXUS_MASQUERADE")?;
        let flows = on("PLEXUS_FLOWS")?;
        let policy = on("PLEXUS_POLICY")?;
        let service_proxy = match get("PLEXUS_SERVICES").as_deref() {
            None | Some("false") => ServiceProxy::KubeProxy,
            Some("true") => ServiceProxy::Plexus,
            Some(other) => bail!("PLEXUS_SERVICES {other:?} must be true or false"),
        };

        let mtu = get("PLEXUS_MTU")
            .map(|v| {
                v.parse::<u32>()
                    .ok()
                    .filter(|m| (576..=9216).contains(m))
                    .with_context(|| format!("PLEXUS_MTU {v:?} must be a number from 576 to 9216"))
            })
            .transpose()?;

        let port = |key: &str, default: u16| {
            get(key)
                .map(|v| {
                    v.parse::<u16>()
                        .ok()
                        .filter(|p| *p > 0)
                        .with_context(|| format!("{key} {v:?} must be a port from 1 to 65535"))
                })
                .transpose()
                .map(|p| p.unwrap_or(default))
        };
        let geneve_port = port("PLEXUS_GENEVE_PORT", GENEVE_PORT)?;
        let wireguard_port = port("PLEXUS_WIREGUARD_PORT", WIREGUARD_PORT)?;
        let routing = match get("PLEXUS_ROUTING").as_deref() {
            None | Some("native") => Routing::Native,
            Some("geneve") => Routing::Geneve { port: geneve_port },
            Some("wireguard") => Routing::WireGuard {
                port: wireguard_port,
            },
            Some(other) => bail!("PLEXUS_ROUTING {other:?} must be native, geneve or wireguard"),
        };

        let metrics_addr = match get("PLEXUS_METRICS_ADDR").as_deref() {
            None => Some(SocketAddr::from(([0, 0, 0, 0], 9965))),
            Some("off") => None,
            Some(addr) => Some(addr.parse().with_context(|| {
                format!("PLEXUS_METRICS_ADDR {addr:?} must be HOST:PORT or off")
            })?),
        };

        let log_format = match get("PLEXUS_LOG_FORMAT").as_deref() {
            None | Some("text") => LogFormat::Text,
            Some("json") => LogFormat::Json,
            Some(other) => bail!("PLEXUS_LOG_FORMAT {other:?} must be text or json"),
        };

        let resync = get("PLEXUS_RESYNC_SECONDS")
            .map(|v| {
                v.parse::<u64>().ok().filter(|s| *s >= 5).with_context(|| {
                    format!("PLEXUS_RESYNC_SECONDS {v:?} must be a whole number of at least 5")
                })
            })
            .transpose()?
            .unwrap_or(30);

        Ok(Self {
            node_name,
            cluster_cidr,
            masquerade,
            mtu,
            routing,
            metrics_addr,
            log_level: get("PLEXUS_LOG_LEVEL").unwrap_or_else(|| "info".into()),
            log_format,
            resync: Duration::from_secs(resync),
            socket: path("PLEXUS_SOCKET", plexus_api::DEFAULT_SOCKET),
            state_dir: path("PLEXUS_STATE_DIR", "/var/lib/plexus"),
            cni_bin_dir: path("PLEXUS_CNI_BIN_DIR", "/host/opt/cni/bin"),
            cni_conf_dir: path("PLEXUS_CNI_CONF_DIR", "/host/etc/cni/net.d"),
            plugin: path("PLEXUS_PLUGIN", "/usr/local/bin/plexus-cni"),
            flows,
            policy,
            service_proxy,
            cgroup_dir: path("PLEXUS_CGROUP_DIR", "/host/sys/fs/cgroup"),
            bgp: bgp(&get)?,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;

    fn lookup(vars: &[(&str, &str)]) -> impl Fn(&str) -> Option<String> {
        let mut map: HashMap<String, String> = HashMap::from([
            ("NODE_NAME".into(), "n1".into()),
            ("PLEXUS_CLUSTER_CIDR".into(), "10.244.0.0/16".into()),
        ]);
        for (k, v) in vars {
            map.insert((*k).into(), (*v).into());
        }
        move |k| map.get(k).cloned()
    }

    #[test]
    fn defaults_fill_optional_settings() {
        let c = Config::from_lookup(lookup(&[])).unwrap();
        assert_eq!(c.node_name, "n1");
        assert!(c.masquerade);
        assert_eq!(c.mtu, None);
        assert_eq!(c.routing, Routing::Native);
        assert_eq!(c.metrics_addr, Some("0.0.0.0:9965".parse().unwrap()));
        assert_eq!(c.log_level, "info");
        assert_eq!(c.log_format, LogFormat::Text);
        assert_eq!(c.resync, Duration::from_secs(30));
        assert_eq!(c.socket, PathBuf::from("/var/run/plexus/plexus.sock"));
        assert_eq!(c.cni_conf_dir, PathBuf::from("/host/etc/cni/net.d"));
        assert!(c.flows);
        assert!(c.policy);
        assert_eq!(c.service_proxy, ServiceProxy::KubeProxy);
        assert_eq!(c.cgroup_dir, PathBuf::from("/host/sys/fs/cgroup"));
    }

    #[test]
    fn settings_can_be_changed() {
        let c = Config::from_lookup(lookup(&[
            ("PLEXUS_MASQUERADE", "false"),
            ("PLEXUS_MTU", "1450"),
            ("PLEXUS_METRICS_ADDR", "off"),
            ("PLEXUS_LOG_FORMAT", "json"),
            ("PLEXUS_LOG_LEVEL", "debug"),
            ("PLEXUS_RESYNC_SECONDS", "10"),
            ("PLEXUS_FLOWS", "false"),
            ("PLEXUS_POLICY", "false"),
            ("PLEXUS_SERVICES", "true"),
        ]))
        .unwrap();
        assert!(!c.flows);
        assert!(!c.policy);
        assert_eq!(c.service_proxy, ServiceProxy::Plexus);
        assert!(!c.masquerade);
        assert_eq!(c.mtu, Some(1450));
        assert_eq!(c.metrics_addr, None);
        assert_eq!(c.log_format, LogFormat::Json);
        assert_eq!(c.log_level, "debug");
        assert_eq!(c.resync, Duration::from_secs(10));
        // The port matters only with the overlay.
        assert_eq!(c.routing, Routing::Native);
        let c = Config::from_lookup(lookup(&[("PLEXUS_ROUTING", "geneve")])).unwrap();
        assert_eq!(c.routing, Routing::Geneve { port: GENEVE_PORT });
        assert_eq!(c.routing.name(), "geneve");
        let c = Config::from_lookup(lookup(&[
            ("PLEXUS_ROUTING", "geneve"),
            ("PLEXUS_GENEVE_PORT", "7081"),
        ]))
        .unwrap();
        assert_eq!(c.routing, Routing::Geneve { port: 7081 });
        let c = Config::from_lookup(lookup(&[("PLEXUS_ROUTING", "wireguard")])).unwrap();
        assert_eq!(
            c.routing,
            Routing::WireGuard {
                port: WIREGUARD_PORT
            }
        );
        assert_eq!(c.routing.name(), "wireguard");
        let c = Config::from_lookup(lookup(&[
            ("PLEXUS_ROUTING", "wireguard"),
            ("PLEXUS_WIREGUARD_PORT", "51000"),
        ]))
        .unwrap();
        assert_eq!(c.routing, Routing::WireGuard { port: 51000 });
    }

    #[test]
    fn empty_values_mean_default() {
        let c =
            Config::from_lookup(lookup(&[("PLEXUS_MTU", ""), ("PLEXUS_LOG_FORMAT", " ")])).unwrap();
        assert_eq!(c.mtu, None);
        assert_eq!(c.log_format, LogFormat::Text);
    }

    #[test]
    fn invalid_settings_are_errors() {
        for (key, value) in [
            ("NODE_NAME", ""),
            ("PLEXUS_CLUSTER_CIDR", ""),
            ("PLEXUS_CLUSTER_CIDR", "10.244.0.1/16"),
            ("PLEXUS_CLUSTER_CIDR", "fd00::/64"),
            ("PLEXUS_MASQUERADE", "yes"),
            ("PLEXUS_MTU", "100"),
            ("PLEXUS_MTU", "big"),
            ("PLEXUS_METRICS_ADDR", "9965"),
            ("PLEXUS_LOG_FORMAT", "xml"),
            ("PLEXUS_RESYNC_SECONDS", "1"),
            ("PLEXUS_FLOWS", "maybe"),
            ("PLEXUS_POLICY", "maybe"),
            ("PLEXUS_SERVICES", "maybe"),
            ("PLEXUS_ROUTING", "vxlan"),
            ("PLEXUS_GENEVE_PORT", "0"),
            ("PLEXUS_GENEVE_PORT", "65536"),
            ("PLEXUS_WIREGUARD_PORT", "0"),
            ("PLEXUS_WIREGUARD_PORT", "65536"),
        ] {
            let err = Config::from_lookup(lookup(&[(key, value)])).unwrap_err();
            assert!(err.to_string().contains(key), "{key}={value}: {err}");
        }
    }

    #[test]
    fn bgp_is_off_by_default() {
        let c = Config::from_lookup(lookup(&[])).unwrap();
        assert_eq!(c.bgp, None);
        // The AS alone turns nothing on.
        let c = Config::from_lookup(lookup(&[("PLEXUS_BGP_ASN", "64513")])).unwrap();
        assert_eq!(c.bgp, None);
        let c = Config::from_lookup(lookup(&[
            ("PLEXUS_BGP_ASN", "64513"),
            (
                "PLEXUS_BGP_PEERS",
                "64512@192.0.2.1, 4200000000@192.0.2.2:1179",
            ),
        ]))
        .unwrap();
        assert_eq!(
            c.bgp,
            Some(Bgp {
                asn: 64513,
                peers: vec![
                    BgpPeer {
                        addr: "192.0.2.1:179".parse().unwrap(),
                        asn: 64512
                    },
                    BgpPeer {
                        addr: "192.0.2.2:1179".parse().unwrap(),
                        asn: 4_200_000_000
                    },
                ],
            })
        );
        for (asn, peers) in [
            ("", "64512@192.0.2.1"),
            ("0", "64512@192.0.2.1"),
            ("23456", "64512@192.0.2.1"),
            ("4294967296", "64512@192.0.2.1"),
            ("64513", "192.0.2.1"),
            ("64513", "0@192.0.2.1"),
            ("64513", "23456@192.0.2.1"),
            ("64513", "64512@router"),
            ("64513", "64512@192.0.2.1:0"),
            ("64513", "64512@0.0.0.0"),
            ("64513", "64512@192.0.2.1,64500@192.0.2.1:179"),
        ] {
            let err = Config::from_lookup(lookup(&[
                ("PLEXUS_BGP_ASN", asn),
                ("PLEXUS_BGP_PEERS", peers),
            ]))
            .unwrap_err();
            let which = if ["", "0", "23456", "4294967296"].contains(&asn) {
                "PLEXUS_BGP_ASN"
            } else {
                "PLEXUS_BGP_PEERS"
            };
            assert!(err.to_string().contains(which), "{asn} {peers}: {err}");
        }
    }
}
