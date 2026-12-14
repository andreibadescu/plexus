//! Masquerade: pods talk to anything outside the cluster CIDR with their node's address,
//! because only node addresses are routable outside the cluster.

use std::process::Stdio;

use anyhow::{Context, bail};
use ipnet::Ipv4Net;
use tokio::io::AsyncWriteExt;
use tokio::process::Command;

/// The nftables ruleset. It is applied as one transaction that replaces the whole `plexus`
/// table, so applying it again is harmless.
#[must_use]
pub fn ruleset(cluster: Ipv4Net) -> String {
    format!(
        "table ip plexus
delete table ip plexus
table ip plexus {{
\tchain postrouting {{
\t\ttype nat hook postrouting priority srcnat; policy accept;
\t\tip saddr {cluster} ip daddr != {cluster} masquerade
\t}}
}}
"
    )
}

/// Applies the ruleset with `nft`.
///
/// # Errors
///
/// Fails when `nft` cannot run or rejects the ruleset.
pub async fn apply(cluster: Ipv4Net) -> anyhow::Result<()> {
    let mut child = Command::new("nft")
        .args(["-f", "-"])
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .context("running nft")?;
    let mut stdin = child.stdin.take().context("nft stdin")?;
    stdin.write_all(ruleset(cluster).as_bytes()).await?;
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
        let rules = ruleset("10.244.0.0/16".parse().unwrap());
        assert!(rules.starts_with("table ip plexus\ndelete table ip plexus\n"));
        assert!(rules.contains("ip saddr 10.244.0.0/16 ip daddr != 10.244.0.0/16 masquerade"));
        assert!(rules.contains("type nat hook postrouting priority srcnat"));
    }
}
