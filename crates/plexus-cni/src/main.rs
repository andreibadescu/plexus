//! Entry point of the plexus CNI plugin.

use std::io::{Read, Write};
use std::process::ExitCode;

fn main() -> ExitCode {
    let command = std::env::var("CNI_COMMAND").ok();
    let mut stdin = Vec::new();
    let result = match std::io::stdin().read_to_end(&mut stdin) {
        Ok(_) => plexus_cni::run(command.as_deref(), &stdin),
        Err(e) => Err(plexus_cni::CniError::new(
            plexus_cni::ErrorCode::DecodingFailure,
            "cannot read stdin",
        )
        .with_details(e.to_string())),
    };
    let (out, status) = match result {
        Ok(out) => (out, ExitCode::SUCCESS),
        Err(err) => (
            plexus_cni::to_json(&err).unwrap_or_default(),
            ExitCode::FAILURE,
        ),
    };
    // The runtime reads the result or error from stdout; nothing useful remains if that fails.
    let _ = writeln!(std::io::stdout(), "{out}");
    status
}
