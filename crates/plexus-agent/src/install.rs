//! Installs the plugin binary and the CNI configuration on the node. The runtime reports the
//! node's network as ready once a configuration exists, so it is written last.

use std::fs;
use std::io::{self, Write};
use std::os::unix::fs::PermissionsExt;
use std::path::Path;

/// File name of the CNI configuration; runtimes use the first file in name order.
pub const CONFLIST: &str = "05-plexus.conflist";

/// File name of the plugin in the CNI binary directory; it is the `type` in the configuration.
pub const PLUGIN: &str = "plexus";

/// The CNI network configuration list. `mtu` is left out when unset, so the kernel default
/// applies.
#[must_use]
pub fn conflist(socket: &Path, mtu: Option<u32>) -> String {
    let mut plugin = serde_json::json!({ "type": PLUGIN, "socket": socket });
    if let Some(mtu) = mtu {
        plugin["mtu"] = mtu.into();
    }
    let conf = serde_json::json!({
        "cniVersion": "1.1.0",
        "name": "plexus",
        "plugins": [plugin],
    });
    format!("{conf:#}\n")
}

/// Copies the plugin into `bin_dir` unless an identical copy is there. Returns whether it
/// wrote a new copy.
///
/// # Errors
///
/// Fails when the source cannot be read or the copy cannot be written.
pub fn plugin(source: &Path, bin_dir: &Path) -> io::Result<bool> {
    let bytes = fs::read(source)?;
    let target = bin_dir.join(PLUGIN);
    if fs::read(&target).is_ok_and(|current| current == bytes) {
        return Ok(false);
    }
    write_atomic(&target, &bytes, 0o755)?;
    Ok(true)
}

/// Writes the CNI configuration into `conf_dir`.
///
/// # Errors
///
/// Fails when the file cannot be written.
pub fn config(conf_dir: &Path, socket: &Path, mtu: Option<u32>) -> io::Result<()> {
    write_atomic(
        &conf_dir.join(CONFLIST),
        conflist(socket, mtu).as_bytes(),
        0o644,
    )
}

/// Writes next to the target and renames, so readers never see a partial file. Replacing a
/// running binary this way is safe: processes still running the old one keep its inode.
fn write_atomic(target: &Path, bytes: &[u8], mode: u32) -> io::Result<()> {
    let name = target
        .file_name()
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "target has no file name"))?;
    let tmp = target.with_file_name(format!(".{}.tmp", name.to_string_lossy()));
    let mut file = fs::File::create(&tmp)?;
    file.write_all(bytes)?;
    file.set_permissions(fs::Permissions::from_mode(mode))?;
    file.sync_all()?;
    fs::rename(&tmp, target)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn dir(name: &str) -> std::path::PathBuf {
        let dir =
            std::env::temp_dir().join(format!("plexus-install-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn conflist_names_the_plugin_and_socket() {
        let conf: serde_json::Value =
            serde_json::from_str(&conflist(Path::new("/var/run/plexus/plexus.sock"), None))
                .unwrap();
        assert_eq!(conf["cniVersion"], "1.1.0");
        assert_eq!(conf["plugins"][0]["type"], "plexus");
        assert_eq!(conf["plugins"][0]["socket"], "/var/run/plexus/plexus.sock");
        assert!(conf["plugins"][0].get("mtu").is_none());
        let conf: serde_json::Value =
            serde_json::from_str(&conflist(Path::new("/s.sock"), Some(1450))).unwrap();
        assert_eq!(conf["plugins"][0]["mtu"], 1450);
    }

    #[test]
    fn plugin_is_copied_once_and_executable() {
        let d = dir("plugin");
        let src = d.join("src");
        fs::write(&src, b"binary").unwrap();
        let bin = d.join("bin");
        fs::create_dir(&bin).unwrap();
        assert!(plugin(&src, &bin).unwrap());
        assert!(!plugin(&src, &bin).unwrap());
        let mode = fs::metadata(bin.join(PLUGIN)).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o755);
        fs::write(&src, b"binary v2").unwrap();
        assert!(plugin(&src, &bin).unwrap());
        assert_eq!(fs::read(bin.join(PLUGIN)).unwrap(), b"binary v2");
    }

    #[test]
    fn config_is_written_whole() {
        let d = dir("config");
        config(&d, Path::new("/s.sock"), None).unwrap();
        let names: Vec<_> = fs::read_dir(&d)
            .unwrap()
            .map(|e| e.unwrap().file_name())
            .collect();
        assert_eq!(names, vec![std::ffi::OsString::from(CONFLIST)]);
    }
}
