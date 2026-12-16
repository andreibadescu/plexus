//! Masquerade: pods talk to anything outside the cluster CIDR with their node's address,
//! because only node addresses are routable outside the cluster. With Service load balancing,
//! traffic from outside that the balancer sends to a backend on another node leaves with the
//! node's address too, so the replies come back through it. With the Geneve overlay, the same
//! table accepts Geneve only from the cluster's nodes. In a dual-stack cluster, the `ip6 plexus`
//! table masquerades pod traffic leaving the IPv6 cluster CIDR the same way.

use std::net::Ipv4Addr;
use std::process::Stdio;

use anyhow::{Context, bail};
use ipnet::{Ipv4Net, Ipv6Net};
use tokio::io::AsyncWriteExt;
use tokio::process::Command;

/// The mark `bpf/services.bpf.c` sets on traffic from outside for a backend on another node.
pub const NODEPORT_MARK: u32 = 0x0040_0000;

/// The first source port such traffic is masqueraded to, up to 65535: above the default
/// `NodePort` range (30000-32767), so a reply is never taken for new traffic to a `NodePort`.
/// The node's own sockets pick ephemeral ports from it too (32768-60999 by default).
pub const FIRST_MASQUERADE_PORT: u16 = 32768;

/// What the `plexus` nftables table holds.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Rules {
    /// Masquerade pod traffic leaving this cluster CIDR.
    pub cluster: Option<Ipv4Net>,
    /// Masquerade IPv6 pod traffic leaving this IPv6 cluster CIDR.
    pub cluster6: Option<Ipv6Net>,
    /// Masquerade traffic from outside the balancer marked for a backend on another node.
    pub nodeports: bool,
    /// With the overlay: accept Geneve on this UDP port only from these node addresses.
    pub overlay: Option<(u16, Vec<Ipv4Addr>)>,
}

/// The nftables ruleset for `rules`. It is applied as one transaction that replaces the whole
/// `plexus` table, so applying it again is harmless.
#[must_use]
pub fn ruleset(rules: &Rules) -> String {
    let mut nat = Vec::new();
    if rules.nodeports {
        nat.push(format!(
            "\t\tmeta l4proto {{ tcp, udp }} meta mark & {NODEPORT_MARK:#010x} == {NODEPORT_MARK:#010x} masquerade to :{FIRST_MASQUERADE_PORT}-65535\n"
        ));
    }
    if let Some(cluster) = rules.cluster {
        nat.push(format!(
            "\t\tip saddr {cluster} ip daddr != {cluster} masquerade\n"
        ));
    }
    let mut chains = Vec::new();
    if !nat.is_empty() {
        chains.push(format!(
            "\tchain postrouting {{\n\t\ttype nat hook postrouting priority srcnat; policy accept;\n{}\t}}\n",
            nat.concat()
        ));
    }
    if let Some((port, nodes)) = &rules.overlay {
        // Packets into the overlay enter the node as if a pod sent them. The rule also matches
        // packets that arrive decapsulated on the overlay device, on purpose: one to the Geneve
        // port would reach the same Geneve socket and be decapsulated again, so a pod on
        // another node could slip in a packet with any source. Its source is a pod address,
        // never a node's, so it is dropped.
        let filter = if nodes.is_empty() {
            format!("\t\tudp dport {port} drop\n")
        } else {
            let nodes: Vec<String> = nodes.iter().map(ToString::to_string).collect();
            format!(
                "\t\tudp dport {port} ip saddr != {{ {} }} drop\n",
                nodes.join(", ")
            )
        };
        chains.push(format!(
            "\tchain input {{\n\t\ttype filter hook input priority filter; policy accept;\n{filter}\t}}\n"
        ));
    }
    let mut chains6 = Vec::new();
    if let Some(cluster6) = rules.cluster6 {
        chains6.push(format!(
            "\tchain postrouting {{\n\t\ttype nat hook postrouting priority srcnat; policy accept;\n\t\tip6 saddr {cluster6} ip6 daddr != {cluster6} masquerade\n\t}}\n"
        ));
    }
    if let Some((port, _)) = &rules.overlay {
        // The Geneve device listens on IPv6 too, and nodes talk over IPv4.
        chains6.push(format!(
            "\tchain input {{\n\t\ttype filter hook input priority filter; policy accept;\n\t\tudp dport {port} drop\n\t}}\n"
        ));
    }
    if chains.is_empty() && chains6.is_empty() {
        return REMOVAL.to_string();
    }
    let ip4 = if chains.is_empty() {
        REMOVAL_IP4.to_string()
    } else {
        format!(
            "table ip plexus\ndelete table ip plexus\ntable ip plexus {{\n{}}}\n",
            chains.concat()
        )
    };
    let ip6 = if chains6.is_empty() {
        REMOVAL_IP6.to_string()
    } else {
        format!(
            "table ip6 plexus\ndelete table ip6 plexus\ntable ip6 plexus {{\n{}}}\n",
            chains6.concat()
        )
    };
    format!("{ip4}{ip6}")
}

/// Removes the `ip plexus` table; harmless if absent.
const REMOVAL_IP4: &str = "table ip plexus\ndelete table ip plexus\n";

/// Removes the `ip6 plexus` table; harmless if absent.
const REMOVAL_IP6: &str = "table ip6 plexus\ndelete table ip6 plexus\n";

/// Removes the `plexus` tables, for when masquerading is turned off; harmless if absent.
pub const REMOVAL: &str =
    "table ip plexus\ndelete table ip plexus\ntable ip6 plexus\ndelete table ip6 plexus\n";

