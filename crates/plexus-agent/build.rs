//! Compiles the eBPF programs (`bpf/datapath.bpf.c` and `bpf/services.bpf.c`) with clang for
//! the little-endian BPF target. The agent embeds the objects. Both supported architectures,
//! amd64 and arm64, are little-endian.

use std::env;
use std::path::PathBuf;
use std::process::Command;

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let out = PathBuf::from(env::var("OUT_DIR")?);
    let manifest = env::var("CARGO_MANIFEST_DIR")?;
    // The kernel's asm/ headers live under the multiarch include directory on Debian.
    let multiarch = Command::new("cc").arg("-print-multiarch").output()?;
    let multiarch = String::from_utf8(multiarch.stdout)?;
    for name in ["datapath", "services"] {
        let source = format!("bpf/{name}.bpf.c");
        println!("cargo:rerun-if-changed={source}");
        let status = Command::new("clang")
            .args(["-O2", "-g", "-Wall", "-Wextra", "-Werror"])
            .args(["-target", "bpfel", "-mcpu=v3"])
            .arg(format!("-fdebug-prefix-map={manifest}=."))
            .arg("-idirafter")
            .arg(format!("/usr/include/{}", multiarch.trim()))
            .args(["-c", &source, "-o"])
            .arg(out.join(format!("{name}.bpf.o")))
            .status()?;
        if !status.success() {
            return Err(format!("clang could not compile {source}").into());
        }
    }
    Ok(())
}
