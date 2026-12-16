//! The agent's IPAM state on disk, so pods keep their addresses across agent restarts.

use std::fs;
use std::io::{self, Write};
use std::path::Path;

use anyhow::{Context, bail};
use ipnet::{Ipv4Net, Ipv6Net};
use serde::{Deserialize, Serialize};

use crate::ipam::{Dropped, Lease, Pool};

#[derive(Debug, Serialize, Deserialize)]
struct Saved {
    pod_cidr: Ipv4Net,
    /// The IPv6 pod CIDR, in a dual-stack cluster. Older agents ignore it and the leases'
    /// IPv6 addresses.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pod_cidr6: Option<Ipv6Net>,
    leases: Vec<Lease>,
}

/// Loads the pool for `cidr` and `cidr6` from `path`, or an empty pool if the file does not
/// exist. Returns the leases, or their IPv6 addresses, dropped because they no longer fit.
///
/// # Errors
///
/// Fails when the file exists but cannot be read or decoded. Starting empty instead could
/// hand out addresses running pods still use.
pub fn load(
    path: &Path,
    cidr: Ipv4Net,
    cidr6: Option<Ipv6Net>,
) -> anyhow::Result<(Pool, Vec<Dropped>)> {
    let bytes = match fs::read(path) {
        Ok(bytes) => bytes,
        Err(e) if e.kind() == io::ErrorKind::NotFound => {
            return Ok((Pool::new(cidr, cidr6), Vec::new()));
        }
        Err(e) => return Err(e).with_context(|| format!("reading {}", path.display())),
    };
    let saved: Saved = serde_json::from_slice(&bytes).with_context(|| {
        format!(
            "{} is corrupt; move it aside to start with an empty pool once no pods use its addresses",
            path.display()
        )
    })?;
    if saved.pod_cidr.trunc() != cidr.trunc() {
        if saved.leases.is_empty() {
            return Ok((Pool::new(cidr, cidr6), Vec::new()));
        }
        bail!(
            "{} holds {} leases for pod CIDR {}, but this node now has {}; move it aside once no pods use the old addresses",
            path.display(),
            saved.leases.len(),
            saved.pod_cidr,
            cidr
        );
    }
    let held6 = saved.leases.iter().filter(|l| l.ip6.is_some()).count();
    if held6 > 0 && saved.pod_cidr6.map(|c| c.trunc()) != cidr6.map(|c| c.trunc()) {
        let show = |c: Option<Ipv6Net>| c.map_or_else(|| "none".to_string(), |c| c.to_string());
        bail!(
            "{} holds {held6} IPv6 leases for IPv6 pod CIDR {}, but this node now has {}; move it aside once no pods use the old addresses",
            path.display(),
            show(saved.pod_cidr6),
            show(cidr6)
        );
    }
    Ok(Pool::restore(cidr, cidr6, saved.leases))
}

/// Saves the pool to `path` atomically: a crash leaves either the old or the new file.
///
/// # Errors
///
/// Fails when the file cannot be written.
pub fn save(path: &Path, pool: &Pool) -> io::Result<()> {
    let saved = Saved {
        pod_cidr: pool.cidr(),
        pod_cidr6: pool.cidr6(),
        leases: pool.leases(),
    };
    let tmp = path.with_extension("tmp");
    let mut file = fs::File::create(&tmp)?;
    file.write_all(&serde_json::to_vec_pretty(&saved)?)?;
    file.sync_all()?;
    fs::rename(&tmp, path)
}

#[cfg(test)]
mod tests {
    use super::*;
    use plexus_api::{Attachment, PodRef};

    fn dir(name: &str) -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!("plexus-state-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn att(id: &str) -> Attachment {
        Attachment {
            container_id: id.into(),
            ifname: "eth0".into(),
        }
    }

    fn cidr() -> Ipv4Net {
        "10.244.1.0/24".parse().unwrap()
    }

    fn cidr6() -> Option<Ipv6Net> {
        "fd00:10:244:1::/64".parse().ok()
    }

    #[test]
    fn missing_file_gives_an_empty_pool() {
        let d = dir("missing");
        let (pool, dropped) = load(&d.join("ipam.json"), cidr(), cidr6()).unwrap();
        assert!(pool.leases().is_empty() && dropped.is_empty());
        assert_eq!(pool.cidr6(), cidr6());
    }

    #[test]
    fn saved_leases_survive_a_reload() {
        let d = dir("roundtrip");
        let path = d.join("ipam.json");
        let mut pool = Pool::new(cidr(), None);
        let lease = pool.allocate(&att("c1"), &PodRef::default()).unwrap();
        save(&path, &pool).unwrap();
        // Single stack, the file reads as older agents wrote and read it.
        let text = fs::read_to_string(&path).unwrap();
        assert!(
            !text.contains("pod_cidr6") && !text.contains("ip6"),
            "{text}"
        );
        let (loaded, _) = load(&path, cidr(), None).unwrap();
        assert_eq!(loaded.lookup(&att("c1")), Some(&lease));
    }

