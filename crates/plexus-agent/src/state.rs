//! The agent's IPAM state on disk, so pods keep their addresses across agent restarts.

use std::fs;
use std::io::{self, Write};
use std::path::Path;

use anyhow::{Context, bail};
use ipnet::Ipv4Net;
use serde::{Deserialize, Serialize};

use crate::ipam::{Lease, Pool};

#[derive(Debug, Serialize, Deserialize)]
struct Saved {
    pod_cidr: Ipv4Net,
    leases: Vec<Lease>,
}

/// Loads the pool for `cidr` from `path`, or an empty pool if the file does not exist.
/// Returns the leases dropped because they no longer fit.
///
/// # Errors
///
/// Fails when the file exists but cannot be read or decoded. Starting empty instead could
/// hand out addresses running pods still use.
pub fn load(path: &Path, cidr: Ipv4Net) -> anyhow::Result<(Pool, Vec<Lease>)> {
    let bytes = match fs::read(path) {
        Ok(bytes) => bytes,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok((Pool::new(cidr), Vec::new())),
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
            return Ok((Pool::new(cidr), Vec::new()));
        }
        bail!(
            "{} holds {} leases for pod CIDR {}, but this node now has {}; move it aside once no pods use the old addresses",
            path.display(),
            saved.leases.len(),
            saved.pod_cidr,
            cidr
        );
    }
    Ok(Pool::restore(cidr, saved.leases))
}

/// Saves the pool to `path` atomically: a crash leaves either the old or the new file.
///
/// # Errors
///
/// Fails when the file cannot be written.
pub fn save(path: &Path, pool: &Pool) -> io::Result<()> {
    let saved = Saved {
        pod_cidr: pool.cidr(),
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

    #[test]
    fn missing_file_gives_an_empty_pool() {
        let d = dir("missing");
        let (pool, dropped) = load(&d.join("ipam.json"), "10.244.1.0/24".parse().unwrap()).unwrap();
        assert!(pool.leases().is_empty() && dropped.is_empty());
    }

    #[test]
    fn saved_leases_survive_a_reload() {
        let d = dir("roundtrip");
        let path = d.join("ipam.json");
        let cidr = "10.244.1.0/24".parse().unwrap();
        let mut pool = Pool::new(cidr);
        let att = Attachment {
            container_id: "c1".into(),
            ifname: "eth0".into(),
        };
        let ip = pool.allocate(&att, &PodRef::default()).unwrap();
        save(&path, &pool).unwrap();
        let (loaded, _) = load(&path, cidr).unwrap();
        assert_eq!(loaded.lookup(&att), Some(ip));
    }

    #[test]
    fn corrupt_file_is_an_error() {
        let d = dir("corrupt");
        let path = d.join("ipam.json");
        fs::write(&path, b"{not json").unwrap();
        let err = load(&path, "10.244.1.0/24".parse().unwrap()).unwrap_err();
        assert!(err.to_string().contains("corrupt"), "{err}");
    }

    #[test]
    fn changed_cidr_with_leases_is_an_error() {
        let d = dir("cidr");
        let path = d.join("ipam.json");
        let mut pool = Pool::new("10.244.1.0/24".parse().unwrap());
        let att = Attachment {
            container_id: "c1".into(),
            ifname: "eth0".into(),
        };
        pool.allocate(&att, &PodRef::default()).unwrap();
        save(&path, &pool).unwrap();
        assert!(load(&path, "10.244.9.0/24".parse().unwrap()).is_err());
    }
}
