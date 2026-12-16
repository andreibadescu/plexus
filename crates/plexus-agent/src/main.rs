//! Entry point of the plexus agent.

use std::collections::{BTreeMap, BTreeSet};
use std::fs::DirBuilder;
use std::net::{Ipv4Addr, Ipv6Addr};
use std::os::unix::fs::{DirBuilderExt, PermissionsExt};
use std::path::Path;
use std::process::ExitCode;
use std::sync::Arc;
use std::time::Duration;

use anyhow::Context;
use futures::StreamExt;
use ipnet::{IpNet, Ipv4Net, Ipv6Net};
use k8s_openapi::api::core::v1::Node;
use kube::api::{Patch, PatchParams};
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
use plexus_agent::routes::Path as RoutePath;
use plexus_agent::server::{self, About, RouteState, Shared};
use plexus_agent::wireguard::{self, KeySource, PrivateKey, WireGuard};
use plexus_agent::{bgp, controller, install, masq, observer, routes, state};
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

/// Logs the settings the agent starts with.
fn log_start(config: &Config) {
    info!(
        version = env!("CARGO_PKG_VERSION"),
        node = %config.node_name,
        cluster_cidr = %config.cluster_cidr,
        cluster_cidr6 = ?config.cluster_cidr6,
        masquerade = config.masquerade,
        mtu = ?config.mtu,
        routing = config.routing.name(),
        flows = config.flows,
        policy = config.policy,
        services = config.services(),
        bgp = config.bgp.is_some(),
        "starting"
    );
}

