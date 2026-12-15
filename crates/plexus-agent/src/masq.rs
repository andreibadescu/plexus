//! Masquerade: pods talk to anything outside the cluster CIDR with their node's address,
//! because only node addresses are routable outside the cluster. With Service load balancing,
//! traffic from outside that the balancer sends to a backend on another node leaves with the
//! node's address too, so the replies come back through it. With the Geneve overlay, the same
//! table accepts Geneve only from the cluster's nodes.

use std::net::Ipv4Addr;
use std::process::Stdio;

use anyhow::{Context, bail};
use ipnet::Ipv4Net;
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
        // Packets into the overlay enter the node as if a pod sent them.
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
    if chains.is_empty() {
        return REMOVAL.to_string();
    }
    format!(
        "table ip plexus\ndelete table ip plexus\ntable ip plexus {{\n{}}}\n",
        chains.concat()
    )
}

/// Removes the `plexus` table, for when masquerading is turned off; harmless if absent.
pub const REMOVAL: &str = "table ip plexus\ndelete table ip plexus\n";

/// Applies `rules`; removes the table when they hold nothing.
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
        assert!(rules.starts_with(REMOVAL));
        let both = ruleset(&Rules {
            cluster,
            nodeports: true,
            overlay: None,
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
    fn geneve_is_accepted_only_from_nodes() {
        let nodes = vec![Ipv4Addr::new(172, 18, 0, 3), Ipv4Addr::new(172, 18, 0, 4)];
        let rules = ruleset(&Rules {
            cluster: "10.244.0.0/16".parse().ok(),
            nodeports: false,
            overlay: Some((6081, nodes)),
        });
        assert!(rules.contains("type filter hook input priority filter; policy accept;"));
        assert!(rules.contains("udp dport 6081 ip saddr != { 172.18.0.3, 172.18.0.4 } drop"));
        assert!(rules.contains("masquerade"));
        assert!(rules.starts_with(REMOVAL) && rules.ends_with("\t}\n}\n"));
        // Before the node list is known, nobody may send into the overlay.
        let alone = ruleset(&Rules {
            overlay: Some((7081, Vec::new())),
            ..Rules::default()
        });
        assert!(alone.contains("udp dport 7081 drop") && !alone.contains("postrouting"));
    }
}
