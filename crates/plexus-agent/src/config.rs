//! Agent settings, read from the environment the `DaemonSet` sets. Every setting has a
//! default except the cluster CIDR; docs/configuration.md lists them.

use std::collections::BTreeMap;
use std::net::{Ipv4Addr, SocketAddr, SocketAddrV4};
use std::path::PathBuf;
use std::time::Duration;

use anyhow::{Context, bail};
use ipnet::{IpNet, Ipv4Net, Ipv6Net};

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

/// A BGP peer: where to connect, the AS it must speak as and the nodes that peer with it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BgpPeer {
    /// Its address and TCP port (179 unless set).
    pub addr: SocketAddrV4,
    /// Its AS number.
    pub asn: u32,
    /// The labels a node needs, with these values, to peer with it; empty: every node.
    pub node_selector: BTreeMap<String, String>,
}

impl BgpPeer {
    /// Whether a node with `labels` peers with this router: it has every label of the
    /// selector with the same value.
    #[must_use]
    pub fn selects(&self, labels: &BTreeMap<String, String>) -> bool {
        self.node_selector
            .iter()
            .all(|(key, value)| labels.get(key) == Some(value))
    }
}

/// BGP settings: the node announces its pod CIDR and Service addresses to these peers.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Bgp {
    /// The AS every node speaks as.
    pub asn: u32,
    /// The routers nodes peer with, each for the nodes its selector chooses.
    pub peers: Vec<BgpPeer>,
    /// The blocks whose Service external and load-balancer IPs nodes announce; empty: none.
    pub service_ips: Vec<Ipv4Net>,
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

/// Whether `text` is the name part of a label key, or a non-empty label value: at most 63
/// letters, digits, `-`, `_` and `.`, starting and ending with a letter or digit.
fn label_name(text: &str) -> bool {
    let edge = |c: Option<char>| c.is_some_and(|c| c.is_ascii_alphanumeric());
    text.len() <= 63
        && edge(text.chars().next())
        && edge(text.chars().last())
        && text
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'))
}

/// Whether `text` is a label key: a name, optionally after a DNS subdomain prefix and `/`.
fn label_key(text: &str) -> bool {
    match text.split_once('/') {
        None => label_name(text),
        Some((prefix, name)) => {
            label_name(name)
                && prefix.len() <= 253
                && prefix.split('.').all(|part| {
                    label_name(part)
                        && part
                            .chars()
                            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-')
                })
        }
    }
}

/// Parses a peer's node selector: `KEY=VALUE` terms, each after a `;`.
fn node_selector<'a>(
    item: &str,
    terms: impl Iterator<Item = &'a str>,
) -> Result<BTreeMap<String, String>, String> {
    let mut selector = BTreeMap::new();
    for term in terms.map(str::trim) {
        let (key, value) = term
            .split_once('=')
            .ok_or_else(|| format!("{item:?}: {term:?} is not KEY=VALUE"))?;
        if !label_key(key) {
            return Err(format!("{item:?}: {key:?} is not a label key"));
        }
        if !value.is_empty() && !label_name(value) {
            return Err(format!("{item:?}: {value:?} is not a label value"));
        }
        if selector
            .insert(key.to_string(), value.to_string())
            .is_some()
        {
            return Err(format!("{item:?}: the label {key} is listed twice"));
        }
    }
    Ok(selector)
}

/// Parses `ASN@ADDRESS[:PORT][;KEY=VALUE...]`, comma-separated.
fn bgp_peers(text: &str) -> Result<Vec<BgpPeer>, String> {
    let mut peers: Vec<BgpPeer> = Vec::new();
    for item in text.split(',').map(str::trim).filter(|i| !i.is_empty()) {
        let mut parts = item.split(';');
        let peer = parts.next().unwrap_or_default().trim();
        let node_selector = node_selector(item, parts)?;
        let (number, address) = peer
            .split_once('@')
            .ok_or_else(|| format!("{item:?} is not ASN@ADDRESS[:PORT][;KEY=VALUE...]"))?;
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
        peers.push(BgpPeer {
            addr,
            asn,
            node_selector,
        });
    }
    Ok(peers)
}

/// Parses the Service address blocks: IPv4 CIDRs, comma-separated, without host bits and
/// outside the cluster CIDR, whose addresses are pods'.
fn service_ips(text: &str, cluster: Ipv4Net) -> Result<Vec<Ipv4Net>, String> {
    let mut blocks: Vec<Ipv4Net> = Vec::new();
    for item in text.split(',').map(str::trim).filter(|i| !i.is_empty()) {
        let block: Ipv4Net = item
            .parse()
            .map_err(|_| format!("{item:?} is not an IPv4 CIDR"))?;
        if block.trunc() != block {
            return Err(format!("{item:?} has host bits set"));
        }
        if block.contains(&cluster.network()) || cluster.contains(&block.network()) {
            return Err(format!(
                "{block} overlaps the cluster CIDR {cluster}, whose addresses are pods'"
            ));
        }
        if !blocks.contains(&block) {
            blocks.push(block);
        }
    }
    Ok(blocks)
}