async fn run(config: Config) -> anyhow::Result<()> {
    log_start(&config);
    let metrics = serve_metrics(&config);

    let client = Client::try_default()
        .await
        .context("connecting to the Kubernetes API")?;
    let nodes: Api<Node> = Api::all(client.clone());
    let (cidrs, internal_ip) = wait_for_node(&nodes, &config).await;
    check_forwarding(cidrs.1.is_some());
    let (connection, handle, _) = rtnetlink::new_connection().context("opening netlink")?;
    tokio::spawn(connection);
    let (overlay, wireguard) = set_up_routing(&config, &handle, &nodes, cidrs, internal_ip).await?;
    let pod_mtu = overlay
        .as_ref()
        .map_or(config.mtu, |o| Some(config.mtu.unwrap_or(o.mtu)));

    let (attach, attach_requests) = mpsc::channel(64);
    let (speaking, peers, announcer) = start_bgp(&config, internal_ip, cidrs.0, &metrics);
    let shared = new_shared(&config, &metrics, cidrs, pod_mtu, attach, speaking)?;
    server::observe_pool(&shared, &*shared.pool.lock().await);
    let loaded = load_datapath(&config, &shared)?;
    let balancer = load_balancer(&config)?;
    // With policy, Services or BGP Service addresses on, the caches fill while the agent
    // starts; the datapath, the balancer and the announcements wait for them.
    let caches = (config.policy || config.services() || announcer.is_some())
        .then(|| Caches::start(&client, config.policy));

    let rules = initial_rules(&config, overlay.as_ref(), &nodes).await;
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
    let announcer = announcer.zip(caches.clone()).map(|(announcer, caches)| {
        tokio::spawn(announce(
            announcer,
            Arc::clone(&shared),
            caches,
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
            pod_cidr: cidrs.0,
            pod_cidr6: cidrs.1,
            rules,
            overlay,
            handle,
            wireguard: wireguard.map(|client| Encryption {
                client,
                skipped: Vec::new(),
            }),
            peers,
        },
        &shared,
    ));
    let following = with_balancer(balancing, following);
    let stopped = supervise(datapath, config.policy, &shared, following).await;
    if let Some(task) = announcer {
        task.abort();
    }
    server.abort();
    let _ = std::fs::remove_file(&config.socket);
    info!("stopped");
    stopped
}

/// The `plexus` table at start. The overlay starts with the nodes the API lists now, so
/// traffic between nodes keeps flowing while this agent replaces an earlier one's table.
async fn initial_rules(config: &Config, overlay: Option<&Overlay>, nodes: &Api<Node>) -> Rules {
    Rules {
        cluster: config.masquerade.then_some(config.cluster_cidr),
        cluster6: config.cluster_cidr6.filter(|_| config.masquerade),
        nodeports: config.services(),
        overlay: match overlay.map(|o| &o.encap) {
            Some(Encap::Geneve { port }) => {
                Some((*port, list_peers(nodes, &config.node_name).await))
            }
            _ => None,
        },
    }
}

/// Where the node's prefixes are published, with what goes into them.
struct Announcer {
    prefixes: tokio::sync::watch::Sender<Option<BTreeSet<Ipv4Net>>>,
    pod_cidr: Ipv4Net,
    blocks: Vec<Ipv4Net>,
    node: String,
}

/// How long the sessions wait for the Service addresses before announcing the pod CIDR alone.
const SERVICES_WAIT: Duration = Duration::from_secs(30);

/// With BGP on, sets up the speaker with the node's `InternalIP` as router ID: what the
/// inventory shows, the peers, and with Service addresses to announce where their
/// announcements are published. Sessions start once the node's labels choose their peers (in
/// `follow_nodes`) and, with Service addresses, once those are known. They run on their own;
/// the node's readiness never waits for them.
fn start_bgp(
    config: &Config,
    internal_ip: Option<Ipv4Addr>,
    pod_cidr: Ipv4Net,
    metrics: &Metrics,
) -> (
    Option<server::Speaking>,
    Option<bgp::Peers>,
    Option<Announcer>,
) {
    // BGP needs the InternalIP as router ID, which the agent waited for.
    let Some((bgp, router_id)) = config.bgp.as_ref().zip(internal_ip) else {
        return (None, None, None);
    };
    let speaker = bgp::Speaker::new(bgp.asn, router_id);
    let first = bgp
        .service_ips
        .is_empty()
        .then(|| BTreeSet::from([pod_cidr]));
    let (sender, prefixes) = tokio::sync::watch::channel(first);
    let peers = bgp::Peers::new(
        speaker,
        bgp.peers.clone(),
        prefixes,
        metrics.bgp_session_up.clone(),
    );
    info!(
        asn = bgp.asn,
        %router_id,
        peers = bgp.peers.len(),
        %pod_cidr,
        service_ips = ?bgp.service_ips,
        "BGP speaker started"
    );
    let speaking = server::Speaking {
        asn: bgp.asn,
        router_id,
        sessions: peers.sessions(),
    };
    let announcer = (!bgp.service_ips.is_empty()).then(|| Announcer {
        prefixes: sender,
        pod_cidr,
        blocks: bgp.service_ips.clone(),
        node: config.node_name.clone(),
    });
    (Some(speaking), Some(peers), announcer)
}

/// Publishes the node's prefixes: its pod CIDR and the Service addresses it serves inside
/// the blocks. They count as known once the caches are complete and, with Services on, the
/// balancer has written its maps, so no route arrives before the node can serve it.
async fn announce(announcer: Announcer, shared: Arc<Shared>, caches: Caches, resync: Duration) {
    let changed = Arc::clone(&caches.announcements_changed);
    let Announcer {
        prefixes,
        pod_cidr,
        blocks,
        node,
    } = announcer;
    bgp::announce(
        prefixes,
        pod_cidr,
        SERVICES_WAIT,
        resync,
        changed,
        move || {
            (caches.synced()
                && shared
                    .services_ready
                    .load(std::sync::atomic::Ordering::Acquire))
            .then(|| plexus_agent::services::announced(&caches.balanced_services(), &node, &blocks))
        },
    )
    .await;
}

/// Loads the saved addresses and builds the state the tasks share.
fn new_shared(
    config: &Config,
    metrics: &Arc<Metrics>,
    (pod_cidr, pod_cidr6): (Ipv4Net, Option<Ipv6Net>),
    pod_mtu: Option<u32>,
    attach: mpsc::Sender<controller::AttachRequest>,
    bgp: Option<server::Speaking>,
) -> anyhow::Result<Arc<Shared>> {
    DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(&config.state_dir)
        .with_context(|| format!("creating {}", config.state_dir.display()))?;
    let state_file = config.state_dir.join("ipam.json");
    let (pool, dropped) = state::load(&state_file, pod_cidr, pod_cidr6)?;
    for d in &dropped {
        let lease = &d.lease;
        if d.only_ip6 {
            warn!(ip = %lease.ip, ip6 = ?lease.ip6, container = %lease.attachment.container_id, "dropped the invalid IPv6 address of a saved lease");
        } else {
            warn!(ip = %lease.ip, container = %lease.attachment.container_id, "dropped an invalid saved lease");
        }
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
                Routing::WireGuard { .. } => plexus_api::Routing::WireGuard,
            },
            bgp,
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
#[derive(Debug, Clone)]
struct Overlay {
    /// Geneve or WireGuard, with what each needs.
    encap: Encap,
    /// The device's MTU.
    mtu: u32,
    /// The MTU of the interface holding `local`, which `mtu` was derived from.
    underlay: u32,
    /// The node's `InternalIP`: Geneve's outer source.
    local: Ipv4Addr,
    /// The device's address.
    address: Ipv4Addr,
    /// The device's IPv6 address, in a dual-stack cluster.
    address6: Option<Ipv6Addr>,
}

/// How the overlay carries packets.
#[derive(Debug, Clone)]
enum Encap {
    /// In Geneve on this UDP port.
    Geneve { port: u16 },
    /// In WireGuard on this UDP port, with this node's keys.
    WireGuard {
        port: u16,
        key: PrivateKey,
        public: wireguard::Key,
    },
}

/// Removes the devices of the modes not in use, and their routes with them. With Geneve or
/// WireGuard, creates the device (and with WireGuard, publishes the node's public key); an
/// agent that cannot exits, so its node stays `NotReady` instead of starting pods that cannot
/// reach other nodes.
async fn set_up_routing(
    config: &Config,
    handle: &rtnetlink::Handle,
    nodes: &Api<Node>,
    (pod_cidr, pod_cidr6): (Ipv4Net, Option<Ipv6Net>),
    internal_ip: Option<Ipv4Addr>,
) -> anyhow::Result<(Option<Overlay>, Option<WireGuard>)> {
    if !matches!(config.routing, Routing::Geneve { .. }) {
        remove_device(overlay::DEVICE, overlay::remove(handle).await);
    }
    if !matches!(config.routing, Routing::WireGuard { .. }) {
        remove_device(wireguard::DEVICE, wireguard::remove(handle).await);
    }
    let (why, overhead, device) = match config.routing {
        Routing::Native => return Ok((None, None)),
        Routing::Geneve { .. } => (
            "the Geneve overlay cannot be set up on this node (routing.mode=native routes without it)",
            overlay::OVERHEAD,
            overlay::DEVICE,
        ),
        Routing::WireGuard { .. } => (
            "WireGuard cannot be set up on this node (routing.mode=native routes without it)",
            wireguard::OVERHEAD,
            wireguard::DEVICE,
        ),
    };
    let local = internal_ip.context("the node has no InternalIP")?;
    let underlay = overlay::underlay_mtu(handle, local).await.context(why)?;
    let mtu = underlay.saturating_sub(overhead);
    overlay::check_ipv6_mtu(pod_cidr6.is_some(), device, mtu, underlay)?;
    if config.mtu.is_some_and(|m| m > mtu) {
        warn!(
            pod_mtu = config.mtu,
            overlay_mtu = mtu,
            overhead,
            "the pod MTU leaves no room for the overlay's headers; larger packets depend on path MTU discovery"
        );
    }
    let address = overlay::address(pod_cidr);
    let address6 = pod_cidr6.map(overlay::address6);
    let mut connection = None;
    let encap = match config.routing {
        Routing::Native => return Ok((None, None)),
        Routing::Geneve { port } => {
            overlay::ensure(handle, port, mtu, address, address6)
                .await
                .context(why)?;
            info!(device = overlay::DEVICE, port, mtu, %address, address6 = ?address6, %local, "overlay ready");
            Encap::Geneve { port }
        }
        Routing::WireGuard { port } => {
            let (mut client, driver) = WireGuard::connect()?;
            tokio::spawn(driver);
            let key = private_key(config)?;
            let ready = wireguard::ensure(handle, &mut client, port, mtu, address, address6, &key)
                .await
                .context(why)?;
            publish_key(nodes, &config.node_name, &ready.public)
                .await
                .context("cannot publish the WireGuard key; routing.mode=wireguard needs patch on nodes/status, which the chart grants with it, and its admission policy needs a token naming this node (Kubernetes 1.30 or newer)")?;
            let public = ready.public;
            info!(device = wireguard::DEVICE, port, mtu, %address, address6 = ?address6, public_key = %wireguard::encode(&public), "WireGuard ready");
            connection = Some(client);
            Encap::WireGuard { port, key, public }
        }
    };
    let overlay = Overlay {
        encap,
        mtu,
        underlay,
        local,
        address,
        address6,
    };
    Ok((Some(overlay), connection))
}

/// Logs the outcome of removing `device` left by an earlier agent in another mode.
fn remove_device(device: &str, removed: anyhow::Result<bool>) {
    match removed {
        Ok(true) => info!(
            device,
            "removed the device of an earlier agent in another routing mode"
        ),
        Ok(false) => {}
        Err(e) => {
            warn!(device, error = %format!("{e:#}"), "cannot remove the device of an earlier agent");
        }
    }
}

/// Loads the node's WireGuard private key from the state directory, or creates it.
fn private_key(config: &Config) -> anyhow::Result<PrivateKey> {
    DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(&config.state_dir)
        .with_context(|| format!("creating {}", config.state_dir.display()))?;
    let path = config.state_dir.join(wireguard::KEY_FILE);
    let (key, source) = wireguard::load_key(&path)?;
    match source {
        KeySource::Kept => {}
        KeySource::Restricted => warn!(
            file = %path.display(),
            "the WireGuard key file was readable or writable by others; restricted it to mode 0600. The key may have been read: to rotate it, delete the file and plexus-wg and restart the agent"
        ),
        KeySource::Created => info!(file = %path.display(), "created the WireGuard key"),
        KeySource::Replaced => warn!(
            file = %path.display(),
            "the WireGuard key file held no valid key; replaced it with a new key"
        ),
    }
    Ok(key)
}

/// Publishes the node's public key as its annotation, through `nodes/status`, which accepts
/// metadata but not the node's spec.
async fn publish_key(nodes: &Api<Node>, name: &str, public: &wireguard::Key) -> anyhow::Result<()> {
    let patch = serde_json::json!({
        "metadata": { "annotations": { wireguard::ANNOTATION: wireguard::encode(public) } }
    });
    nodes
        .patch_status(name, &PatchParams::default(), &Patch::Merge(&patch))
        .await
        .with_context(|| format!("annotating node {name}"))?;
    Ok(())
}

/// The WireGuard connection and what the last sync reported.
struct Encryption {
    client: WireGuard,
    /// Nodes skipped at the last sync, logged when they change.
    skipped: Vec<wireguard::Skipped>,
}

/// What [`follow_nodes`] keeps in place.
struct Following {
    pod_cidr: Ipv4Net,
    pod_cidr6: Option<Ipv6Net>,
    /// The `plexus` table as last applied.
    rules: Rules,
    overlay: Option<Overlay>,
    handle: rtnetlink::Handle,
    /// With WireGuard.
    wireguard: Option<Encryption>,
    /// With BGP: the sessions, chosen by the node's labels.
    peers: Option<bgp::Peers>,
}

/// Keeps routes, the overlay device and the overlay's peers in line with the cluster's nodes
/// and re-applies the `plexus` table, until the agent is told to stop. Stops the agent when
/// the node's address or interface MTU no longer match the overlay's, so the next agent sets
/// it up again.
async fn follow_nodes(
    config: &Config,
    nodes: Api<Node>,
    following: Following,
    shared: &Shared,
) -> anyhow::Result<()> {
    let metrics = &shared.metrics;
    let Following {
        pod_cidr,
        pod_cidr6,
        mut rules,
        overlay,
        handle,
        mut wireguard,
        mut peers,
    } = following;
    let api = nodes.clone();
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
                check_underlay(&handle, overlay.as_ref()).await?;
            }
            _ = term.recv() => break,
            _ = tokio::signal::ctrl_c() => break,
        }
        if !synced {
            continue;
        }
        let nodes = reader.state();
        let own = nodes
            .iter()
            .find(|n| n.metadata.name.as_deref() == Some(config.node_name.as_str()));
        if let (Some(peers), Some(node)) = (peers.as_mut(), own) {
            peers.choose(node.metadata.labels.as_ref().unwrap_or(&BTreeMap::new()));
        }
        if let Some(o) = &overlay {
            let ip = own.and_then(|n| routes::internal_ip(n));
            if let Some(why) = overlay::drift(o.local, o.underlay, ip, None) {
                anyhow::bail!("{why}; restarting to set the overlay up again");
            }
        }
        let desired = routes::desired(
            &config.node_name,
            nodes.iter().map(AsRef::as_ref),
            config.cluster_cidr6,
        );
        match overlay.as_ref().map(|o| &o.encap) {
            Some(Encap::Geneve { port }) => {
                let peers = routes::peers(&config.node_name, nodes.iter().map(AsRef::as_ref));
                accept_peers(&mut rules, *port, peers, metrics).await;
            }
            Some(Encap::WireGuard { public, .. }) => {
                keep_key(&api, &config.node_name, own.map(AsRef::as_ref), public).await;
            }
            None => {}
        }
        let all: Vec<&Node> = nodes.iter().map(AsRef::as_ref).collect();
        let result = apply_routes(
            &handle,
            (pod_cidr, pod_cidr6),
            &desired,
            overlay.as_ref(),
            wireguard.as_mut(),
            Peering {
                own: &config.node_name,
                nodes: &all,
                cluster6: config.cluster_cidr6,
                metrics,
            },
        )
        .await;
        record_routes(shared, &desired, overlay.is_none(), result);
    }
    Ok(())
}

