//! Masquerade: pods talk to anything outside the cluster CIDR with their node's address,
//! because only node addresses are routable outside the cluster. With Service load balancing,
//! traffic from outside that the balancer sends to a backend on another node leaves with the
//! node's address too, so the replies come back through it.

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

/// The nftables ruleset: masquerade pod traffic leaving `cluster`, and with `nodeports`
/// marked traffic from outside. It is applied as one transaction that replaces the whole
/// `plexus` table, so applying it again is harmless.
#[must_use]
pub fn ruleset(cluster: Option<Ipv4Net>, nodeports: bool) -> String {
    let mut rules = Vec::new();
    if nodeports {
        rules.push(format!(
            "\t\tmeta l4proto {{ tcp, udp }} meta mark & {NODEPORT_MARK:#010x} == {NODEPORT_MARK:#010x} masquerade to :{FIRST_MASQUERADE_PORT}-65535\n"
        ));
    }
    if let Some(cluster) = cluster {
        rules.push(format!(
            "\t\tip saddr {cluster} ip daddr != {cluster} masquerade\n"
        ));
    }
    if rules.is_empty() {
        return REMOVAL.to_string();
    }
    let rules = rules.concat();
    format!(
        "table ip plexus
delete table ip plexus
table ip plexus {{
\tchain postrouting {{
\t\ttype nat hook postrouting priority srcnat; policy accept;
{rules}\t}}
}}
"
    )
}

/// Removes the `plexus` table, for when masquerading is turned off; harmless if absent.
pub const REMOVAL: &str = "table ip plexus\ndelete table ip plexus\n";

/// Applies the masquerade rules for `cluster` and, with `nodeports`, for marked traffic from
/// outside; removes them when there is nothing to masquerade.
///
/// # Errors
///
/// Fails when `nft` cannot run or rejects the rules.
pub async fn apply(cluster: Option<Ipv4Net>, nodeports: bool) -> anyhow::Result<()> {
    let rules = ruleset(cluster, nodeports);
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
            "nft rejected the masquerade rules: {}",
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
        let rules = ruleset(cluster, false);
        assert!(rules.starts_with("table ip plexus\ndelete table ip plexus\n"));
        assert!(rules.contains("ip saddr 10.244.0.0/16 ip daddr != 10.244.0.0/16 masquerade"));
        assert!(rules.contains("type nat hook postrouting priority srcnat"));
        assert!(!rules.contains("meta mark"));
        assert!(rules.starts_with(REMOVAL));
        let both = ruleset(cluster, true);
        assert!(both.contains(
            "meta l4proto { tcp, udp } meta mark & 0x00400000 == 0x00400000 masquerade to :32768-65535"
        ));
        assert!(both.contains("ip saddr 10.244.0.0/16"));
        let nodeports = ruleset(None, true);
        assert!(nodeports.contains("meta mark") && !nodeports.contains("ip saddr"));
        assert_eq!(ruleset(None, false), REMOVAL);
    }
}
