//! The kernel side of the flow observer: loads the eBPF programs (`bpf/datapath.bpf.c`),
//! attaches them to both hooks of every pod interface through TCX links the agent holds, and
//! reads their events. The links close with the agent, so a stopped agent leaves no program
//! behind. Nothing here can stop the agent: failures are logged and reported to flow
//! requests, and pod networking carries on.

use std::collections::HashMap;
use std::net::Ipv4Addr;
use std::os::fd::AsFd;
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use anyhow::{Context, anyhow, bail};
use aya::maps::{MapData, PerCpuArray, RingBuf};
use aya::programs::tc::SchedClassifierLinkId;
use aya::programs::{LinkOrder, SchedClassifier, TcAttach, TcAttachType};
use aya::util::KernelVersion;
use aya::{Ebpf, EbpfLoader};
use futures::{StreamExt, TryStreamExt};
use nix::errno::Errno;
use nix::poll::{PollFd, PollFlags};
use plexus_api::PodName;
use rtnetlink::packet_core::{NetlinkMessage, NetlinkPayload};
use rtnetlink::packet_route::RouteNetlinkMessage;
use rtnetlink::packet_route::link::{LinkAttribute, LinkMessage};
use rtnetlink::{Handle, MulticastGroup};
use tokio::sync::mpsc;
use tracing::{debug, info, warn};

use crate::flows::{self, RawEvent};
use crate::server::Shared;

/// The programs and the hook of the pod interface each runs on.
const PROGRAMS: [(&str, TcAttachType); 2] = [
    ("from_pod", TcAttachType::Ingress),
    ("to_pod", TcAttachType::Egress),
];

/// The prefix of the host side of every pod's veth (`plexus_api::Names`).
const POD_INTERFACE: &str = "plx";

/// How often the kernel's lost-event counter is read into the metric.
const LOST_READ: Duration = Duration::from_secs(1);

/// The shortest time between two warnings about lost events.
const LOST_WARNING: Duration = Duration::from_secs(30);

/// The observer's state, as flow requests and metrics see it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum State {
    /// Turned off in the settings.
    Off,
    /// Loading and attaching.
    Starting,
    /// Attached and reading events.
    Running,
    /// It could not run, and why.
    Unavailable(String),
}

impl State {
    /// Why flows cannot be served, or `None` while the observer runs.
    #[must_use]
    pub fn problem(&self) -> Option<String> {
        match self {
            Self::Running => None,
            Self::Off => Some("the flow observer is off (flows.enabled=false)".into()),
            Self::Starting => Some("the flow observer is starting".into()),
            Self::Unavailable(why) => Some(format!("the flow observer is unavailable: {why}")),
        }
    }
}

/// Runs the observer until the agent stops. On failure it records why and returns.
pub async fn run(shared: Arc<Shared>, resync: Duration) {
    let reason = match observe(&shared, resync).await {
        Ok(()) => "it stopped".to_string(),
        Err(e) => format!("{e:#}"),
    };
    warn!(%reason, "flow observer unavailable; pod networking is unaffected");
    shared.metrics.flow_observer_up.set(0);
    shared.metrics.flow_interfaces.set(0);
    shared.set_observer(State::Unavailable(reason));
}

async fn observe(shared: &Shared, resync: Duration) -> anyhow::Result<()> {
    let (mut kernel, events, lost) = Kernel::load()?;
    let (sender, mut batches) = mpsc::channel(64);
    std::thread::Builder::new()
        .name("flow-events".into())
        .spawn(move || read_events(events, &sender))
        .context("starting the flow event reader")?;
    let (connection, handle, mut links) =
        rtnetlink::new_multicast_connection(&[MulticastGroup::Link])
            .context("subscribing to link events")?;
    tokio::spawn(connection);
    kernel.scan(&handle, shared).await?;
    shared.metrics.flow_observer_up.set(1);
    shared.set_observer(State::Running);
    info!(interfaces = kernel.attached.len(), "flow observer running");

    let mut resync = tokio::time::interval(resync);
    resync.tick().await;
    let mut lost_read = tokio::time::interval(LOST_READ);
    lost_read.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    let mut lost_events = Lost::default();
    let mut link_events = true;
    loop {
        tokio::select! {
            batch = batches.recv() => match batch {
                Some(batch) => publish(shared, &kernel, &batch).await,
                None => bail!("the flow event reader stopped"),
            },
            message = links.next(), if link_events => {
                if let Some((message, _)) = message {
                    kernel.on_link_message(message, shared);
                } else {
                    warn!("link events ended; new pod interfaces are found at each resync only");
                    link_events = false;
                }
            }
            _ = resync.tick() => {
                if let Err(e) = kernel.scan(&handle, shared).await {
                    warn!(error = %format!("{e:#}"), "listing pod interfaces failed; retrying at the next resync");
                }
            }
            _ = lost_read.tick() => count_lost(&lost, &mut lost_events, shared),
        }
    }
}