/// Stops the agent when the MTU of the interface holding the node's address no longer
/// matches the overlay's, so the next agent sets it up again.
async fn check_underlay(
    handle: &rtnetlink::Handle,
    overlay: Option<&Overlay>,
) -> anyhow::Result<()> {
    let Some(o) = overlay else {
        return Ok(());
    };
    match overlay::underlay_mtu(handle, o.local).await {
        Ok(mtu) => {
            if let Some(why) = overlay::drift(o.local, o.underlay, None, Some(mtu)) {
                anyhow::bail!("{why}; restarting to set the overlay up again");
            }
        }
        Err(e) => {
            warn!(error = %format!("{e:#}"), "cannot read the MTU of the node's interface");
        }
    }
    Ok(())
}

/// Publishes the node's public key again when its annotation differs.
async fn keep_key(api: &Api<Node>, name: &str, own: Option<&Node>, public: &wireguard::Key) {
    let published = own
        .and_then(|n| n.metadata.annotations.as_ref())
        .and_then(|a| a.get(wireguard::ANNOTATION));
    if published.map(String::as_str) == Some(wireguard::encode(public).as_str()) {
        return;
    }
    match publish_key(api, name, public).await {
        Ok(()) => info!("published the WireGuard key again"),
        Err(e) => warn!(error = %format!("{e:#}"), "cannot publish the WireGuard key"),
    }
}

