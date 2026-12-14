//! Entry point of the plexus agent.

use std::fs::DirBuilder;
use std::os::unix::fs::{DirBuilderExt, PermissionsExt};
use std::path::Path;
use std::process::ExitCode;
use std::sync::Arc;
use std::time::Duration;

use anyhow::Context;
use futures::StreamExt;
use ipnet::Ipv4Net;
use k8s_openapi::api::core::v1::Node;
use kube::runtime::{WatchStreamExt, reflector, watcher};
use kube::{Api, Client};
use plexus_agent::config::Config;
use plexus_agent::server::{self, Shared};
use plexus_agent::{install, masq, routes, state};
use tokio::net::UnixListener;
use tokio::signal::unix::{SignalKind, signal};
use tokio::sync::Mutex;
use tracing::{error, info, warn};

/// How often routes and masquerade rules are re-applied even without node changes, to repair
/// anything changed behind the agent's back.
const RESYNC: Duration = Duration::from_secs(30);

fn main() -> ExitCode {
    if std::env::args().nth(1).as_deref() == Some("health") {
        return health();
    }
    agent()
}

/// `plexus-agent health`: exits 0 if the agent on this node answers the plugin's STATUS.
/// The `DaemonSet`'s probes run it.
fn health() -> ExitCode {
    let socket =
        std::env::var("PLEXUS_SOCKET").unwrap_or_else(|_| plexus_api::DEFAULT_SOCKET.into());
    match plexus_api::call(
        Path::new(&socket),
        &plexus_api::Request::Status,
        Duration::from_secs(2),
    ) {
        Ok(plexus_api::Response::Ready { .. }) => ExitCode::SUCCESS,
        _ => ExitCode::FAILURE,
    }
}

#[tokio::main(flavor = "current_thread")]
async fn agent() -> ExitCode {
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("info")),
        )
        .with_ansi(false)
        .init();
    match run().await {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            error!("{e:#}");
            ExitCode::FAILURE
        }
    }
}

async fn run() -> anyhow::Result<()> {
    let config = Config::from_env()?;
    info!(node = %config.node_name, cluster_cidr = %config.cluster_cidr, "starting");
    let client = Client::try_default()
        .await
        .context("connecting to the Kubernetes API")?;
    let nodes: Api<Node> = Api::all(client);
    let pod_cidr = wait_for_pod_cidr(&nodes, &config.node_name).await;
    info!(%pod_cidr, "node pod CIDR");
    check_forwarding();

    DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(&config.state_dir)
        .with_context(|| format!("creating {}", config.state_dir.display()))?;
    let state_file = config.state_dir.join("ipam.json");
    let (pool, dropped) = state::load(&state_file, pod_cidr)?;
    for lease in &dropped {
        warn!(ip = %lease.ip, container = %lease.attachment.container_id, "dropped an invalid saved lease");
    }
    info!(leases = pool.leases().len(), "IPAM state loaded");
    let shared = Arc::new(Shared {
        pool: Mutex::new(pool),
        state_file,
    });

    masq::apply(config.cluster_cidr).await?;
    let listener = bind(&config.socket)?;
    let server = tokio::spawn(server::serve(listener, Arc::clone(&shared)));

    if install::plugin(&config.plugin, &config.cni_bin_dir).context("installing the CNI plugin")? {
        info!(dir = %config.cni_bin_dir.display(), "installed the CNI plugin");
    }
    install::config(&config.cni_conf_dir, &config.socket)
        .context("writing the CNI configuration")?;
    info!(socket = %config.socket.display(), "ready");

    let (connection, handle, _) = rtnetlink::new_connection().context("opening netlink")?;
    tokio::spawn(connection);
    let (reader, writer) = reflector::store::<Node>();
    let events = reflector(writer, watcher(nodes, watcher::Config::default())).default_backoff();
    let mut events = std::pin::pin!(events);
    let mut resync = tokio::time::interval(RESYNC);
    let mut term = signal(SignalKind::terminate())?;
    // The node cache is complete once the watch reports InitDone. Only the stream fills the
    // cache, so readiness is tracked here rather than awaited outside the select.
    let mut synced = false;
    loop {
        tokio::select! {
            event = events.next() => match event {
                Some(Ok(watcher::Event::InitDone)) => synced = true,
                Some(Ok(_)) => {}
                Some(Err(e)) => { warn!(error = %e, "node watch failed; retrying"); continue; }
                None => anyhow::bail!("node watch ended"),
            },
            _ = resync.tick() => {
                if let Err(e) = masq::apply(config.cluster_cidr).await {
                    warn!("{e:#}");
                }
            }
            _ = term.recv() => break,
            _ = tokio::signal::ctrl_c() => break,
        }
        if !synced {
            continue;
        }
        let nodes = reader.state();
        let desired = routes::desired(&config.node_name, nodes.iter().map(AsRef::as_ref));
        match routes::reconcile(&handle, pod_cidr, &desired).await {
            Ok((0, 0)) => {}
            Ok((added, removed)) => info!(
                added,
                removed,
                routes = desired.len(),
                "routes to other nodes updated"
            ),
            Err(e) => warn!(error = %e, "updating routes failed; retrying on the next event"),
        }
    }
    server.abort();
    let _ = std::fs::remove_file(&config.socket);
    info!("stopped");
    Ok(())
}

async fn wait_for_pod_cidr(nodes: &Api<Node>, name: &str) -> Ipv4Net {
    loop {
        match nodes.get(name).await {
            Ok(node) => {
                if let Some(cidr) = routes::pod_cidr(&node) {
                    return cidr;
                }
                info!("waiting for the node's pod CIDR");
            }
            Err(e) => warn!(error = %e, "reading the node failed"),
        }
        tokio::time::sleep(Duration::from_secs(2)).await;
    }
}

fn check_forwarding() {
    match std::fs::read_to_string("/proc/sys/net/ipv4/ip_forward") {
        Ok(v) if v.trim() == "1" => {}
        Ok(_) => {
            warn!("net.ipv4.ip_forward is 0: pods cannot reach other nodes until it is enabled");
        }
        Err(e) => warn!(error = %e, "cannot read net.ipv4.ip_forward"),
    }
}

fn bind(socket: &Path) -> anyhow::Result<UnixListener> {
    if let Some(dir) = socket.parent() {
        DirBuilder::new().recursive(true).mode(0o700).create(dir)?;
    }
    match std::fs::remove_file(socket) {
        Err(e) if e.kind() != std::io::ErrorKind::NotFound => return Err(e.into()),
        _ => {}
    }
    let listener =
        UnixListener::bind(socket).with_context(|| format!("binding {}", socket.display()))?;
    std::fs::set_permissions(socket, std::fs::Permissions::from_mode(0o600))?;
    Ok(listener)
}