/// The BGP settings: on when `PLEXUS_BGP_PEERS` lists peers, which need `PLEXUS_BGP_ASN`.
fn bgp(get: &impl Fn(&str) -> Option<String>, cluster: Ipv4Net) -> anyhow::Result<Option<Bgp>> {
    let blocks = get("PLEXUS_BGP_SERVICE_IPS")
        .map(|text| {
            service_ips(&text, cluster).map_err(|e| anyhow::anyhow!("PLEXUS_BGP_SERVICE_IPS: {e}"))
        })
        .transpose()?
        .unwrap_or_default();
    let peers = get("PLEXUS_BGP_PEERS")
        .map(|text| bgp_peers(&text).map_err(|e| anyhow::anyhow!("PLEXUS_BGP_PEERS: {e}")))
        .transpose()?
        .unwrap_or_default();
    if peers.is_empty() {
        if !blocks.is_empty() {
            bail!("PLEXUS_BGP_SERVICE_IPS needs PLEXUS_BGP_PEERS: there is no one to announce to");
        }
        return Ok(None);
    }
    let local = get("PLEXUS_BGP_ASN")
        .context("PLEXUS_BGP_ASN is not set; BGP peers need the AS the nodes speak as")?;
    let asn = asn(&local).with_context(|| {
        format!("PLEXUS_BGP_ASN {local:?} must be a number from 1 to 4294967295 other than 23456")
    })?;
    Ok(Some(Bgp {
        asn,
        peers,
        service_ips: blocks,
    }))
}

/// The longest IPv6 cluster CIDR prefix: every node's IPv6 pod CIDR comes from it.
const MAX_IPV6_PREFIX: u8 = 112;

/// Parses `PLEXUS_CLUSTER_CIDR`: an IPv4 CIDR and optionally an IPv6 CIDR, comma-separated in
/// either order, as the controller manager's `--cluster-cidr`.
fn cluster_cidrs(text: &str) -> anyhow::Result<(Ipv4Net, Option<Ipv6Net>)> {
    let mut v4 = None;
    let mut v6 = None;
    for item in text.split(',').map(str::trim) {
        let cidr: IpNet = item
            .parse()
            .with_context(|| format!("PLEXUS_CLUSTER_CIDR {text:?}: {item:?} is not a CIDR"))?;
        if cidr.trunc() != cidr {
            bail!("PLEXUS_CLUSTER_CIDR {text:?}: {item:?} has host bits set");
        }
        match cidr {
            IpNet::V4(net) if v4.is_none() => v4 = Some(net),
            IpNet::V6(net) if v6.is_none() => {
                if net.prefix_len() > MAX_IPV6_PREFIX {
                    bail!(
                        "PLEXUS_CLUSTER_CIDR {text:?}: {item:?} is longer than /{MAX_IPV6_PREFIX}"
                    );
                }
                v6 = Some(net);
            }
            _ => bail!("PLEXUS_CLUSTER_CIDR {text:?} has two CIDRs of one family"),
        }
    }
    let v4 = v4.with_context(|| {
        format!("PLEXUS_CLUSTER_CIDR {text:?} has no IPv4 CIDR, which plexus needs")
    })?;
    Ok((v4, v6))
}

/// Checks the settings an IPv6 cluster CIDR cannot run with. The eBPF programs pass IPv6
/// untouched, so neither network policy nor plexus' Services would cover pods' IPv6 traffic.
fn dual_stack(policy: bool, service_proxy: ServiceProxy, mtu: Option<u32>) -> anyhow::Result<()> {
    if policy {
        bail!(
            "PLEXUS_CLUSTER_CIDR with an IPv6 CIDR needs PLEXUS_POLICY=false: network policies are not enforced on IPv6 yet"
        );
    }
    if service_proxy == ServiceProxy::Plexus {
        bail!(
            "PLEXUS_CLUSTER_CIDR with an IPv6 CIDR needs PLEXUS_SERVICES=false: plexus does not balance IPv6 Services yet, kube-proxy does"
        );
    }
    if let Some(mtu) = mtu.filter(|m| *m < 1280) {
        bail!("PLEXUS_MTU {mtu} is below 1280, which IPv6 needs with an IPv6 PLEXUS_CLUSTER_CIDR");
    }
    Ok(())
}

