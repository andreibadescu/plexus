//! Entry point of the plexus CNI plugin.

use std::io::{Read, Write};
use std::process::ExitCode;

use plexus_cni::{CniError, Env, ErrorCode};

fn main() -> ExitCode {
    // Runtimes pass everything through the environment; an argument means a person ran it.
    if std::env::args().nth(1).as_deref() == Some("--version") {
        let _ = writeln!(
            std::io::stdout(),
            "plexus-cni {}",
            env!("CARGO_PKG_VERSION")
        );
        return ExitCode::SUCCESS;
    }
    let env = Env::from_lookup(|key| std::env::var(key).ok());
    let mut stdin = Vec::new();
    let result = match std::io::stdin().read_to_end(&mut stdin) {
        Ok(_) => plexus_cni::run(&env, &stdin),
        Err(e) => Err(
            CniError::new(ErrorCode::DecodingFailure, "cannot read stdin")
                .with_details(e.to_string()),
        ),
    };
    let (out, status) = match result {
        Ok(out) => (out, ExitCode::SUCCESS),
        Err(err) => (plexus_cni::to_json(&err).ok(), ExitCode::FAILURE),
    };
    if let Some(out) = out {
        // The runtime reads the result or error from stdout; nothing useful remains if that fails.
        let _ = writeln!(std::io::stdout(), "{out}");
    }
    status
}
