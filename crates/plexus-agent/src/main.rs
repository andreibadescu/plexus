//! Entry point of the plexus agent.

use std::fs::DirBuilder;
use std::net::Ipv4Addr;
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
use plexus_agent::balancer::{self, Balancer};
use plexus_agent::cluster::Caches;
use plexus_agent::config::{Config, LogFormat, Routing};
use plexus_agent::datapath::{self, Datapath, Options};
use plexus_agent::flows::FlowLog;
use plexus_agent::masq::Rules;
use plexus_agent::metrics::{self, Metrics};
use plexus_agent::overlay::{self, Tunnel};
use plexus_agent::server::{self, About, RouteState, Shared};
use plexus_agent::{controller, install, masq, observer, routes, state};
use prometheus_client::registry::Registry;
use tokio::net::UnixListener;
use tokio::signal::unix::{SignalKind, signal};
use tokio::sync::{Mutex, mpsc};
use tracing::{error, info, warn};

fn main() -> ExitCode {
    match std::env::args().nth(1).as_deref() {
        Some("health") => health(),
        Some("inventory") => inventory(),
        Some("observe") => observe(std::env::args().skip(2).any(|a| a == "--follow")),
        Some("--version" | "version") => {
            println!("plexus-agent {}", env!("CARGO_PKG_VERSION"));
            ExitCode::SUCCESS
        }
        _ => agent(),
    }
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

/// `plexus-agent inventory`: prints this node's inventory as JSON. The `plexus` CLI runs it
/// inside the agent's container, where the root-only socket is reachable.
fn inventory() -> ExitCode {
    use std::io::Write;
    let socket =
        std::env::var("PLEXUS_SOCKET").unwrap_or_else(|_| plexus_api::DEFAULT_SOCKET.into());
    let (out, code) = match plexus_api::call(
        Path::new(&socket),
        &plexus_api::Request::Inventory,
        Duration::from_secs(5),
    ) {
        Ok(plexus_api::Response::Inventory(inventory)) => match serde_json::to_string(&inventory) {
            Ok(json) => (json, ExitCode::SUCCESS),
            Err(e) => (format!("encoding the inventory: {e}"), ExitCode::FAILURE),
        },
        Ok(other) => (format!("unexpected answer: {other:?}"), ExitCode::FAILURE),
        Err(e) => (e.to_string(), ExitCode::FAILURE),
    };
    if code == ExitCode::SUCCESS {
        let _ = writeln!(std::io::stdout(), "{out}");
    } else {
        let _ = writeln!(std::io::stderr(), "{out}");
    }
    code
}

/// `plexus-agent observe [--follow]`: prints this node's flows as JSON lines, the recent ones
/// or new ones as they happen. The `plexus` CLI runs it inside the agent's container.
fn observe(follow: bool) -> ExitCode {
    use std::io::Write;
    let socket =
        std::env::var("PLEXUS_SOCKET").unwrap_or_else(|_| plexus_api::DEFAULT_SOCKET.into());
    match stream_flows(Path::new(&socket), follow) {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            let _ = writeln!(std::io::stderr(), "reading flows from {socket}: {e}");
            ExitCode::FAILURE
        }
    }
}

fn stream_flows(socket: &Path, follow: bool) -> std::io::Result<()> {
    use std::io::{BufRead, Write};
    let mut stream = std::os::unix::net::UnixStream::connect(socket)?;
    // A follower hears at least a keepalive every 15 seconds; recent flows come at once.
    stream.set_read_timeout(Some(Duration::from_secs(if follow { 60 } else { 10 })))?;
    serde_json::to_writer(&mut stream, &plexus_api::Request::Observe { follow })?;
    stream.shutdown(std::net::Shutdown::Write)?;
    let mut out = std::io::stdout().lock();
    for line in std::io::BufReader::new(stream).lines() {
        // Keepalives are passed on too: once the reader is gone, writing them ends this process.
        writeln!(out, "{}", line?)?;
        out.flush()?;
    }
    Ok(())
}

#[tokio::main(flavor = "current_thread")]
async fn agent() -> ExitCode {
    let config = Config::from_env();
    let (level, format) = config.as_ref().map_or(("info", LogFormat::Text), |c| {
        (c.log_level.as_str(), c.log_format)
    });
    let filter = tracing_subscriber::EnvFilter::try_new(level)
        .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("info"));
    let logs = tracing_subscriber::fmt()
        .with_env_filter(filter)
        .with_ansi(false);
    match format {
        LogFormat::Text => logs.init(),
        LogFormat::Json => logs.json().flatten_event(true).init(),
    }
    let config = match config {
        Ok(config) => config,
        Err(e) => {
            error!("invalid settings: {e:#}");
            return ExitCode::FAILURE;
        }
    };
    match run(config).await {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            error!("{e:#}");
            ExitCode::FAILURE
        }
    }
}