/// Applies `rules`; removes the tables when they hold nothing.
///
/// # Errors
///
/// Fails when `nft` cannot run or rejects the rules.
pub async fn apply(rules: &Rules) -> anyhow::Result<()> {
    let rules = ruleset(rules);
    let mut child = Command::new("nft")
        .args(["-f", "-"])
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .context("running nft")?;
    let mut stdin = child.stdin.take().context("nft stdin")?;
    stdin.write_all(rules.as_bytes()).await?;
    drop(stdin);
    let out = child.wait_with_output().await?;
    if !out.status.success() {
        bail!(
            "nft rejected the plexus table: {}",
            String::from_utf8_lossy(&out.stderr).trim()
        );
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ruleset_masquerades_only_traffic_leaving_the_cluster() {
        let cluster = "10.244.0.0/16".parse().ok();
        let rules = ruleset(&Rules {
            cluster,
            ..Rules::default()
        });
        assert!(rules.starts_with("table ip plexus\ndelete table ip plexus\n"));
        assert!(rules.contains("ip saddr 10.244.0.0/16 ip daddr != 10.244.0.0/16 masquerade"));
        assert!(rules.contains("type nat hook postrouting priority srcnat"));
        assert!(!rules.contains("meta mark") && !rules.contains("chain input"));
        assert!(rules.ends_with(REMOVAL_IP6), "{rules}");
        let both = ruleset(&Rules {
            cluster,
            nodeports: true,
            ..Rules::default()
        });
        assert!(both.contains(
            "meta l4proto { tcp, udp } meta mark & 0x00400000 == 0x00400000 masquerade to :32768-65535"
        ));
        assert!(both.contains("ip saddr 10.244.0.0/16"));
        let nodeports = ruleset(&Rules {
            nodeports: true,
            ..Rules::default()
        });
        assert!(nodeports.contains("meta mark") && !nodeports.contains("ip saddr"));
        assert_eq!(ruleset(&Rules::default()), REMOVAL);
    }

    #[test]
    fn ipv6_pod_traffic_leaving_the_cluster_is_masqueraded() {
        let cluster = "10.244.0.0/16".parse().ok();
        let cluster6 = "fd00:10:244::/56".parse().ok();
        let rules = ruleset(&Rules {
            cluster,
            cluster6,
            ..Rules::default()
        });
        assert!(rules.contains("ip saddr 10.244.0.0/16 ip daddr != 10.244.0.0/16 masquerade"));
        assert!(rules.ends_with(
            "table ip6 plexus\ndelete table ip6 plexus\ntable ip6 plexus {\n\tchain postrouting {\n\t\ttype nat hook postrouting priority srcnat; policy accept;\n\t\tip6 saddr fd00:10:244::/56 ip6 daddr != fd00:10:244::/56 masquerade\n\t}\n}\n"
        ), "{rules}");
        // With Geneve the IPv6 table holds both chains.
        let geneve = ruleset(&Rules {
            cluster,
            cluster6,
            overlay: Some((6081, vec![Ipv4Addr::new(172, 18, 0, 3)])),
            ..Rules::default()
        });
        let ip6 = &geneve[geneve.find("table ip6 plexus {").unwrap()..];
        assert!(
            ip6.contains("ip6 saddr fd00:10:244::/56 ip6 daddr != fd00:10:244::/56 masquerade")
        );
        assert!(ip6.contains("\t\tudp dport 6081 drop\n"), "{geneve}");
        // Without masquerade (and so without either cluster CIDR) or Geneve, both tables go.
        assert_eq!(ruleset(&Rules::default()), REMOVAL);
    }

    #[test]
    fn geneve_is_accepted_only_from_nodes() {
        let nodes = vec![Ipv4Addr::new(172, 18, 0, 3), Ipv4Addr::new(172, 18, 0, 4)];
        let rules = ruleset(&Rules {
            cluster: "10.244.0.0/16".parse().ok(),
            overlay: Some((6081, nodes.clone())),
            ..Rules::default()
        });
        assert!(rules.contains("type filter hook input priority filter; policy accept;"));
        assert!(rules.contains("udp dport 6081 ip saddr != { 172.18.0.3, 172.18.0.4 } drop"));
        assert!(rules.contains("masquerade"));
        assert!(rules.starts_with("table ip plexus\ndelete table ip plexus\n"));
        // Over IPv6 nobody may send into the overlay, and the IPv4 rule names no interface,
        // so it holds for packets decapsulated from the overlay too.
        assert!(rules.ends_with(
            "table ip6 plexus\ndelete table ip6 plexus\ntable ip6 plexus {\n\tchain input {\n\t\ttype filter hook input priority filter; policy accept;\n\t\tudp dport 6081 drop\n\t}\n}\n"
        ));
        assert!(!rules.contains("iifname"));
        // Before the node list is known, nobody may send into the overlay.
        let alone = ruleset(&Rules {
            overlay: Some((7081, Vec::new())),
            ..Rules::default()
        });
        assert!(alone.contains("udp dport 7081 drop") && !alone.contains("postrouting"));
        assert_eq!(alone.matches("udp dport 7081 drop").count(), 2);
        assert!(alone.contains("table ip6 plexus {"));
        // Without the overlay both tables go.
        assert_eq!(ruleset(&Rules::default()), REMOVAL);
        assert!(
            REMOVAL.contains("delete table ip plexus")
                && REMOVAL.contains("delete table ip6 plexus")
        );
    }
}
