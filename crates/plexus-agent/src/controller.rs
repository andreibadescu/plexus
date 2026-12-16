//! Drives the datapath: attaches its programs to every pod interface, keeps the policy maps in
//! line with the cluster, answers the plugin's `attach` requests and hands flow events to the
//! flow log. One task owns the [`Datapath`], so the maps are written in one place.

use std::collections::{HashMap, HashSet};
use std::net::IpAddr;
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};

use anyhow::{Context, bail};
use futures::{StreamExt, TryStreamExt};
use plexus_api::{Attachment, Names};
use rtnetlink::packet_core::{NetlinkMessage, NetlinkPayload};
use rtnetlink::packet_route::RouteNetlinkMessage;
use rtnetlink::packet_route::address::AddressAttribute;
use rtnetlink::packet_route::link::{LinkAttribute, LinkMessage};
use rtnetlink::{Handle, MulticastGroup};
use tokio::sync::{mpsc, oneshot};
use tracing::{debug, info, warn};

use crate::cluster::Caches;
use crate::datapath::{Datapath, Events};
use crate::observer::{self, Lost};
use crate::policy::{self, Numbering};
use crate::server::Shared;

/// The prefix of the host side of every pod's veth (`plexus_api::Names`).
const POD_INTERFACE: &str = "plx";

/// How often the kernel's counters are read into the metrics.
const COUNTER_READ: Duration = Duration::from_secs(1);

/// How long changes in the cluster are gathered before the maps are recomputed.
const SETTLE: Duration = Duration::from_millis(200);

/// How long an `attach` request waits for the pod to reach the caches.
const ATTACH_WAIT: Duration = Duration::from_secs(10);

/// A request to attach the datapath to a new pod's interface, from the plugin's ADD.
#[derive(Debug)]
pub struct AttachRequest {
    /// The pod's attachment.
    pub attachment: Attachment,
    /// Where to answer: `Ok` once the pod's rules are written and the programs attached.
    pub reply: oneshot::Sender<Result<(), String>>,
}

struct Pending {
    request: AttachRequest,
    deadline: Instant,
}

/// The task's state.
struct Controller<'a> {
    shared: &'a Shared,
    datapath: Datapath,
    handle: Handle,
    caches: Option<Caches>,
    numbering: Numbering,
    /// Pod interfaces on the node, by index.
    present: HashMap<u32, String>,
    /// Whether the maps have been written from complete caches, or policy is off.
    ready: bool,
    pending: Vec<Pending>,
    drops: (Lost, Lost),
}

/// Runs the datapath until the agent stops. Returns an error if it cannot carry on; with
/// policy on, the agent then stops too.
///
/// # Errors
///
/// Fails if link events cannot be subscribed to or the event reader stops.
pub async fn run(
    shared: Arc<Shared>,
    datapath: Datapath,
    events: Option<Events>,
    caches: Option<Caches>,
    mut attach: mpsc::Receiver<AttachRequest>,
    resync: Duration,
) -> anyhow::Result<()> {
    let (sender, mut batches) = mpsc::channel(64);
    let mut lost = None;
    if let Some(events) = events {
        let ring = events.ring;
        lost = Some(events.lost);
        std::thread::Builder::new()
            .name("flow-events".into())
            .spawn(move || observer::read_events(ring, &sender))
            .context("starting the flow event reader")?;
    }
    let (connection, handle, mut links) =
        rtnetlink::new_multicast_connection(&[MulticastGroup::Link])
            .context("subscribing to link events")?;
    tokio::spawn(connection);
    let enforce = caches.is_some();
    let mut controller = Controller {
        shared: &shared,
        numbering: Numbering::above(datapath.largest_identity()),
        datapath,
        handle,
        caches,
        present: HashMap::new(),
        ready: !enforce,
        pending: Vec::new(),
        drops: (Lost::default(), Lost::default()),
    };
    controller.scan().await?;
    controller.sync().await;
    if controller.ready {
        controller.started();
    }

    let changed = controller.caches.as_ref().map(|c| Arc::clone(&c.changed));
    let mut resync = tokio::time::interval(resync);
    resync.tick().await;
    let mut counters = tokio::time::interval(COUNTER_READ);
    counters.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    let mut lost_events = Lost::default();
    let mut settle: Option<tokio::time::Instant> = None;
    let mut link_events = true;
    loop {
        let settled = async {
            match settle {
                Some(at) => tokio::time::sleep_until(at).await,
                None => std::future::pending().await,
            }
        };
        let cluster_changed = async {
            match &changed {
                Some(notify) => notify.notified().await,
                None => std::future::pending().await,
            }
        };
        tokio::select! {
            batch = batches.recv(), if lost.is_some() => match batch {
                Some(batch) => observer::publish(&shared, &controller.datapath, &batch).await,
                None => bail!("the flow event reader stopped"),
            },
            message = links.next(), if link_events => {
                if let Some((message, _)) = message {
                    controller.on_link_message(message).await;
                } else {
                    warn!("link events ended; new pod interfaces are found at each resync only");
                    link_events = false;
                }
            }
            () = cluster_changed => {
                settle.get_or_insert_with(|| tokio::time::Instant::now() + SETTLE);
            }
            () = settled => {
                settle = None;
                controller.sync().await;
            }
            request = attach.recv() => {
                if let Some(request) = request {
                    controller.on_attach(request).await;
                }
            }
            _ = resync.tick() => {
                if let Err(e) = controller.scan().await {
                    warn!(error = %format!("{e:#}"), "listing pod interfaces failed; retrying at the next resync");
                }
                controller.sync().await;
            }
            _ = counters.tick() => {
                if let Some(lost) = &lost {
                    observer::count_lost(lost, &mut lost_events, &shared);
                }
                controller.count_drops();
                controller.expire_pending();
            }
        }
    }
}