async fn run(config: Config) -> anyhow::Result<()> {
    info!(
        version = env!("CARGO_PKG_VERSION"),
        node = %config.node_name,
        cluster_cidr = %config.cluster_cidr,
        masquerade = config.masquerade,
        mtu = ?config.mtu,
        routing = config.routing.name(),
        flows = config.flows,
        policy = config.policy,
        services = config.services(),
        "starting"
    );
    let metrics = serve_metrics(&config);

    let client = Client::try_default()
        .await
        .context("connecting to the Kubernetes API")?;
    let nodes: Api<Node> = Api::all(client.clone());
    let geneve = matches!(config.routing, Routing::Geneve { .. });
    let (pod_cidr, internal_ip) = wait_for_node(&nodes, &config.node_name, geneve).await;
    info!(%pod_cidr, "node pod CIDR");
    check_forwarding();
    let (connection, handle, _) = rtnetlink::new_connection().context("opening netlink")?;
    tokio::spawn(connection);
    let overlay = set_up_routing(&config, &handle, pod_cidr, internal_ip).await?;
    let pod_mtu = overlay
        .as_ref()
        .map_or(config.mtu, |o| Some(config.mtu.unwrap_or(o.mtu)));

    let (attach, attach_requests) = mpsc::channel(64);
    let shared = new_shared(&config, &metrics, pod_cidr, pod_mtu, attach)?;
    server::observe_pool(&shared, &*shared.pool.lock().await);
    let loaded = load_datapath(&config, &shared)?;
    let balancer = load_balancer(&config)?;
    // With policy or Services on, the caches fill while the agent starts; the datapath and
    // the balancer wait for them.
    let caches =
        (config.policy || config.services()).then(|| Caches::start(&client, config.policy));

    // The overlay starts with the nodes the API lists now, so traffic between nodes keeps
    // flowing while this agent replaces an earlier one's table.
    let rules = Rules {
        cluster: config.masquerade.then_some(config.cluster_cidr),
        nodeports: config.services(),
        overlay: match &overlay {
            Some(o) => Some((o.port, list_peers(&nodes, &config.node_name).await)),
            None => None,
        },
    };
    masq::apply(&rules).await?;
    Metrics::sync(&metrics.masquerade_syncs, true);
    let listener = bind(&config.socket)?;
    let server = tokio::spawn(server::serve(listener, Arc::clone(&shared)));

    if install::plugin(&config.plugin, &config.cni_bin_dir).context("installing the CNI plugin")? {
        info!(dir = %config.cni_bin_dir.display(), "installed the CNI plugin");
    }
    install::config(&config.cni_conf_dir, &config.socket, pod_mtu)
        .context("writing the CNI configuration")?;
    info!(socket = %config.socket.display(), "serving the plugin");
    let balancing = balancer.zip(caches.clone()).map(|(balancer, caches)| {
        tokio::spawn(balancer::run(
            Arc::clone(&shared),
            balancer,
            caches,
            config.node_name.clone(),
            config.resync,
        ))
    });
    let datapath = loaded.map(|(datapath, events)| {
        tokio::spawn(controller::run(
            Arc::clone(&shared),
            datapath,
            events,
            caches.filter(|_| config.policy),
            attach_requests,
            config.resync,
        ))
    });
    let following = Box::pin(follow_nodes(
        &config,
        nodes,
        Following {
            pod_cidr,
            rules,
            overlay,
            handle,
        },
        &shared,
    ));
    let following = with_balancer(balancing, following);
    let stopped = supervise(datapath, config.policy, &shared, following).await;
    server.abort();
    let _ = std::fs::remove_file(&config.socket);
    info!("stopped");
    stopped
}