/// Agent settings.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Config {
    /// This node's name (`NODE_NAME`, from the downward API).
    pub node_name: String,
    /// The IPv4 CIDR all IPv4 pod CIDRs come from (`PLEXUS_CLUSTER_CIDR`); traffic leaving it is
    /// masqueraded.
    pub cluster_cidr: Ipv4Net,
    /// The IPv6 CIDR all IPv6 pod CIDRs come from, in a dual-stack cluster: the second CIDR of
    /// `PLEXUS_CLUSTER_CIDR`. Traffic leaving it is masqueraded.
    pub cluster_cidr6: Option<Ipv6Net>,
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
    /// BGP, on when `PLEXUS_BGP_PEERS` lists peers (`ASN@ADDRESS[:PORT][;KEY=VALUE...]`,
    /// comma-separated), spoken as AS `PLEXUS_BGP_ASN`, announcing the Service addresses
    /// inside `PLEXUS_BGP_SERVICE_IPS` (CIDRs, comma-separated).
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
        let (cluster_cidr, cluster_cidr6) = cluster_cidrs(&cidr)?;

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

        if cluster_cidr6.is_some() {
            dual_stack(policy, service_proxy, mtu)?;
        }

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
            cluster_cidr6,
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
            bgp: bgp(&get, cluster_cidr)?,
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
    fn dual_stack_cluster_cidrs_are_checked() {
        let c = Config::from_lookup(lookup(&[])).unwrap();
        assert_eq!(c.cluster_cidr6, None);
        let dual = [("PLEXUS_POLICY", "false")];
        for text in [
            "10.244.0.0/16,fd00:10:244::/56",
            "fd00:10:244::/56, 10.244.0.0/16",
        ] {
            let c = Config::from_lookup(lookup(&[dual[0], ("PLEXUS_CLUSTER_CIDR", text)])).unwrap();
            assert_eq!(
                c.cluster_cidr,
                "10.244.0.0/16".parse::<Ipv4Net>().unwrap(),
                "{text}"
            );
            assert_eq!(
                c.cluster_cidr6,
                Some("fd00:10:244::/56".parse().unwrap()),
                "{text}"
            );
        }
        let c = Config::from_lookup(lookup(&[
            dual[0],
            ("PLEXUS_CLUSTER_CIDR", "10.244.0.0/16,fd00:10:244::/56"),
            ("PLEXUS_MTU", "1280"),
            ("PLEXUS_SERVICES", "false"),
        ]))
        .unwrap();
        assert_eq!(c.mtu, Some(1280));
        for (vars, key) in [
            (
                vec![("PLEXUS_CLUSTER_CIDR", "10.244.0.0/16,10.245.0.0/16")],
                "PLEXUS_CLUSTER_CIDR",
            ),
            (
                vec![("PLEXUS_CLUSTER_CIDR", "10.244.0.0/16,fd00::/56,fd01::/56")],
                "PLEXUS_CLUSTER_CIDR",
            ),
            (
                vec![("PLEXUS_CLUSTER_CIDR", "fd00:10:244::/56")],
                "PLEXUS_CLUSTER_CIDR",
            ),
            (
                vec![("PLEXUS_CLUSTER_CIDR", "10.244.0.0/16,fd00:10:244::1/56")],
                "PLEXUS_CLUSTER_CIDR",
            ),
            (
                vec![("PLEXUS_CLUSTER_CIDR", "10.244.0.0/16,fd00::/120")],
                "PLEXUS_CLUSTER_CIDR",
            ),
            (
                vec![("PLEXUS_CLUSTER_CIDR", "10.244.0.0/16;fd00::/56")],
                "PLEXUS_CLUSTER_CIDR",
            ),
            (
                vec![("PLEXUS_CLUSTER_CIDR", "10.244.0.0/16,fd00::/56")],
                "PLEXUS_POLICY",
            ),
            (
                vec![
                    ("PLEXUS_CLUSTER_CIDR", "10.244.0.0/16,fd00::/56"),
                    dual[0],
                    ("PLEXUS_SERVICES", "true"),
                ],
                "PLEXUS_SERVICES",
            ),
            (
                vec![
                    ("PLEXUS_CLUSTER_CIDR", "10.244.0.0/16,fd00::/56"),
                    dual[0],
                    ("PLEXUS_MTU", "1200"),
                ],
                "PLEXUS_MTU",
            ),
        ] {
            let err = Config::from_lookup(lookup(&vars)).unwrap_err();
            assert!(err.to_string().contains(key), "{vars:?}: {err}");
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
        let peer = |addr: &str, asn, selector: &[(&str, &str)]| BgpPeer {
            addr: addr.parse().unwrap(),
            asn,
            node_selector: selector
                .iter()
                .map(|(k, v)| ((*k).to_string(), (*v).to_string()))
                .collect(),
        };
        assert_eq!(
            c.bgp,
            Some(Bgp {
                asn: 64513,
                peers: vec![
                    peer("192.0.2.1:179", 64512, &[]),
                    peer("192.0.2.2:1179", 4_200_000_000, &[]),
                ],
                service_ips: Vec::new(),
            })
        );
        let bgp = c.bgp.unwrap();
        let labels = BTreeMap::from([("rack".to_string(), "a".to_string())]);
        assert!(
            bgp.peers
                .iter()
                .all(|p| p.selects(&BTreeMap::new()) && p.selects(&labels))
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
            ("64513", "64512@192.0.2.1,64500@192.0.2.1;rack=b"),
            ("64513", "64512@192.0.2.1;rack"),
            ("64513", "64512@192.0.2.1;=a"),
            ("64513", "64512@192.0.2.1;-rack=a"),
            ("64513", "64512@192.0.2.1;Example.com/rack=a"),
            ("64513", "64512@192.0.2.1;example.com/=a"),
            ("64513", "64512@192.0.2.1;rack=a b"),
            ("64513", "64512@192.0.2.1;rack=a=b"),
            ("64513", "64512@192.0.2.1;rack=a;rack=b"),
            ("64513", "64512@192.0.2.1;rack=a-"),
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

    #[test]
    fn bgp_peers_have_node_selectors() {
        let peer = |addr: &str, asn, selector: &[(&str, &str)]| BgpPeer {
            addr: addr.parse().unwrap(),
            asn,
            node_selector: selector
                .iter()
                .map(|(k, v)| ((*k).to_string(), (*v).to_string()))
                .collect(),
        };
        // Node selectors: labels with prefixes, an empty value, spaces around terms.
        let c = Config::from_lookup(lookup(&[
            ("PLEXUS_BGP_ASN", "64513"),
            (
                "PLEXUS_BGP_PEERS",
                "64512@192.0.2.1;topology.kubernetes.io/zone=z1; rack=a,64512@192.0.2.2:1179;edge=",
            ),
        ]))
        .unwrap();
        let peers = c.bgp.unwrap().peers;
        assert_eq!(
            peers,
            vec![
                peer(
                    "192.0.2.1:179",
                    64512,
                    &[("rack", "a"), ("topology.kubernetes.io/zone", "z1")]
                ),
                peer("192.0.2.2:1179", 64512, &[("edge", "")]),
            ]
        );
        let node = |pairs: &[(&str, &str)]| {
            pairs
                .iter()
                .map(|(k, v)| ((*k).to_string(), (*v).to_string()))
                .collect::<BTreeMap<_, _>>()
        };
        assert!(!peers[0].selects(&node(&[("rack", "a")])));
        assert!(!peers[0].selects(&node(&[
            ("rack", "b"),
            ("topology.kubernetes.io/zone", "z1")
        ])));
        assert!(peers[0].selects(&node(&[
            ("rack", "a"),
            ("topology.kubernetes.io/zone", "z1"),
            ("other", "x")
        ])));
        assert!(peers[1].selects(&node(&[("edge", "")])));
        assert!(!peers[1].selects(&node(&[("edge", "yes")])));
        assert!(!peers[1].selects(&node(&[])));
    }

    #[test]
    fn service_address_blocks_are_checked() {
        let peers = ("PLEXUS_BGP_PEERS", "64512@192.0.2.1");
        let asn = ("PLEXUS_BGP_ASN", "64513");
        let c = Config::from_lookup(lookup(&[asn, peers])).unwrap();
        assert_eq!(c.bgp.unwrap().service_ips, Vec::<Ipv4Net>::new());
        let c = Config::from_lookup(lookup(&[
            asn,
            peers,
            (
                "PLEXUS_BGP_SERVICE_IPS",
                "198.51.100.0/24, 203.0.113.0/28,198.51.100.0/24",
            ),
        ]))
        .unwrap();
        assert_eq!(
            c.bgp.unwrap().service_ips,
            vec![
                "198.51.100.0/24".parse::<Ipv4Net>().unwrap(),
                "203.0.113.0/28".parse().unwrap()
            ]
        );
        for blocks in [
            "198.51.100.0",
            "198.51.100.1/24",
            "10.244.0.0/16",
            "10.244.7.0/24",
            "10.0.0.0/8",
            "0.0.0.0/0",
            "fd00::/64",
        ] {
            let err =
                Config::from_lookup(lookup(&[asn, peers, ("PLEXUS_BGP_SERVICE_IPS", blocks)]))
                    .unwrap_err();
            assert!(
                err.to_string().contains("PLEXUS_BGP_SERVICE_IPS"),
                "{blocks}: {err}"
            );
        }
        let err = Config::from_lookup(lookup(&[
            asn,
            ("PLEXUS_BGP_SERVICE_IPS", "198.51.100.0/24"),
        ]))
        .unwrap_err();
        assert!(
            err.to_string()
                .contains("PLEXUS_BGP_SERVICE_IPS needs PLEXUS_BGP_PEERS"),
            "{err}"
        );
    }
}