/// Records a route sync for the inventory and the metrics, and logs it.
fn record_routes(
    shared: &Shared,
    desired: &BTreeMap<IpNet, routes::Next>,
    native: bool,
    result: anyhow::Result<(usize, usize)>,
) {
    let metrics = &shared.metrics;
    Metrics::sync(&metrics.route_syncs, result.is_ok());
    if let Ok(mut state) = shared.routes.lock() {
        state.routes = routes::shown(desired, native);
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

/// What WireGuard's peers come from.
struct Peering<'a> {
    own: &'a str,
    nodes: &'a [&'a Node],
    /// The IPv6 cluster CIDR, whose pod CIDRs WireGuard's peers are allowed too.
    cluster6: Option<Ipv6Net>,
    metrics: &'a Metrics,
}

/// Puts the overlay device back if needed, with WireGuard sets its peers, and reconciles the
/// routes to other nodes.
async fn apply_routes(
    handle: &rtnetlink::Handle,
    (pod_cidr, pod_cidr6): (Ipv4Net, Option<Ipv6Net>),
    desired: &BTreeMap<IpNet, routes::Next>,
    overlay: Option<&Overlay>,
    wireguard: Option<&mut Encryption>,
    peering: Peering<'_>,
) -> anyhow::Result<(usize, usize)> {
    let path = match overlay {
        None => RoutePath::Native,
        Some(o) => match &o.encap {
            Encap::Geneve { port } => RoutePath::Geneve(Tunnel {
                index: overlay::ensure(handle, *port, o.mtu, o.address, o.address6).await?,
                local: o.local,
                address: o.address,
                address6: o.address6,
            }),
            Encap::WireGuard { port, key, .. } => {
                let state = wireguard.context("no generic netlink connection for WireGuard")?;
                let index = set_peers(handle, state, o, *port, key, &peering).await?;
                RoutePath::WireGuard {
                    index,
                    address: o.address,
                    address6: o.address6,
                }
            }
        },
    };
    Ok(routes::reconcile(handle, pod_cidr, pod_cidr6, desired, &path).await?)
}