/// Loads the saved addresses and builds the state the tasks share.
fn new_shared(
    config: &Config,
    metrics: &Arc<Metrics>,
    pod_cidr: Ipv4Net,
    pod_mtu: Option<u32>,
    attach: mpsc::Sender<controller::AttachRequest>,
) -> anyhow::Result<Arc<Shared>> {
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
    Ok(Arc::new(Shared {
        pool: Mutex::new(pool),
        state_file,
        metrics: Arc::clone(metrics),
        about: About {
            node: config.node_name.clone(),
            masquerade: config.masquerade,
            mtu: pod_mtu,
            routing: match config.routing {
                Routing::Native => plexus_api::Routing::Native,
                Routing::Geneve { .. } => plexus_api::Routing::Geneve,
            },
        },
        routes: std::sync::Mutex::new(RouteState::default()),
        flows: FlowLog::default(),
        observer: std::sync::Mutex::new(if config.flows {
            observer::State::Starting
        } else {
            observer::State::Off
        }),
        datapath_ready: std::sync::atomic::AtomicBool::new(!config.policy),
        attach: config.policy.then_some(attach),
        services_ready: std::sync::atomic::AtomicBool::new(!config.services()),
        services_unattached: std::sync::Mutex::new(Vec::new()),
    }))
}

/// Registers the metrics and serves them, unless they are off.
fn serve_metrics(config: &Config) -> Arc<Metrics> {
    let mut registry = Registry::default();
    let metrics = Arc::new(Metrics::register(&mut registry));
    if let Some(addr) = config.metrics_addr {
        let registry = Arc::new(registry);
        tokio::spawn(async move {
            if let Err(e) = metrics::serve(addr, registry).await {
                error!(error = %e, %addr, "metrics server stopped");
            }
        });
        info!(%addr, "serving /metrics and /healthz");
    }
    metrics
}

/// Runs `following` until the agent stops. A balancer that stops stops the agent too, so its
/// node does not stay Ready while its Services go stale.
async fn with_balancer(
    balancing: Option<tokio::task::JoinHandle<anyhow::Result<()>>>,
    following: impl Future<Output = anyhow::Result<()>>,
) -> anyhow::Result<()> {
    let Some(mut task) = balancing else {
        return following.await;
    };
    let stopped = tokio::select! {
        stopped = following => stopped,
        ended = &mut task => Err(match ended {
            Ok(Ok(())) => anyhow::anyhow!("the Service balancer stopped"),
            Ok(Err(e)) => e.context("the Service balancer stopped"),
            Err(e) => anyhow::anyhow!("the Service balancer failed: {e}"),
        }),
    };
    task.abort();
    stopped
}

/// Runs `following` until the agent stops. With policy on, a datapath that stops stops the
/// agent too, so its node does not stay Ready without enforcement. Without policy, only the
/// observer depends on the datapath, and its failures never stop the agent.
async fn supervise(
    datapath: Option<tokio::task::JoinHandle<anyhow::Result<()>>>,
    policy: bool,
    shared: &Arc<Shared>,
    following: impl Future<Output = anyhow::Result<()>>,
) -> anyhow::Result<()> {
    match datapath {
        Some(mut task) if policy => {
            let stopped = tokio::select! {
                stopped = following => stopped,
                ended = &mut task => Err(match ended {
                    Ok(Ok(())) => anyhow::anyhow!("the datapath stopped"),
                    Ok(Err(e)) => e.context("the datapath stopped"),
                    Err(e) => anyhow::anyhow!("the datapath failed: {e}"),
                }),
            };
            task.abort();
            stopped
        }
        Some(task) => {
            let observing = Arc::clone(shared);
            let watcher = tokio::spawn(async move {
                let reason = match task.await {
                    Ok(Ok(())) => "it stopped".to_string(),
                    Ok(Err(e)) => format!("{e:#}"),
                    Err(e) => e.to_string(),
                };
                observer::unavailable(&observing, &reason);
            });
            let stopped = following.await;
            watcher.abort();
            stopped
        }
        None => following.await,
    }
}

/// Loads the datapath's programs. With policy on, failing to load stops the agent, so its
/// node stays `NotReady` rather than start pods without their policies. Without policy, the
/// observer reports why and pods are unaffected, and pins an earlier agent left are removed.
fn load_datapath(
    config: &Config,
    shared: &Shared,
) -> anyhow::Result<Option<(Datapath, Option<datapath::Events>)>> {
    let pins = Path::new(datapath::PIN_ROOT).join(&config.node_name);
    if !config.policy
        && let Err(e) = datapath::remove_pins(&pins)
    {
        warn!(error = %format!("{e:#}"), "cannot remove the pinned datapath of an earlier agent");
    }
    if !config.policy && !config.flows {
        return Ok(None);
    }
    match Datapath::load(Options {
        observe: config.flows,
        enforce: config.policy,
        pins,
    }) {
        Ok(loaded) => Ok(Some(loaded)),
        Err(e) if config.policy => Err(e.context(
            "network policies cannot be enforced on this node (policy.enabled=false runs without them)",
        )),
        Err(e) => {
            observer::unavailable(shared, &format!("{e:#}"));
            Ok(None)
        }
    }
}

