//! `plexus`: the command line for the plexus CNI. It reads every node's agent through the
//! Kubernetes API with your kubeconfig, like kubectl, so it needs no ports or credentials of
//! its own: permission to list nodes and pods and to exec into the agent pods.

mod gather;
mod view;

use std::io::Write;
use std::process::ExitCode;
use std::time::{SystemTime, UNIX_EPOCH};

use anyhow::Context;
use clap::{Parser, Subcommand, ValueEnum};
use kube::config::{KubeConfigOptions, Kubeconfig};
use kube::{Client, Config};
use serde::Serialize;

#[derive(Debug, Parser)]
#[command(
    name = "plexus",
    version,
    about = "Status, endpoints and routes of the plexus CNI"
)]
struct Cli {
    /// The kubeconfig context to use (default: the current one).
    #[arg(long, global = true)]
    context: Option<String>,
    /// The namespace plexus is installed in.
    #[arg(
        long,
        global = true,
        env = "PLEXUS_NAMESPACE",
        default_value = "kube-system"
    )]
    namespace: String,
    /// Output format.
    #[arg(short, long, global = true, value_enum, default_value_t = Output::Table)]
    output: Output,
    #[command(subcommand)]
    command: Command,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
enum Output {
    Table,
    Json,
}

#[derive(Debug, Subcommand)]
enum Command {
    /// Every node's agent: readiness, version, pod CIDR, addresses, routes. Exits 1 if a node
    /// is not fully served.
    Status,
    /// Pods with their address, node and host interface.
    Endpoints {
        /// Only pods in this namespace.
        #[arg(value_name = "NAMESPACE")]
        pod_namespace: Option<String>,
    },
    /// The routes each node keeps to the other nodes' pod CIDRs.
    Routes,
    /// The CLI's version and every agent's.
    Version {
        /// Only the CLI's version, without contacting the cluster.
        #[arg(long)]
        client: bool,
    },
}

#[derive(Debug, Serialize)]
struct Versions {
    client: &'static str,
    agents: Vec<AgentVersion>,
}

#[derive(Debug, Serialize)]
struct AgentVersion {
    node: String,
    version: Option<String>,
}

fn main() -> ExitCode {
    let cli = Cli::parse();
    if let Command::Version { client: true } = cli.command {
        return emit(
            cli.output,
            &env!("CARGO_PKG_VERSION"),
            format!("plexus {}\n", env!("CARGO_PKG_VERSION")),
        );
    }
    let runtime = match tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
    {
        Ok(runtime) => runtime,
        Err(e) => return fail(&anyhow::Error::from(e)),
    };
    match runtime.block_on(run(&cli)) {
        Ok(code) => code,
        Err(e) => fail(&e),
    }
}

async fn run(cli: &Cli) -> anyhow::Result<ExitCode> {
    let config = match &cli.context {
        Some(context) => {
            let options = KubeConfigOptions {
                context: Some(context.clone()),
                ..KubeConfigOptions::default()
            };
            Config::from_custom_kubeconfig(Kubeconfig::read()?, &options).await?
        }
        None => Config::infer().await?,
    };
    let client = Client::try_from(config).context("creating the Kubernetes client")?;
    let nodes = gather::cluster(&client, &cli.namespace).await?;
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs());
    Ok(match &cli.command {
        Command::Status => {
            let rows = view::status(&nodes, now);
            let code = emit(cli.output, &rows, view::status_table(&rows));
            if nodes.iter().all(view::NodeAgent::healthy) {
                code
            } else {
                ExitCode::FAILURE
            }
        }
        Command::Endpoints { pod_namespace } => {
            let rows = view::endpoints(&nodes, pod_namespace.as_deref());
            emit(cli.output, &rows, view::endpoints_table(&rows))
        }
        Command::Routes => {
            let rows = view::routes(&nodes);
            emit(cli.output, &rows, view::routes_table(&rows))
        }
        Command::Version { .. } => {
            let rows = view::status(&nodes, now);
            let versions = Versions {
                client: env!("CARGO_PKG_VERSION"),
                agents: rows
                    .iter()
                    .map(|r| AgentVersion {
                        node: r.node.clone(),
                        version: r.version.clone(),
                    })
                    .collect(),
            };
            let mut text = format!("plexus {}\n\n", env!("CARGO_PKG_VERSION"));
            text.push_str(&view::table(
                &["NODE", "AGENT VERSION"],
                &versions
                    .agents
                    .iter()
                    .map(|a| {
                        vec![
                            a.node.clone(),
                            a.version.clone().unwrap_or_else(|| "-".into()),
                        ]
                    })
                    .collect::<Vec<_>>(),
            ));
            emit(cli.output, &versions, text)
        }
    })
}

fn emit(output: Output, value: &impl Serialize, text: String) -> ExitCode {
    let rendered = match output {
        Output::Table => Ok(text),
        Output::Json => serde_json::to_string_pretty(value).map(|json| json + "\n"),
    };
    match rendered {
        Ok(out) => {
            let _ = std::io::stdout().write_all(out.as_bytes());
            ExitCode::SUCCESS
        }
        Err(e) => fail(&e.into()),
    }
}

fn fail(e: &anyhow::Error) -> ExitCode {
    let _ = writeln!(std::io::stderr(), "plexus: {e:#}");
    ExitCode::FAILURE
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn endpoint_filter_does_not_clash_with_the_install_namespace() {
        let cli =
            Cli::try_parse_from(["plexus", "endpoints", "web", "--namespace", "plexus"]).unwrap();
        assert_eq!(cli.namespace, "plexus");
        assert!(
            matches!(cli.command, Command::Endpoints { pod_namespace: Some(ref ns) } if ns == "web")
        );
        let cli = Cli::try_parse_from(["plexus", "endpoints", "web"]).unwrap();
        assert_eq!(cli.namespace, "kube-system");
    }

    #[test]
    fn cli_definition_is_valid() {
        use clap::CommandFactory;
        Cli::command().debug_assert();
    }
}