/// Puts the WireGuard device back if needed and makes its peers the nodes that published a
/// key. Returns the device's index.
async fn set_peers(
    handle: &rtnetlink::Handle,
    state: &mut Encryption,
    o: &Overlay,
    port: u16,
    key: &PrivateKey,
    peering: &Peering<'_>,
) -> anyhow::Result<u32> {
    let ready = wireguard::ensure(
        handle,
        &mut state.client,
        port,
        o.mtu,
        o.address,
        o.address6,
        key,
    )
    .await?;
    let (wanted, skipped) = wireguard::wanted(
        peering.own,
        &ready.public,
        port,
        peering.nodes.iter().copied(),
        peering.cluster6,
    );
    if skipped != state.skipped {
        for s in &skipped {
            warn!(node = %s.node, "not a WireGuard peer: {}", s.reason);
        }
        state.skipped = skipped;
    }
    let plan = wireguard::plan(&ready.peers, &wanted);
    if !plan.is_empty() {
        state.client.apply(ready.index, &plan).await?;
        info!(
            set = plan.set.len(),
            removed = plan.remove.len(),
            peers = wanted.len(),
            "WireGuard peers updated"
        );
    }
    peering
        .metrics
        .wireguard_peers
        .set(i64::try_from(wanted.len()).unwrap_or(i64::MAX));
    Ok(ready.index)
}