/// Reads the ring buffer on a thread of its own, woken by the kernel through poll(2), and hands
/// the events over in batches. Returns when the receiver is gone or polling fails.
fn read_events(mut ring: RingBuf<MapData>, batches: &mpsc::Sender<Vec<RawEvent>>) {
    loop {
        let mut fds = [PollFd::new(ring.as_fd(), PollFlags::POLLIN)];
        match nix::poll::poll(&mut fds, 1000u16) {
            Ok(_) | Err(Errno::EINTR) => {}
            Err(e) => {
                warn!(error = %e, "polling the flow ring buffer failed");
                return;
            }
        }
        let mut batch = Vec::new();
        while let Some(item) = ring.next() {
            if let Some(event) = flows::decode(&item) {
                batch.push(event);
            } else {
                debug!(len = item.len(), "ignored a malformed flow event");
            }
        }
        let gone = if batch.is_empty() {
            batches.is_closed()
        } else {
            batches.blocking_send(batch).is_err()
        };
        if gone {
            return;
        }
    }
}

/// Turns events into flows and hands them to the flow log.
async fn publish(shared: &Shared, kernel: &Kernel, batch: &[RawEvent]) {
    if batch.is_empty() {
        return;
    }
    let pods: HashMap<Ipv4Addr, PodName> = shared
        .pool
        .lock()
        .await
        .leases()
        .into_iter()
        .filter(|lease| !lease.pod.name.is_empty())
        .map(|lease| {
            (
                lease.ip,
                PodName {
                    namespace: lease.pod.namespace,
                    name: lease.pod.name,
                },
            )
        })
        .collect();
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| u64::try_from(d.as_millis()).unwrap_or(u64::MAX));
    for event in batch {
        let interface = kernel.attached.get(&event.ifindex).map_or_else(
            || format!("ifindex {}", event.ifindex),
            |attached| attached.name.clone(),
        );
        shared.flows.push(flows::flow(
            event,
            &shared.about.node,
            &interface,
            now,
            &pods,
        ));
    }
    shared
        .metrics
        .flow_events
        .inc_by(u64::try_from(batch.len()).unwrap_or(u64::MAX));
}

/// Adds the events the kernel dropped since the last read to the metric, and warns about them
/// when a warning is due.
fn count_lost(counter: &PerCpuArray<MapData, u64>, lost: &mut Lost, shared: &Shared) {
    match counter.get(&0, 0) {
        Ok(per_cpu) => {
            let (new, warning) = lost.update(per_cpu.iter().sum(), Instant::now());
            if new > 0 {
                shared.metrics.flow_events_lost.inc_by(new);
            }
            if let Some(count) = warning {
                warn!(
                    lost = count,
                    "the flow ring buffer was full; some flow events were dropped"
                );
            }
        }
        Err(e) => debug!(error = %e, "reading the lost-event counter failed"),
    }
}

/// The events the kernel dropped: those already counted, and those not yet in a warning.
#[derive(Debug, Default)]
struct Lost {
    counted: u64,
    unwarned: u64,
    warned: Option<Instant>,
}

impl Lost {
    /// Takes the kernel's total at `now`. Returns the events to add to the metric, and the
    /// events to warn about when a warning is due: at the first loss, then at most once per
    /// [`LOST_WARNING`].
    fn update(&mut self, total: u64, now: Instant) -> (u64, Option<u64>) {
        let new = total.saturating_sub(self.counted);
        self.counted = self.counted.max(total);
        self.unwarned += new;
        let due = self.unwarned > 0
            && self
                .warned
                .is_none_or(|at| now.duration_since(at) >= LOST_WARNING);
        if !due {
            return (new, None);
        }
        self.warned = Some(now);
        (new, Some(std::mem::take(&mut self.unwarned)))
    }
}

/// A pod interface the programs are attached to.
#[derive(Debug)]
struct Attached {
    name: String,
    links: Vec<(&'static str, SchedClassifierLinkId)>,
}

/// The loaded programs and the interfaces they are attached to.
struct Kernel {
    ebpf: Ebpf,
    attached: HashMap<u32, Attached>,
}

impl Kernel {
    fn load() -> anyhow::Result<(Self, RingBuf<MapData>, PerCpuArray<MapData, u64>)> {
        let version =
            KernelVersion::current().map_err(|e| anyhow!("reading the kernel version: {e}"))?;
        if version < KernelVersion::new(6, 6, 0) {
            bail!("Linux {version} is older than 6.6, which the observer's TCX links need");
        }
        let mut ebpf = EbpfLoader::new()
            .override_global("OBSERVE", &1u8, true)
            .load(aya::include_bytes_aligned!(concat!(
                env!("OUT_DIR"),
                "/datapath.bpf.o"
            )))
            .context("loading the eBPF maps and programs")?;
        for (name, _) in PROGRAMS {
            program(&mut ebpf, name)?
                .load()
                .with_context(|| format!("loading {name} into the kernel"))?;
        }
        let events = RingBuf::try_from(ebpf.take_map("EVENTS").context("no EVENTS map")?)
            .context("opening the flow ring buffer")?;
        let lost = PerCpuArray::try_from(ebpf.take_map("LOST").context("no LOST map")?)
            .context("opening the lost-event counter")?;
        Ok((
            Self {
                ebpf,
                attached: HashMap::new(),
            },
            events,
            lost,
        ))
    }