    #[test]
    fn dual_stack_leases_survive_a_reload() {
        let d = dir("dual");
        let path = d.join("ipam.json");
        let mut pool = Pool::new(cidr(), cidr6());
        let lease = pool.allocate(&att("c1"), &PodRef::default()).unwrap();
        save(&path, &pool).unwrap();
        let text = fs::read_to_string(&path).unwrap();
        assert!(
            text.contains(r#""pod_cidr6": "fd00:10:244:1::/64""#)
                && text.contains(r#""ip6": "fd00:10:244:1::2""#),
            "{text}"
        );
        let (loaded, dropped) = load(&path, cidr(), cidr6()).unwrap();
        assert_eq!(dropped, []);
        assert_eq!(loaded.lookup(&att("c1")), Some(&lease));
    }

    #[test]
    fn saved_ipv6_leases_are_checked() {
        let d = dir("checked");
        let path = d.join("ipam.json");
        // A file an agent before IPv6 wrote loads with its IPv4 leases; new pods get both.
        fs::write(
            &path,
            r#"{"pod_cidr":"10.244.1.0/24","leases":[{"ip":"10.244.1.7","attachment":{"container_id":"old","ifname":"eth0"},"pod":{"namespace":"ns","name":"p","uid":"u"}}]}"#,
        )
        .unwrap();
        let (mut pool, dropped) = load(&path, cidr(), cidr6()).unwrap();
        assert_eq!(dropped, []);
        assert_eq!(pool.lookup(&att("old")).unwrap().ip6, None);
        assert!(
            pool.allocate(&att("new"), &PodRef::default())
                .unwrap()
                .ip6
                .is_some()
        );
        // Leases with IPv6 addresses outside the range, reserved or held twice lose them.
        fs::write(
            &path,
            r#"{"pod_cidr":"10.244.1.0/24","pod_cidr6":"fd00:10:244:1::/64","leases":[
                {"ip":"10.244.1.7","ip6":"fd00:10:244:1::7","attachment":{"container_id":"a","ifname":"eth0"},"pod":{"namespace":"","name":"","uid":""}},
                {"ip":"10.244.1.8","ip6":"fd00:10:244:9::8","attachment":{"container_id":"b","ifname":"eth0"},"pod":{"namespace":"","name":"","uid":""}},
                {"ip":"10.244.1.9","ip6":"fd00:10:244:1::","attachment":{"container_id":"c","ifname":"eth0"},"pod":{"namespace":"","name":"","uid":""}},
                {"ip":"10.244.1.10","ip6":"fd00:10:244:1::7","attachment":{"container_id":"d","ifname":"eth0"},"pod":{"namespace":"","name":"","uid":""}}]}"#,
        )
        .unwrap();
        let (pool, dropped) = load(&path, cidr(), cidr6()).unwrap();
        let ids: Vec<&str> = dropped
            .iter()
            .filter(|d| d.only_ip6)
            .map(|d| d.lease.attachment.container_id.as_str())
            .collect();
        assert_eq!(ids, ["b", "c", "d"]);
        assert_eq!(pool.allocated(), 4);
        assert_eq!(pool.leases().iter().filter(|l| l.ip6.is_some()).count(), 1);
    }

    #[test]
    fn changed_ipv6_cidr_with_ipv6_leases_is_an_error() {
        let d = dir("cidr6");
        let path = d.join("ipam.json");
        let mut pool = Pool::new(cidr(), cidr6());
        pool.allocate(&att("c1"), &PodRef::default()).unwrap();
        save(&path, &pool).unwrap();
        for other in [Some("fd00:10:244:9::/64".parse().unwrap()), None] {
            let err = load(&path, cidr(), other).unwrap_err().to_string();
            assert!(
                err.contains("ipam.json")
                    && err.contains("1 IPv6 leases for IPv6 pod CIDR fd00:10:244:1::/64"),
                "{err}"
            );
        }
        // Without IPv6 leases, a changed IPv6 range is harmless.
        let empty = Pool::new(cidr(), cidr6());
        save(&path, &empty).unwrap();
        assert!(load(&path, cidr(), Some("fd00:10:244:9::/64".parse().unwrap())).is_ok());
    }

    #[test]
    fn corrupt_file_is_an_error() {
        let d = dir("corrupt");
        let path = d.join("ipam.json");
        fs::write(&path, b"{not json").unwrap();
        let err = load(&path, cidr(), None).unwrap_err();
        assert!(err.to_string().contains("corrupt"), "{err}");
    }

    #[test]
    fn changed_cidr_with_leases_is_an_error() {
        let d = dir("cidr");
        let path = d.join("ipam.json");
        let mut pool = Pool::new(cidr(), None);
        pool.allocate(&att("c1"), &PodRef::default()).unwrap();
        save(&path, &pool).unwrap();
        assert!(load(&path, "10.244.9.0/24".parse().unwrap(), None).is_err());
    }
}