/// Loads the Service balancer with Services on; failing to load stops the agent, so its node
/// stays `NotReady` rather than start pods whose Services do not work. With Services off,
/// pins an earlier agent left are removed.
fn load_balancer(config: &Config) -> anyhow::Result<Option<Balancer>> {
    let pins = Path::new(datapath::PIN_ROOT)
        .join(&config.node_name)
        .join(datapath::SERVICES_DIR);
    if !config.services() {
        if let Err(e) = balancer::remove_pins(&pins) {
            warn!(error = %format!("{e:#}"), "cannot remove the pinned Service balancer of an earlier agent");
        }
        return Ok(None);
    }
    let balancer = Balancer::load(&balancer::Options {
        pins,
        cgroup: config.cgroup_dir.clone(),
    })
    .context(
        "Services cannot be balanced on this node (services.enabled=false leaves them to kube-proxy)",
    )?;
    info!(
        frontends = balancer.table().frontends.len(),
        "Service balancer loaded"
    );
    Ok(Some(balancer))
}

/// The overlay as set up at start: what every sync keeps in place.
#[derive(Debug, Clone, Copy)]
struct Overlay {
    /// The Geneve port.
    port: u16,
    /// The device's MTU.
    mtu: u32,
    /// The node's `InternalIP`, the outer source.
    local: Ipv4Addr,
    /// The device's address.
    address: Ipv4Addr,
}

/// With the overlay, creates its device; an agent that cannot exits, so its node stays
/// `NotReady` instead of starting pods that cannot reach other nodes. With native routing,
/// removes a device an earlier agent left, and its routes with it.
async fn set_up_routing(
    config: &Config,
    handle: &rtnetlink::Handle,
    pod_cidr: Ipv4Net,
    internal_ip: Option<Ipv4Addr>,
) -> anyhow::Result<Option<Overlay>> {
    let Routing::Geneve { port } = config.routing else {
        match overlay::remove(handle).await {
            Ok(true) => info!(
                device = overlay::DEVICE,
                "removed the overlay device of an earlier agent"
            ),
            Ok(false) => {}
            Err(e) => {
                warn!(error = %format!("{e:#}"), "cannot remove the overlay device of an earlier agent");
            }
        }
        return Ok(None);
    };
    let why =
        "the Geneve overlay cannot be set up on this node (routing.mode=native routes without it)";
    let local = internal_ip.context("the node has no InternalIP")?;
    let underlay = overlay::underlay_mtu(handle, local).await.context(why)?;
    let mtu = overlay::inner_mtu(underlay);
    if config.mtu.is_some_and(|m| m > mtu) {
        warn!(
            pod_mtu = config.mtu,
            overlay_mtu = mtu,
            "the pod MTU leaves no room for the overlay's 36 bytes; larger packets depend on path MTU discovery"
        );
    }
    let address = overlay::address(pod_cidr);
    overlay::ensure(handle, port, mtu, address)
        .await
        .context(why)?;
    info!(device = overlay::DEVICE, port, mtu, %address, %local, "overlay ready");
    Ok(Some(Overlay {
        port,
        mtu,
        local,
        address,
    }))
}

/// What [`follow_nodes`] keeps in place.
struct Following {
    pod_cidr: Ipv4Net,
    /// The `plexus` table as last applied.
    rules: Rules,
    overlay: Option<Overlay>,
    handle: rtnetlink::Handle,
}