    /// Attaches to every pod interface not yet observed and forgets those that are gone.
    async fn scan(&mut self, handle: &Handle, shared: &Shared) -> anyhow::Result<()> {
        let mut present = HashMap::new();
        let mut links = handle.link().get().execute();
        while let Some(link) = links.try_next().await.context("listing interfaces")? {
            if let Some(name) = pod_interface(&link) {
                present.insert(link.header.index, name);
            }
        }
        let gone: Vec<u32> = self
            .attached
            .keys()
            .filter(|index| !present.contains_key(index))
            .copied()
            .collect();
        for index in gone {
            self.forget(index);
        }
        for (index, name) in present {
            self.attach(index, &name);
        }
        self.report(shared);
        Ok(())
    }

    fn on_link_message(&mut self, message: NetlinkMessage<RouteNetlinkMessage>, shared: &Shared) {
        match message.payload {
            NetlinkPayload::InnerMessage(RouteNetlinkMessage::NewLink(link)) => {
                if let Some(name) = pod_interface(&link) {
                    self.attach(link.header.index, &name);
                }
            }
            NetlinkPayload::InnerMessage(RouteNetlinkMessage::DelLink(link)) => {
                self.forget(link.header.index);
            }
            _ => return,
        }
        self.report(shared);
    }

    fn attach(&mut self, index: u32, name: &str) {
        if self.attached.contains_key(&index) {
            return;
        }
        let mut links = Vec::new();
        for (program_name, hook) in PROGRAMS {
            let attached = program(&mut self.ebpf, program_name).and_then(|program| {
                program
                    .attach(
                        index,
                        TcAttach::Tcx {
                            attach_type: hook,
                            order: LinkOrder::default(),
                        },
                    )
                    .map_err(anyhow::Error::from)
            });
            match attached {
                Ok(link) => links.push((program_name, link)),
                Err(e) => {
                    // An interface that went away between the event and the attach is normal.
                    warn!(interface = name, error = %format!("{e:#}"), "cannot observe the interface");
                    self.detach(links);
                    return;
                }
            }
        }
        debug!(interface = name, index, "observing");
        self.attached.insert(
            index,
            Attached {
                name: name.into(),
                links,
            },
        );
    }

    fn forget(&mut self, index: u32) {
        if let Some(attached) = self.attached.remove(&index) {
            debug!(interface = %attached.name, index, "interface gone");
            self.detach(attached.links);
        }
    }

    /// Closes the links. The kernel has already removed them if the interface is gone.
    fn detach(&mut self, links: Vec<(&'static str, SchedClassifierLinkId)>) {
        for (program_name, link) in links {
            if let Ok(program) = program(&mut self.ebpf, program_name) {
                let _ = program.detach(link);
            }
        }
    }

    fn report(&self, shared: &Shared) {
        shared
            .metrics
            .flow_interfaces
            .set(i64::try_from(self.attached.len()).unwrap_or(i64::MAX));
    }
}

fn program<'a>(ebpf: &'a mut Ebpf, name: &str) -> anyhow::Result<&'a mut SchedClassifier> {
    ebpf.program_mut(name)
        .with_context(|| format!("no program {name}"))?
        .try_into()
        .with_context(|| format!("{name} is not a traffic-control program"))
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn warnings_about_lost_events_are_limited() {
        let start = Instant::now();
        let at = |seconds| start + Duration::from_secs(seconds);
        let mut lost = Lost::default();
        assert_eq!(lost.update(0, at(0)), (0, None), "nothing lost");
        assert_eq!(
            lost.update(5, at(1)),
            (5, Some(5)),
            "the first loss warns at once"
        );
        assert_eq!(lost.update(8, at(2)), (3, None), "counted, not warned");
        assert_eq!(lost.update(10, at(3)), (2, None));
        assert_eq!(
            lost.update(10, at(30)),
            (0, None),
            "30 seconds have not passed"
        );
        assert_eq!(
            lost.update(10, at(31)),
            (0, Some(5)),
            "one warning for the losses since the last one"
        );
        assert_eq!(
            lost.update(10, at(70)),
            (0, None),
            "nothing new to warn about"
        );
        assert_eq!(
            lost.update(11, at(71)),
            (1, Some(1)),
            "a loss after a quiet spell"
        );
    }
}