impl Controller<'_> {
    /// Lists the pod interfaces on the node.
    async fn scan(&mut self) -> anyhow::Result<()> {
        let mut present = HashMap::new();
        let mut links = self.handle.link().get().execute();
        while let Some(link) = links.try_next().await.context("listing interfaces")? {
            if let Some(name) = pod_interface(&link) {
                present.insert(link.header.index, name);
            }
        }
        self.present = present;
        Ok(())
    }

    /// Recomputes and writes the policy maps, then attaches to new interfaces and forgets
    /// those that are gone. With policy on, nothing changes until the caches are complete.
    async fn sync(&mut self) {
        // The pods whose labels the maps were computed with.
        let mut known = HashSet::new();
        if let Some(caches) = &self.caches {
            if !caches.synced() {
                return;
            }
            let cluster = caches.snapshot();
            known = cluster
                .pods
                .iter()
                .map(|p| (p.namespace.clone(), p.name.clone()))
                .collect();
            let leases = self.shared.pool.lock().await.leases();
            let by_host: HashMap<String, &plexus_api::Lease> = leases
                .iter()
                .map(|l| (Names::new(&l.attachment).host, l))
                .collect();
            let locals: Vec<policy::Local> = self
                .present
                .iter()
                .map(|(&ifindex, name)| {
                    let lease = by_host.get(name);
                    policy::Local {
                        ifindex,
                        ip: lease.map(|l| l.ip),
                        ip6: lease.and_then(|l| l.ip6),
                        pod: lease
                            .filter(|l| !l.pod.name.is_empty())
                            .map(|l| (l.pod.namespace.clone(), l.pod.name.clone())),
                    }
                })
                .collect();
            let host = match host_addresses(&self.handle).await {
                Ok(host) => host,
                Err(e) => {
                    warn!(error = %format!("{e:#}"), "listing the node's addresses failed; keeping the policy maps");
                    self.shared.metrics.policy_sync(false);
                    return;
                }
            };
            let desired = policy::compute(&cluster, &locals, &host, &mut self.numbering);
            match self.datapath.apply(&desired) {
                Ok(changes) => {
                    self.shared.metrics.policy_sync(true);
                    if changes > 0 {
                        debug!(changes, "policy maps updated");
                    }
                }
                Err(e) => {
                    self.shared.metrics.policy_sync(false);
                    warn!(error = %format!("{e:#}"), "writing the policy maps failed; retrying at the next change");
                }
            }
            let (egress, ingress) = self.datapath.state().isolated();
            self.shared
                .metrics
                .policy_state(egress, ingress, self.datapath.state().rules.len());
        }
        let gone: Vec<u32> = self
            .datapath
            .attached
            .keys()
            .filter(|index| !self.present.contains_key(index))
            .copied()
            .collect();
        for index in gone {
            self.datapath.forget(index);
        }
        let new: Vec<(u32, String)> = self
            .present
            .iter()
            .filter(|(index, _)| !self.datapath.attached.contains_key(index))
            .map(|(index, name)| (*index, name.clone()))
            .collect();
        for (index, name) in new {
            // An interface that went away between the listing and the attach is normal.
            if let Err(e) = self.datapath.attach(index, &name) {
                warn!(interface = %name, error = %format!("{e:#}"), "cannot attach the datapath");
            }
        }
        self.datapath.remove_stale_pins(&self.present);
        self.shared
            .metrics
            .flow_interfaces
            .set(i64::try_from(self.datapath.attached.len()).unwrap_or(i64::MAX));
        if !self.ready && self.caches.as_ref().is_some_and(Caches::synced) {
            self.ready = true;
            self.started();
        }
        self.answer_pending(&known).await;
    }

    /// Marks the datapath ready once it runs on every pod interface.
    fn started(&self) {
        self.shared.datapath_ready.store(true, Ordering::Release);
        if self.shared.observing() {
            self.shared.metrics.flow_observer_up.set(1);
            self.shared.set_observer(observer::State::Running);
        }
        info!(
            interfaces = self.datapath.attached.len(),
            policy = self.caches.is_some(),
            "datapath running"
        );
    }

    async fn on_link_message(&mut self, message: NetlinkMessage<RouteNetlinkMessage>) {
        let changed = match message.payload {
            NetlinkPayload::InnerMessage(RouteNetlinkMessage::NewLink(link)) => {
                pod_interface(&link)
                    .is_some_and(|name| self.present.insert(link.header.index, name).is_none())
            }
            NetlinkPayload::InnerMessage(RouteNetlinkMessage::DelLink(link)) => {
                self.present.remove(&link.header.index).is_some()
            }
            _ => false,
        };
        if changed {
            // A new interface's rules are written before its programs are attached.
            self.sync().await;
        }
    }

    async fn on_attach(&mut self, request: AttachRequest) {
        self.pending.push(Pending {
            request,
            deadline: Instant::now() + ATTACH_WAIT,
        });
        if self.ready {
            // The interface may not have been announced yet.
            if let Err(e) = self.scan().await {
                warn!(error = %format!("{e:#}"), "listing pod interfaces failed");
            }
            self.sync().await;
        }
    }

    /// Answers the requests whose interfaces are attached, with rules computed from their
    /// pod's labels. `known` holds the pods the last computation saw.
    async fn answer_pending(&mut self, known: &HashSet<(String, String)>) {
        if !self.ready || self.pending.is_empty() {
            return;
        }
        let leases = self.shared.pool.lock().await.leases();
        let pending = std::mem::take(&mut self.pending);
        for p in pending {
            let attachment = &p.request.attachment;
            let host = Names::new(attachment).host;
            let attached = self.datapath.attached.values().any(|a| a.name == host);
            // Rules for a pod the caches did not hold yet could not isolate it, and a lease
            // without the pod's name (made while policy was off) matches no pod at all.
            let pod_known = self.caches.is_none()
                || leases
                    .iter()
                    .find(|l| &l.attachment == attachment)
                    .is_some_and(|l| {
                        known.contains(&(l.pod.namespace.clone(), l.pod.name.clone()))
                    });
            if attached && pod_known {
                let _ = p.request.reply.send(Ok(()));
            } else {
                self.pending.push(p);
            }
        }
    }

    /// Refuses the requests that waited too long.
    fn expire_pending(&mut self) {
        let now = Instant::now();
        let (expired, waiting): (Vec<Pending>, Vec<Pending>) = std::mem::take(&mut self.pending)
            .into_iter()
            .partition(|p| now >= p.deadline);
        self.pending = waiting;
        for p in expired {
            let why = if self.ready {
                "the pod's interface or its object in the Kubernetes API did not appear in time"
            } else {
                "the datapath is not ready yet"
            };
            warn!(container = %p.request.attachment.container_id, why, "refusing to attach");
            let _ = p.request.reply.send(Err(why.into()));
        }
    }

    fn count_drops(&mut self) {
        let (egress, ingress) = self.datapath.drops();
        let now = Instant::now();
        let (new_egress, _) = self.drops.0.update(egress, now);
        let (new_ingress, _) = self.drops.1.update(ingress, now);
        self.shared.metrics.policy_drops(new_egress, new_ingress);
    }
}

/// The node's own addresses, of both families, link-local IPv6 addresses included.
async fn host_addresses(handle: &Handle) -> anyhow::Result<Vec<IpAddr>> {
    let mut out = Vec::new();
    let mut addresses = handle.address().get().execute();
    while let Some(message) = addresses.try_next().await.context("listing addresses")? {
        for attribute in &message.attributes {
            if let AddressAttribute::Address(ip) | AddressAttribute::Local(ip) = attribute {
                out.push(*ip);
            }
        }
    }
    out.sort_unstable();
    out.dedup();
    Ok(out)
}

/// The interface's name if it is the host side of a pod's veth.
fn pod_interface(link: &LinkMessage) -> Option<String> {
    link.attributes
        .iter()
        .find_map(|attribute| match attribute {
            LinkAttribute::IfName(name) if name.starts_with(POD_INTERFACE) => Some(name.clone()),
            _ => None,
        })
}