/// Waits until the node has a pod CIDR, with an IPv6 cluster CIDR an IPv6 pod CIDR inside it,
/// and with an overlay or BGP an `InternalIP`.
async fn wait_for_node(
    nodes: &Api<Node>,
    config: &Config,
) -> ((Ipv4Net, Option<Ipv6Net>), Option<Ipv4Addr>) {
    let need_ip = !matches!(config.routing, Routing::Native) || config.bgp.is_some();
    loop {
        match nodes.get(&config.node_name).await {
            Ok(node) => match (
                routes::pod_cidrs(&node, config.cluster_cidr6),
                routes::internal_ip(&node),
            ) {
                (Ok((cidr, cidr6)), ip) if ip.is_some() || !need_ip => {
                    info!(pod_cidr = %cidr, pod_cidr6 = ?cidr6, "node pod CIDR");
                    return ((cidr, cidr6), ip);
                }
                (Err(waiting), _) => info!("{waiting}"),
                (Ok(_), _) => info!(
                    "waiting for the node's InternalIP, the overlay's address and BGP router ID"
                ),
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

/// Warns when the node does not forward pod traffic, of IPv6 too with `ipv6`. Turning it on
/// is left to the node's configuration: for IPv6 it also changes how router advertisements
/// are treated.
fn check_forwarding(ipv6: bool) {
    let sysctls = [
        ("net.ipv4.ip_forward", "/proc/sys/net/ipv4/ip_forward"),
        (
            "net.ipv6.conf.all.forwarding",
            "/proc/sys/net/ipv6/conf/all/forwarding",
        ),
    ];
    for (name, path) in sysctls.iter().take(if ipv6 { 2 } else { 1 }) {
        match std::fs::read_to_string(path) {
            Ok(v) if v.trim() == "1" => {}
            Ok(_) => {
                warn!("{name} is 0: pods cannot reach other nodes until it is enabled");
            }
            Err(e) => warn!(error = %e, "cannot read {name}"),
        }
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