/// Keeps routes, the overlay device and the overlay's peers in line with the cluster's nodes
/// and re-applies the `plexus` table, until the agent is told to stop.
async fn follow_nodes(
    config: &Config,
    nodes: Api<Node>,
    following: Following,
    shared: &Shared,
) -> anyhow::Result<()> {
    let metrics = &shared.metrics;
    let Following {
        pod_cidr,
        mut rules,
        overlay,
        handle,
    } = following;
    let (reader, writer) = reflector::store::<Node>();
    let events = reflector(writer, watcher(nodes, watcher::Config::default())).default_backoff();
    let mut events = std::pin::pin!(events);
    let mut resync = tokio::time::interval(config.resync);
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
                let result = masq::apply(&rules).await;
                Metrics::sync(&metrics.masquerade_syncs, result.is_ok());
                if let Err(e) = result {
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
        if let Some(o) = &overlay {
            let peers = routes::peers(&config.node_name, nodes.iter().map(AsRef::as_ref));
            accept_peers(&mut rules, o.port, peers, metrics).await;
        }
        let result = apply_routes(&handle, pod_cidr, &desired, overlay.as_ref()).await;
        Metrics::sync(&metrics.route_syncs, result.is_ok());
        if let Ok(mut state) = shared.routes.lock() {
            state.routes = desired
                .iter()
                .map(|(&dst, &via)| plexus_api::NodeRoute { dst, via })
                .collect();
            state.last_sync = Some(plexus_api::RouteSync {
                ok: result.is_ok(),
                at: std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .map_or(0, |d| d.as_secs()),
            });
        }
        match result {
            Ok((added, removed)) => {
                metrics
                    .node_routes
                    .set(i64::try_from(desired.len()).unwrap_or(i64::MAX));
                if added + removed > 0 {
                    info!(
                        added,
                        removed,
                        routes = desired.len(),
                        "routes to other nodes updated"
                    );
                }
            }
            Err(e) => {
                warn!(error = %format!("{e:#}"), "updating routes failed; retrying on the next event");
            }
        }
    }
    Ok(())
}

/// Lets `peers` send into the overlay when they changed; on failure `rules` stays as applied,
/// so the next sync tries again.
async fn accept_peers(rules: &mut Rules, port: u16, peers: Vec<Ipv4Addr>, metrics: &Metrics) {
    if rules
        .overlay
        .as_ref()
        .is_some_and(|(_, known)| *known == peers)
    {
        return;
    }
    let mut changed = rules.clone();
    changed.overlay = Some((port, peers));
    let result = masq::apply(&changed).await;
    Metrics::sync(&metrics.masquerade_syncs, result.is_ok());
    match result {
        Ok(()) => {
            if let Some((_, nodes)) = &changed.overlay {
                info!(?nodes, "the overlay accepts Geneve from these nodes");
            }
            *rules = changed;
        }
        Err(e) => warn!("{e:#}"),
    }
}

/// Puts the overlay device back if needed and reconciles the routes to other nodes.
async fn apply_routes(
    handle: &rtnetlink::Handle,
    pod_cidr: Ipv4Net,
    desired: &std::collections::BTreeMap<Ipv4Net, Ipv4Addr>,
    overlay: Option<&Overlay>,
) -> anyhow::Result<(usize, usize)> {
    let tunnel = match overlay {
        Some(o) => Some(Tunnel {
            index: overlay::ensure(handle, o.port, o.mtu, o.address).await?,
            local: o.local,
            address: o.address,
        }),
        None => None,
    };
    Ok(routes::reconcile(handle, pod_cidr, desired, tunnel.as_ref()).await?)
}

/// Waits until the node has a pod CIDR and, if `need_ip`, an `InternalIP`.
async fn wait_for_node(
    nodes: &Api<Node>,
    name: &str,
    need_ip: bool,
) -> (Ipv4Net, Option<Ipv4Addr>) {
    loop {
        match nodes.get(name).await {
            Ok(node) => match (routes::pod_cidr(&node), routes::internal_ip(&node)) {
                (Some(cidr), ip) if ip.is_some() || !need_ip => return (cidr, ip),
                (None, _) => info!("waiting for the node's pod CIDR"),
                (Some(_), _) => info!("waiting for the node's InternalIP, the overlay's address"),
            },
            Err(e) => warn!(error = %e, "reading the node failed"),
        }
        tokio::time::sleep(Duration::from_secs(2)).await;
    }
}

/// The other nodes' `InternalIP`s as the API lists them now; none if it cannot be read, until
/// the node watch has them.
async fn list_peers(nodes: &Api<Node>, name: &str) -> Vec<Ipv4Addr> {
    match nodes.list(&kube::api::ListParams::default()).await {
        Ok(list) => routes::peers(name, &list.items),
        Err(e) => {
            warn!(error = %e, "listing nodes failed; the overlay accepts no node until the node watch catches up");
            Vec::new()
        }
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
        // A hostPath volume may have created the directory already, with a wider mode.
        std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700))?;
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
