//! `plexus`: the command line for the plexus CNI. It reads every node's agent through the
//! Kubernetes API with your kubeconfig, like kubectl, so it needs no ports or credentials of
//! its own: permission to list nodes and pods and to exec into the agent pods.

mod flows;
mod gather;
mod view;

use std::io::Write;
use std::process::ExitCode;
use std::time::{SystemTime, UNIX_EPOCH};

use anyhow::Context;
use clap::{Parser, Subcommand, ValueEnum};
use kube::config::{KubeConfigOptions, Kubeconfig};
use kube::{Client, Config};
use plexus_api::{Flow, ObserveMessage};
use serde::Serialize;
use tokio::sync::mpsc;

#[derive(Debug, Parser)]
#[command(
    name = "plexus",
    version,
    about = "Status, endpoints, routes, BGP sessions and flows of the plexus CNI"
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
    /// Each node's BGP sessions: peer, AS, state, prefixes announced, last error. Exits 1
    /// unless every session is established.
    Bgp,
    /// Recent flows on every node's pod interfaces, newest last, or new ones with --follow.
    /// Exits 1 if a node's flows could not be read.
    Observe {
        /// Only flows with a pod of this namespace, or this pod, at either end.
        #[arg(value_name = "NAMESPACE[/POD]")]
        selector: Option<String>,
        /// Only flows of this protocol.
        #[arg(long, value_enum)]
        protocol: Option<flows::ProtocolFilter>,
        /// Only flows with this port at either end.
        #[arg(long)]
        port: Option<u16>,
        /// Only flows network policies let through, or only those they dropped.
        #[arg(long, value_enum)]
        verdict: Option<flows::VerdictFilter>,
        /// How many recent flows to show.
        #[arg(long, default_value_t = 20, conflicts_with = "follow")]
        last: usize,
        /// Print new flows as they happen, until interrupted.
        #[arg(short, long)]
        follow: bool,
    },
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
        Command::Bgp => {
            let rows = view::bgp(&nodes, now);
            let code = emit(
                cli.output,
                &rows,
                view::bgp_table(&rows, view::speaks_bgp(&nodes)),
            );
            if rows.iter().all(view::BgpRow::established) {
                code
            } else {
                ExitCode::FAILURE
            }
        }
        Command::Observe {
            selector,
            protocol,
            port,
            verdict,
            last,
            follow,
        } => {
            let filter = flows::Filter::new(selector.as_deref(), *protocol, *port, *verdict);
            observe(cli, &client, &nodes, &filter, *last, *follow).await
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

/// `plexus observe`: recent flows from every node as one table, or new flows as they come.
async fn observe(
    cli: &Cli,
    client: &Client,
    nodes: &[view::NodeAgent],
    filter: &flows::Filter,
    last: usize,
    follow: bool,
) -> ExitCode {
    let pods = flows::pods(nodes);
    let mut failed = false;
    for node in nodes.iter().filter(|n| n.agent_pod.is_none()) {
        warn(&format!("{}: no ready agent, so no flows", node.node));
        failed = true;
    }
    let (sender, mut updates) = mpsc::unbounded_channel();
    gather::observe(client, &cli.namespace, nodes, follow, &sender);
    drop(sender);
    let mut streams = nodes.iter().filter(|n| n.agent_pod.is_some()).count();
    // Nodes whose stream said whether it follows, and how many do.
    let mut answered = std::collections::HashSet::new();
    let mut following = 0;
    let widths = flows::widths(nodes);
    if follow && cli.output == Output::Table {
        print_line(&flows::line(&flows::HEADER.map(String::from), &widths));
    }
    let mut collected: Vec<Flow> = Vec::new();
    while let Some(update) = updates.recv().await {
        let node = match &update {
            gather::FlowUpdate::Message(node, _) | gather::FlowUpdate::Ended(node, _) => {
                node.clone()
            }
        };
        match update {
            gather::FlowUpdate::Message(_, ObserveMessage::Flow(mut flow)) => {
                flows::label(&mut flow, &pods);
                if !filter.matches(&flow) {
                    continue;
                }
                if !follow {
                    collected.push(*flow);
                } else if cli.output == Output::Json {
                    print_line(&serde_json::to_string(&flow).unwrap_or_default());
                } else {
                    print_line(&flows::line(&flows::cells(&flow), &widths));
                }
                continue;
            }
            gather::FlowUpdate::Message(_, ObserveMessage::Following) => following += 1,
            gather::FlowUpdate::Message(node, ObserveMessage::Lost { count }) => {
                warn(&format!(
                    "{node}: {count} flows dropped, the CLI fell behind"
                ));
                continue;
            }
            gather::FlowUpdate::Message(node, ObserveMessage::Error { message }) => {
                warn(&format!("{node}: {message}"));
                failed = true;
            }
            gather::FlowUpdate::Ended(node, failure) => {
                streams -= 1;
                if let Some(failure) = failure {
                    warn(&format!("{node}: {failure}"));
                    failed = true;
                } else if follow && answered.contains(&node) && !failed {
                    warn(&format!("{node}: the agent ended the stream"));
                }
                if streams == 0 {
                    break;
                }
            }
        }
        if follow
            && answered.insert(node)
            && answered.len() == nodes.iter().filter(|n| n.agent_pod.is_some()).count()
        {
            warn(&format!(
                "following flows on {following} nodes; Ctrl-C to stop"
            ));
        }
    }
    if !follow {
        collected.sort_by_key(|f| f.time_ms);
        let skip = collected.len().saturating_sub(last);
        let shown = &collected[skip..];
        let rows: Vec<Vec<String>> = shown.iter().map(flows::cells).collect();
        if emit(cli.output, &shown, view::table(&flows::HEADER, &rows)) != ExitCode::SUCCESS {
            failed = true;
        }
    }
    if failed {
        ExitCode::FAILURE
    } else {
        ExitCode::SUCCESS
    }
}

fn print_line(line: &str) {
    let mut out = std::io::stdout().lock();
    let _ = writeln!(out, "{line}");
    let _ = out.flush();
}

fn warn(message: &str) {
    let _ = writeln!(std::io::stderr(), "plexus: {message}");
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
    fn observe_takes_a_selector_and_filters() {
        let cli = Cli::try_parse_from([
            "plexus",
            "observe",
            "web/client",
            "--protocol",
            "tcp",
            "--port",
            "8080",
            "--verdict",
            "dropped",
            "-f",
        ])
        .unwrap();
        let Command::Observe {
            selector,
            protocol,
            port,
            verdict,
            follow,
            ..
        } = cli.command
        else {
            panic!("not observe")
        };
        assert_eq!(selector.as_deref(), Some("web/client"));
        assert_eq!(protocol, Some(flows::ProtocolFilter::Tcp));
        assert_eq!(port, Some(8080));
        assert_eq!(verdict, Some(flows::VerdictFilter::Dropped));
        assert!(follow);
        assert!(Cli::try_parse_from(["plexus", "observe", "--last", "5", "-f"]).is_err());
    }

    #[test]
    fn cli_definition_is_valid() {
        use clap::CommandFactory;
        Cli::command().debug_assert();
    }
}
