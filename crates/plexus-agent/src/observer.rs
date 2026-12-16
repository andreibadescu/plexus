//! The reading side of the flow observer: the ring buffer reader, flows labelled with pods
//! for the flow log, and the counter of events lost to a full ring buffer. The programs and
//! their links live in `datapath.rs`. Nothing here can stop the agent: failures are logged
//! and reported to flow requests, and pod networking carries on.

use std::collections::HashMap;
use std::net::IpAddr;
use std::os::fd::AsFd;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use aya::maps::{MapData, PerCpuArray, RingBuf};
use nix::errno::Errno;
use nix::poll::{PollFd, PollFlags};
use plexus_api::PodName;
use tokio::sync::mpsc;
use tracing::{debug, warn};

use crate::datapath::Datapath;
use crate::flows::{self, RawEvent};
use crate::server::Shared;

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

/// Records that the observer cannot run, and why.
pub fn unavailable(shared: &Shared, reason: &str) {
    warn!(%reason, "flow observer unavailable; pod networking is unaffected");
    shared.metrics.flow_observer_up.set(0);
    shared.metrics.flow_interfaces.set(0);
    shared.set_observer(State::Unavailable(reason.into()));
}

/// Reads the ring buffer on a thread of its own, woken by the kernel through poll(2), and hands
/// the events over in batches. Returns when the receiver is gone or polling fails.
pub fn read_events(mut ring: RingBuf<MapData>, batches: &mpsc::Sender<Vec<RawEvent>>) {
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
pub async fn publish(shared: &Shared, datapath: &Datapath, batch: &[RawEvent]) {
    if batch.is_empty() {
        return;
    }
    let pods: HashMap<IpAddr, PodName> = shared
        .pool
        .lock()
        .await
        .leases()
        .into_iter()
        .filter(|lease| !lease.pod.name.is_empty())
        .flat_map(|lease| {
            let name = PodName {
                namespace: lease.pod.namespace,
                name: lease.pod.name,
            };
            let ip6 = lease.ip6.map(|ip6| (IpAddr::V6(ip6), name.clone()));
            std::iter::once((IpAddr::V4(lease.ip), name)).chain(ip6)
        })
        .collect();
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| u64::try_from(d.as_millis()).unwrap_or(u64::MAX));
    for event in batch {
        let interface = datapath.attached.get(&event.ifindex).map_or_else(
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
pub fn count_lost(counter: &PerCpuArray<MapData, u64>, lost: &mut Lost, shared: &Shared) {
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

/// Something the kernel counts, such as lost events or dropped packets: what was already
/// counted, and what is not yet in a warning.
#[derive(Debug, Default)]
pub struct Lost {
    counted: u64,
    unwarned: u64,
    warned: Option<Instant>,
}

impl Lost {
    /// Takes the kernel's total at `now`. Returns the events to add to the metric, and the
    /// events to warn about when a warning is due: at the first loss, then at most once per
    /// [`LOST_WARNING`].
    pub fn update(&mut self, total: u64, now: Instant) -> (u64, Option<u64>) {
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
