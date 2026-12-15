//! The kernel side of Service load balancing: loads the programs of `bpf/services.bpf.c`,
//! attaches the socket programs to the root of the node's cgroup hierarchy and the interface
//! programs to the node's interfaces, all through links pinned under
//! `PIN_ROOT/NODE/services/links`, and writes the frontend and backend maps pinned under
//! `PIN_ROOT/NODE/services/v1`. Services keep working while no agent runs; a new agent reuses
//! the maps and replaces the program of each pinned link atomically.

use std::collections::{BTreeSet, HashMap, HashSet};
use std::fs::File;
use std::net::{IpAddr, Ipv4Addr};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};

use anyhow::{Context, anyhow, bail};
use aya::maps::{HashMap as BpfHashMap, MapData};
use aya::programs::cgroup_sock_addr::CgroupSockAddrLink;
use aya::programs::links::{FdLink, PinnedLink};
use aya::programs::{CgroupAttachMode, CgroupSockAddr, SchedClassifier, TcAttachType};
use aya::util::KernelVersion;
use aya::{Ebpf, EbpfLoader};
use futures::TryStreamExt;
use rtnetlink::Handle;
use rtnetlink::packet_route::address::{AddressAttribute, AddressScope};
use rtnetlink::packet_route::link::LinkAttribute;
use tracing::{debug, info, warn};

use crate::cluster::Caches;
use crate::datapath::{BPF_FS, bpf_fs_mounted, create_dir, pin_attach};
use crate::masq::FIRST_MASQUERADE_PORT;
use crate::policy::{TCP, UDP};
use crate::server::Shared;
use crate::services::{self, Backend, Change, Frontend, Scope, SetNumbers, Table};

/// The layout version of the pinned maps. Change it with any change to their keys or values.
const MAPS_VERSION: &str = "v1";

/// The pinned maps.
const PINNED_MAPS: [&str; 6] = [
    "SERVICES",
    "BACKENDS",
    "SOCK_REVNAT",
    "SOCK_STICKY",
    "NAT_FWD",
    "NAT_REV",
];

/// The socket programs, attached to the root cgroup.
const SOCKET_PROGRAMS: [&str; 4] = [
    "sock_connect",
    "sock_sendmsg",
    "sock_recvmsg",
    "sock_getpeername",
];

/// The interface programs and the hook of the node interface each runs on.
const INTERFACE_PROGRAMS: [(&str, TcAttachType); 2] = [
    ("from_network", TcAttachType::Ingress),
    ("to_network", TcAttachType::Egress),
];

/// The prefix of the host side of every pod's veth (`plexus_api::Names`).
const POD_INTERFACE: &str = "plx";

/// How long changes to Services and endpoint slices are gathered before the maps are
/// recomputed.
const SETTLE: Duration = Duration::from_millis(200);

/// `struct backend` flag: the backend runs on this node.
const BACKEND_LOCAL: u16 = 1;

/// Where the balancer keeps its pins and finds the cgroup hierarchy.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Options {
    /// The balancer's pin directory, `PIN_ROOT/NODE/services`.
    pub pins: PathBuf,
    /// The root of the node's cgroup v2 hierarchy, as mounted.
    pub cgroup: PathBuf,
}

/// The maps the agent writes and clears.
struct Maps {
    services: BpfHashMap<MapData, [u8; 8], [u8; 8]>,
    backends: BpfHashMap<MapData, [u8; 8], [u8; 8]>,
    sticky: BpfHashMap<MapData, [u8; 16], [u8; 8]>,
    nat_fwd: BpfHashMap<MapData, [u8; 16], [u8; 8]>,
    nat_rev: BpfHashMap<MapData, [u8; 16], [u8; 8]>,
}

/// The loaded programs, the node interfaces they are attached to and the maps.
pub struct Balancer {
    ebpf: Ebpf,
    pins: PathBuf,
    maps: Maps,
    /// What the maps hold.
    current: Table,
    numbers: SetNumbers,
    /// Node interfaces with the interface programs, by index.
    attached: HashMap<u32, String>,
    /// The backends flows could keep at the last sync; `None` until the first.
    kept: Option<Kept>,
    /// When flows were last scanned.
    scanned: Option<Instant>,
    /// The frontends from outside left out at the last sync.
    refused: Vec<Frontend>,
}

/// The backends flows from outside may keep.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
struct Kept {
    /// Backends in a set: UDP flows and unconnected UDP sockets' choices keep these.
    chosen: HashSet<(Ipv4Addr, u16)>,
    /// Those and every backend an endpoint slice lists: TCP flows keep these.
    listed: HashSet<(Ipv4Addr, u16)>,
}

impl Kept {
    /// Whether a flow of `protocol` may keep going to `backend`.
    fn keeps(&self, protocol: u8, backend: (Ipv4Addr, u16)) -> bool {
        if protocol == TCP {
            self.listed.contains(&backend)
        } else {
            self.chosen.contains(&backend)
        }
    }

    /// Whether every backend `earlier` kept is still kept, so no flow needs clearing.
    fn covers(&self, earlier: &Self) -> bool {
        earlier.chosen.is_subset(&self.chosen) && earlier.listed.is_subset(&self.listed)
    }
}

/// How long a scan is trusted. Iterating a least-recently-used table while the datapath adds
/// entries can skip some, so a stale flow may survive one scan.
const RESCAN: Duration = Duration::from_secs(300);

/// Whether to scan the flows: on the first sync, when a backend stopped being kept, and when
/// the last scan is [`RESCAN`] old.
fn needs_scan(earlier: Option<&Kept>, kept: &Kept, scanned: Option<Instant>, now: Instant) -> bool {
    match (earlier, scanned) {
        (Some(earlier), Some(at)) => {
            !kept.covers(earlier) || now.saturating_duration_since(at) >= RESCAN
        }
        _ => true,
    }
}

/// What to log about the refused frontends.
#[derive(Debug, PartialEq, Eq)]
enum RefusalLog {
    /// They changed and some are refused: these.
    Refused(Vec<String>),
    /// None is refused any more.
    Ended,
    /// Nothing changed.
    Quiet,
}

fn refusal_log(earlier: &[Frontend], now: &[Frontend]) -> RefusalLog {
    if earlier == now {
        RefusalLog::Quiet
    } else if now.is_empty() {
        RefusalLog::Ended
    } else {
        RefusalLog::Refused(
            now.iter()
                .map(|f| {
                    let protocol = if f.protocol == TCP { "tcp" } else { "udp" };
                    format!("{}:{}/{protocol}", f.addr, f.port)
                })
                .collect(),
        )
    }
}

/// Keys of flow entries to delete.
#[derive(Debug, Default, PartialEq, Eq)]
struct Stale {
    /// `NAT_FWD` keys: flows from outside.
    fwd: Vec<[u8; 16]>,
    /// `NAT_REV` keys: their replies.
    rev: Vec<[u8; 16]>,
    /// `SOCK_STICKY` keys: unconnected UDP sockets' choices.
    sticky: Vec<[u8; 16]>,
}

/// The entries of `NAT_FWD`, `NAT_REV` and `SOCK_STICKY` that lead to backends `kept` no longer
/// allows.
fn stale_flows(
    fwd: impl IntoIterator<Item = ([u8; 16], [u8; 8])>,
    rev: impl IntoIterator<Item = [u8; 16]>,
    sticky: impl IntoIterator<Item = ([u8; 16], [u8; 8])>,
    kept: &Kept,
) -> Stale {
    let backend = |value: &[u8; 8]| {
        let b = decode_backend(*value);
        (b.addr, b.port)
    };
    let fwd = fwd
        .into_iter()
        .filter(|(key, value)| !kept.keeps(key[12], backend(value)))
        .map(|(key, _)| key)
        .collect();
    // Reply tuples start with the backend's address, and its port follows both addresses.
    let rev = rev
        .into_iter()
        .filter(|key| {
            let addr = Ipv4Addr::new(key[0], key[1], key[2], key[3]);
            let port = u16::from_be_bytes([key[8], key[9]]);
            !kept.keeps(key[12], (addr, port))
        })
        .collect();
    // Only unconnected UDP sockets have choices.
    let sticky = sticky
        .into_iter()
        .filter(|(_, value)| !kept.keeps(UDP, backend(value)))
        .map(|(key, _)| key)
        .collect();
    Stale { fwd, rev, sticky }
}

impl std::fmt::Debug for Balancer {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Balancer")
            .field("pins", &self.pins)
            .field("frontends", &self.current.frontends.len())
            .field("attached", &self.attached)
            .finish_non_exhaustive()
    }
}

/// Removes the balancer's pins: the links, which detaches its programs, and the maps.
///
/// # Errors
///
/// Fails if the directory exists and cannot be removed.
pub fn remove_pins(pins: &Path) -> anyhow::Result<()> {
    match std::fs::remove_dir_all(pins) {
        Ok(()) => {
            info!(dir = %pins.display(), "removed the pinned Service balancer");
            Ok(())
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(e).with_context(|| format!("removing {}", pins.display())),
    }
}

impl Balancer {
    /// Loads the programs against the pinned maps, creating them if needed, and attaches the
    /// socket programs to the root cgroup.
    ///
    /// # Errors
    ///
    /// Fails on kernels older than 6.6, without cgroup v2 or a BPF file system, or when the
    /// kernel refuses a map, a program or a link.
    pub fn load(options: &Options) -> anyhow::Result<Self> {
        let version =
            KernelVersion::current().map_err(|e| anyhow!("reading the kernel version: {e}"))?;
        if version < KernelVersion::new(6, 6, 0) {
            bail!("Linux {version} is older than 6.6, which the balancer's TCX links need");
        }
        if !options.cgroup.join("cgroup.controllers").is_file() {
            bail!(
                "no cgroup v2 hierarchy is mounted at {}, where the socket programs attach",
                options.cgroup.display()
            );
        }
        if !bpf_fs_mounted() {
            bail!("no BPF file system is mounted at {BPF_FS}, where the balancer is pinned");
        }
        let map_dir = options.pins.join(MAPS_VERSION);
        create_dir(&map_dir)?;
        create_dir(&options.pins.join("links"))?;
        let mut loader = EbpfLoader::new();
        let paths: Vec<(&str, PathBuf)> = PINNED_MAPS
            .iter()
            .map(|name| (*name, map_dir.join(name)))
            .collect();
        for (name, path) in &paths {
            loader.map_pin_path(name, path.as_path());
        }
        let mut ebpf = loader
            .load(aya::include_bytes_aligned!(concat!(
                env!("OUT_DIR"),
                "/services.bpf.o"
            )))
            .context("loading the Service balancer's maps and programs")?;
        for name in SOCKET_PROGRAMS {
            socket_program(&mut ebpf, name)?
                .load()
                .with_context(|| format!("loading {name} into the kernel"))?;
        }
        for (name, _) in INTERFACE_PROGRAMS {
            interface_program(&mut ebpf, name)?
                .load()
                .with_context(|| format!("loading {name} into the kernel"))?;
        }
        let mut take = |name: &str| {
            ebpf.take_map(name)
                .with_context(|| format!("no {name} map"))
        };
        let maps = Maps {
            services: BpfHashMap::try_from(take("SERVICES")?)?,
            backends: BpfHashMap::try_from(take("BACKENDS")?)?,
            sticky: BpfHashMap::try_from(take("SOCK_STICKY")?)?,
            nat_fwd: BpfHashMap::try_from(take("NAT_FWD")?)?,
            nat_rev: BpfHashMap::try_from(take("NAT_REV")?)?,
        };
        let current = read_state(&maps);
        let mut balancer = Self {
            ebpf,
            pins: options.pins.clone(),
            maps,
            numbers: SetNumbers::above(current.largest_set()),
            current,
            attached: HashMap::new(),
            kept: None,
            scanned: None,
            refused: Vec::new(),
        };
        let cgroup = File::open(&options.cgroup)
            .with_context(|| format!("opening {}", options.cgroup.display()))?;
        balancer.attach_cgroup(&cgroup)?;
        Ok(balancer)
    }

    /// Gives each pinned cgroup link its program, or attaches the program and pins the link.
    fn attach_cgroup(&mut self, cgroup: &File) -> anyhow::Result<()> {
        for name in SOCKET_PROGRAMS {
            let path = self.pins.join("links").join(format!("cgroup-{name}"));
            let program = socket_program(&mut self.ebpf, name)?;
            if path.exists() {
                match PinnedLink::from_pin(&path) {
                    Ok(pinned) => {
                        // The pin stays, so the link stays attached whatever happens to this fd.
                        let link = CgroupSockAddrLink::try_from(FdLink::from(pinned))
                            .context("the pinned link is not a cgroup link")?;
                        let id = program
                            .attach_to_link(link)
                            .with_context(|| format!("replacing the program of {name}'s link"))?;
                        drop(program.take_link(id));
                        continue;
                    }
                    Err(e) => {
                        warn!(pin = %path.display(), error = %e, "unusable link pin; attaching anew");
                        let _ = std::fs::remove_file(&path);
                    }
                }
            }
            let id = program
                .attach(cgroup, CgroupAttachMode::Single)
                .with_context(|| format!("attaching {name} to the root cgroup"))?;
            let link = FdLink::try_from(program.take_link(id)?).context("taking the new link")?;
            link.pin(&path)
                .with_context(|| format!("pinning the link at {}", path.display()))?;
        }
        Ok(())
    }

    /// What the maps hold, as last written.
    #[must_use]
    pub fn table(&self) -> &Table {
        &self.current
    }

    /// Writes the difference between the maps and `desired` without a moment where a
    /// frontend has no backends or a mix, then clears flows to backends that are gone: UDP
    /// flows to backends in no set, TCP flows to backends in no set that `listed`, every
    /// backend the endpoint slices list, lacks too. Returns the number of changes.
    ///
    /// # Errors
    ///
    /// Returns the first write that failed. The maps then hold part of the change, and the
    /// next call starts from what they actually hold.
    pub fn apply(
        &mut self,
        desired: &std::collections::BTreeMap<Frontend, Vec<Backend>>,
        listed: &HashSet<(Ipv4Addr, u16)>,
    ) -> anyhow::Result<usize> {
        let (table, changes) = services::plan(&self.current, desired, &mut self.numbers);
        let result = write(&mut self.maps, &changes);
        self.current = if result.is_ok() {
            table
        } else {
            read_state(&self.maps)
        };
        let chosen = self.current.backends();
        let kept = Kept {
            listed: chosen.union(listed).copied().collect(),
            chosen,
        };
        // Scanning reads every flow, so only after start, when a backend stops being kept, and
        // every few minutes for entries an earlier scan skipped.
        let now = Instant::now();
        if needs_scan(self.kept.as_ref(), &kept, self.scanned, now) {
            self.clear_flows(&kept);
            self.scanned = Some(now);
        }
        self.kept = Some(kept);
        result.map(|()| changes.len())
    }

    /// Deletes flows from outside, and unconnected UDP sockets' choices, that lead to backends
    /// `kept` no longer allows. A TCP connection keeps its backend while a slice lists it, so
    /// a terminating pod finishes its connections, as with kube-proxy.
    fn clear_flows(&mut self, kept: &Kept) {
        let Stale { fwd, rev, sticky } = stale_flows(
            self.maps.nat_fwd.iter().flatten(),
            self.maps.nat_rev.keys().flatten(),
            self.maps.sticky.iter().flatten(),
            kept,
        );
        let cleared = fwd.len() + rev.len() + sticky.len();
        for key in &fwd {
            let _ = self.maps.nat_fwd.remove(key);
        }
        for key in &rev {
            let _ = self.maps.nat_rev.remove(key);
        }
        for key in &sticky {
            let _ = self.maps.sticky.remove(key);
        }
        if cleared > 0 {
            debug!(cleared, "cleared flows to removed backends");
        }
    }

    /// Attaches the interface programs to interfaces in `present` and detaches them from the
    /// others. Returns the names of those in `present` it could not attach them to.
    pub fn sync_interfaces(&mut self, present: &HashMap<u32, String>) -> Vec<String> {
        let gone: Vec<u32> = self
            .attached
            .keys()
            .filter(|index| present.get(index) != self.attached.get(index))
            .copied()
            .collect();
        for index in gone {
            if let Some(name) = self.attached.remove(&index) {
                for (program_name, _) in INTERFACE_PROGRAMS {
                    let _ = std::fs::remove_file(self.link_pin(index, &name, program_name));
                }
                debug!(interface = %name, index, "detached the Service programs");
            }
        }
        let mut failed = Vec::new();
        for (&index, name) in present {
            if self.attached.contains_key(&index) {
                continue;
            }
            if let Err(e) = self.attach_interface(index, name) {
                warn!(interface = %name, error = %format!("{e:#}"), "cannot attach the Service programs; the node stays unavailable until they are");
                failed.push(name.clone());
            }
        }
        failed.sort_unstable();
        let pins = &self.pins;
        let wanted: BTreeSet<PathBuf> = self
            .attached
            .iter()
            .flat_map(|(index, name)| {
                INTERFACE_PROGRAMS
                    .iter()
                    .map(move |(program_name, _)| link_pin(pins, *index, name, program_name))
            })
            .collect();
        for entry in std::fs::read_dir(self.pins.join("links"))
            .into_iter()
            .flatten()
            .flatten()
        {
            let path = entry.path();
            let cgroup = entry.file_name().to_string_lossy().starts_with("cgroup-");
            if !cgroup && !wanted.contains(&path) {
                debug!(pin = %path.display(), "removing a stale link pin");
                let _ = std::fs::remove_file(&path);
            }
        }
        failed
    }

    fn attach_interface(&mut self, index: u32, name: &str) -> anyhow::Result<()> {
        for (done, (program_name, hook)) in INTERFACE_PROGRAMS.iter().enumerate() {
            let path = self.link_pin(index, name, program_name);
            let program = interface_program(&mut self.ebpf, program_name)?;
            if let Err(e) = pin_attach(program, index, *hook, &path) {
                for (earlier, _) in &INTERFACE_PROGRAMS[..done] {
                    let _ = std::fs::remove_file(self.link_pin(index, name, earlier));
                }
                return Err(e.context(format!("attaching {program_name} to {name}")));
            }
        }
        debug!(interface = name, index, "attached the Service programs");
        self.attached.insert(index, name.into());
        Ok(())
    }

    /// Records the frontends from outside left out, and logs them when they change.
    fn note_refused(&mut self, refused: Vec<Frontend>) {
        match refusal_log(&self.refused, &refused) {
            RefusalLog::Refused(frontends) => warn!(
                ?frontends,
                "not serving these from outside the node: masqueraded replies and the node's own sockets use ports from {FIRST_MASQUERADE_PORT} on its addresses"
            ),
            RefusalLog::Ended => info!("serving every frontend from outside the node again"),
            RefusalLog::Quiet => {}
        }
        self.refused = refused;
    }

    fn link_pin(&self, index: u32, name: &str, program_name: &str) -> PathBuf {
        link_pin(&self.pins, index, name, program_name)
    }
}

/// Where the link of an interface program is pinned.
fn link_pin(pins: &Path, index: u32, name: &str, program_name: &str) -> PathBuf {
    pins.join("links")
        .join(format!("{index}-{name}-{program_name}"))
}

fn socket_program<'a>(ebpf: &'a mut Ebpf, name: &str) -> anyhow::Result<&'a mut CgroupSockAddr> {
    ebpf.program_mut(name)
        .with_context(|| format!("no program {name}"))?
        .try_into()
        .with_context(|| format!("{name} is not a cgroup socket address program"))
}

fn interface_program<'a>(
    ebpf: &'a mut Ebpf,
    name: &str,
) -> anyhow::Result<&'a mut SchedClassifier> {
    ebpf.program_mut(name)
        .with_context(|| format!("no program {name}"))?
        .try_into()
        .with_context(|| format!("{name} is not a traffic-control program"))
}

/// What the maps hold now. Entries that cannot be decoded are left out of the frontends, so
/// the next write replaces them.
fn read_state(maps: &Maps) -> Table {
    let mut table = Table::default();
    for (key, value) in maps.services.iter().flatten() {
        if let Some(frontend) = decode_frontend(key) {
            table.frontends.insert(frontend, decode_service(value));
        }
    }
    for (key, value) in maps.backends.iter().flatten() {
        let (set, slot) = decode_backend_key(key);
        table
            .sets
            .entry(set)
            .or_default()
            .insert(slot, decode_backend(value));
    }
    table
}

/// Writes `changes` in their order.
fn write(maps: &mut Maps, changes: &[Change]) -> anyhow::Result<()> {
    for change in changes {
        let result = match change {
            Change::AddBackend(set, slot, backend) => maps.backends.insert(
                &encode_backend_key(*set, *slot),
                &encode_backend(backend),
                0,
            ),
            Change::SetFrontend(frontend, set, count) => {
                maps.services
                    .insert(&encode_frontend(frontend), &encode_service(*set, *count), 0)
            }
            Change::RemoveFrontend(frontend) => maps.services.remove(&encode_frontend(frontend)),
            Change::RemoveBackend(set, slot) => {
                maps.backends.remove(&encode_backend_key(*set, *slot))
            }
        };
        result.with_context(|| format!("writing {change:?}"))?;
    }
    Ok(())
}

/// `struct frontend`: the address and port in network order, the protocol, the scope.
#[must_use]
pub fn encode_frontend(frontend: &Frontend) -> [u8; 8] {
    let mut key = [0; 8];
    key[..4].copy_from_slice(&frontend.addr.octets());
    key[4..6].copy_from_slice(&frontend.port.to_be_bytes());
    key[6] = frontend.protocol;
    key[7] = frontend.scope as u8;
    key
}

fn decode_frontend(key: [u8; 8]) -> Option<Frontend> {
    let scope = match key[7] {
        0 => Scope::Local,
        1 => Scope::External,
        _ => return None,
    };
    Some(Frontend {
        addr: Ipv4Addr::new(key[0], key[1], key[2], key[3]),
        port: u16::from_be_bytes([key[4], key[5]]),
        protocol: key[6],
        scope,
    })
}

/// `struct service`: the backend set and count in native order, then flags (none yet).
#[must_use]
pub fn encode_service(set: u32, count: u16) -> [u8; 8] {
    let mut value = [0; 8];
    value[..4].copy_from_slice(&set.to_ne_bytes());
    value[4..6].copy_from_slice(&count.to_ne_bytes());
    value
}

fn decode_service(value: [u8; 8]) -> (u32, u16) {
    (
        u32::from_ne_bytes([value[0], value[1], value[2], value[3]]),
        u16::from_ne_bytes([value[4], value[5]]),
    )
}

/// `struct backend_key`: the set and slot in native order.
#[must_use]
pub fn encode_backend_key(set: u32, slot: u32) -> [u8; 8] {
    let mut key = [0; 8];
    key[..4].copy_from_slice(&set.to_ne_bytes());
    key[4..].copy_from_slice(&slot.to_ne_bytes());
    key
}

fn decode_backend_key(key: [u8; 8]) -> (u32, u32) {
    (
        u32::from_ne_bytes([key[0], key[1], key[2], key[3]]),
        u32::from_ne_bytes([key[4], key[5], key[6], key[7]]),
    )
}

/// `struct backend`: the address and port in network order, then the flags in native order.
#[must_use]
pub fn encode_backend(backend: &Backend) -> [u8; 8] {
    let mut value = [0; 8];
    value[..4].copy_from_slice(&backend.addr.octets());
    value[4..6].copy_from_slice(&backend.port.to_be_bytes());
    let flags = if backend.local { BACKEND_LOCAL } else { 0 };
    value[6..].copy_from_slice(&flags.to_ne_bytes());
    value
}

fn decode_backend(value: [u8; 8]) -> Backend {
    Backend {
        addr: Ipv4Addr::new(value[0], value[1], value[2], value[3]),
        port: u16::from_be_bytes([value[4], value[5]]),
        local: u16::from_ne_bytes([value[6], value[7]]) & BACKEND_LOCAL != 0,
    }
}

/// The node's interfaces with a global IPv4 address, other than loopback, pod interfaces and
/// the overlay and WireGuard devices (traffic between nodes, without Ethernet headers), with
/// those addresses.
async fn node_interfaces(handle: &Handle) -> anyhow::Result<HashMap<u32, (String, Vec<Ipv4Addr>)>> {
    let mut names = HashMap::new();
    let mut links = handle.link().get().execute();
    while let Some(link) = links.try_next().await.context("listing interfaces")? {
        let name = link.attributes.iter().find_map(|a| match a {
            LinkAttribute::IfName(name) => Some(name.clone()),
            _ => None,
        });
        if let Some(name) = name.filter(|n| {
            n != "lo"
                && n != crate::overlay::DEVICE
                && n != crate::wireguard::DEVICE
                && !n.starts_with(POD_INTERFACE)
        }) {
            names.insert(link.header.index, name);
        }
    }
    let mut out: HashMap<u32, (String, Vec<Ipv4Addr>)> = HashMap::new();
    let mut addresses = handle.address().get().execute();
    while let Some(message) = addresses.try_next().await.context("listing addresses")? {
        if message.header.scope != AddressScope::Universe {
            continue;
        }
        let Some(name) = names.get(&message.header.index) else {
            continue;
        };
        for attribute in &message.attributes {
            if let AddressAttribute::Address(IpAddr::V4(ip))
            | AddressAttribute::Local(IpAddr::V4(ip)) = attribute
            {
                let entry = out
                    .entry(message.header.index)
                    .or_insert_with(|| (name.clone(), Vec::new()));
                if !entry.1.contains(ip) {
                    entry.1.push(*ip);
                }
            }
        }
    }
    Ok(out)
}

/// Keeps the maps in line with the cluster's Services and the node's interfaces until the
/// agent stops: at most every 200 ms after a change and at each resync.
///
/// # Errors
///
/// Fails if netlink cannot be opened.
pub async fn run(
    shared: Arc<Shared>,
    mut balancer: Balancer,
    caches: Caches,
    node: String,
    resync: Duration,
) -> anyhow::Result<()> {
    let (connection, handle, _) = rtnetlink::new_connection().context("opening netlink")?;
    tokio::spawn(connection);
    let changed = Arc::clone(&caches.services_changed);
    let mut resync = tokio::time::interval(resync);
    resync.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    let mut settle: Option<tokio::time::Instant> = None;
    loop {
        let settled = async {
            match settle {
                Some(at) => tokio::time::sleep_until(at).await,
                None => std::future::pending().await,
            }
        };
        tokio::select! {
            () = changed.notified() => {
                settle.get_or_insert_with(|| tokio::time::Instant::now() + SETTLE);
            }
            () = settled => {
                settle = None;
                sync(&shared, &mut balancer, &caches, &handle, &node).await;
            }
            _ = resync.tick() => sync(&shared, &mut balancer, &caches, &handle, &node).await,
        }
    }
}

/// Recomputes and writes the maps and attaches to the node's interfaces. Nothing changes
/// until the caches are complete.
async fn sync(
    shared: &Shared,
    balancer: &mut Balancer,
    caches: &Caches,
    handle: &Handle,
    node: &str,
) {
    if !caches.synced() {
        return;
    }
    let interfaces = match node_interfaces(handle).await {
        Ok(interfaces) => interfaces,
        Err(e) => {
            warn!(error = %format!("{e:#}"), "listing the node's interfaces failed; keeping the Service maps");
            shared.metrics.service_sync(false);
            return;
        }
    };
    let mut addresses: Vec<Ipv4Addr> = interfaces.values().flat_map(|(_, a)| a.clone()).collect();
    addresses.sort_unstable();
    let cluster_services = caches.balanced_services();
    let mut desired = services::compute(&cluster_services, node, &addresses);
    balancer.note_refused(services::refuse_masqueraded(&mut desired, &addresses));
    let result = balancer.apply(&desired, &services::listed(&cluster_services));
    let failed = balancer.sync_interfaces(
        &interfaces
            .into_iter()
            .map(|(index, (name, _))| (index, name))
            .collect(),
    );
    let table = balancer.table();
    let metrics = &shared.metrics;
    metrics.service_state(table.frontends.len(), table.backend_entries());
    metrics.service_interfaces(balancer.attached.len(), failed.len());
    metrics.service_refused(balancer.refused.len());
    shared.set_unattached(failed);
    match result {
        Ok(changes) => {
            shared.metrics.service_sync(true);
            if changes > 0 {
                debug!(changes, "Service maps updated");
            }
            if !shared.services_ready.swap(true, Ordering::AcqRel) {
                info!(
                    frontends = table.frontends.len(),
                    interfaces = ?addresses,
                    "Services balanced"
                );
            }
        }
        Err(e) => {
            shared.metrics.service_sync(false);
            warn!(error = %format!("{e:#}"), "writing the Service maps failed; retrying at the next change");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::policy::TCP;

    #[test]
    fn map_entries_read_back_as_written() {
        let frontend = Frontend {
            addr: Ipv4Addr::new(10, 96, 0, 10),
            port: 53,
            protocol: UDP,
            scope: Scope::External,
        };
        let key = encode_frontend(&frontend);
        assert_eq!(key, [10, 96, 0, 10, 0, 53, 17, 1], "port in network order");
        assert_eq!(decode_frontend(key), Some(frontend));
        assert_eq!(decode_frontend([0, 0, 0, 0, 0, 80, TCP, 7]), None);
        assert_eq!(decode_service(encode_service(7, 3)), (7, 3));
        assert_eq!(decode_backend_key(encode_backend_key(7, 2)), (7, 2));
        for local in [true, false] {
            let backend = Backend {
                addr: Ipv4Addr::new(10, 244, 1, 5),
                port: 8080,
                local,
            };
            let value = encode_backend(&backend);
            assert_eq!(&value[..6], &[10, 244, 1, 5, 0x1f, 0x90]);
            assert_eq!(decode_backend(value), backend);
        }
    }

    /// `struct tuple`: addresses, ports, protocol, padding.
    fn tuple(saddr: [u8; 4], daddr: [u8; 4], sport: u16, dport: u16, protocol: u8) -> [u8; 16] {
        let mut key = [0; 16];
        key[..4].copy_from_slice(&saddr);
        key[4..8].copy_from_slice(&daddr);
        key[8..10].copy_from_slice(&sport.to_be_bytes());
        key[10..12].copy_from_slice(&dport.to_be_bytes());
        key[12] = protocol;
        key
    }

    #[test]
    fn flows_are_cleared_by_protocol_and_listing() {
        let client = [192, 0, 2, 1];
        let node = [172, 18, 0, 2];
        let backend = |last: u8| Backend {
            addr: Ipv4Addr::new(10, 244, 2, last),
            port: 8080,
            local: false,
        };
        // .5 is chosen, .6 left the sets but a slice lists it (terminating), .7 is gone.
        let chosen: HashSet<(Ipv4Addr, u16)> = [(backend(5).addr, 8080)].into();
        let kept = Kept {
            listed: chosen
                .iter()
                .copied()
                .chain([(backend(6).addr, 8080)])
                .collect(),
            chosen,
        };
        let mut fwd = Vec::new();
        let mut rev = Vec::new();
        let mut sticky = Vec::new();
        for (port, last) in (40000u16..).zip([5u8, 6, 7]) {
            for protocol in [TCP, UDP] {
                fwd.push((
                    tuple(client, node, port, 30080, protocol),
                    encode_backend(&backend(last)),
                ));
                rev.push(tuple(
                    backend(last).addr.octets(),
                    client,
                    8080,
                    port,
                    protocol,
                ));
            }
            let mut socket = [0; 16];
            socket[0] = last;
            sticky.push((socket, encode_backend(&backend(last))));
        }
        let stale = stale_flows(fwd, rev, sticky, &kept);
        assert_eq!(
            stale.fwd,
            vec![
                tuple(client, node, 40001, 30080, UDP),
                tuple(client, node, 40002, 30080, TCP),
                tuple(client, node, 40002, 30080, UDP),
            ],
            "UDP flows to backends outside the sets, TCP flows only to backends no slice lists"
        );
        assert_eq!(
            stale.rev,
            vec![
                tuple([10, 244, 2, 6], client, 8080, 40001, UDP),
                tuple([10, 244, 2, 7], client, 8080, 40002, TCP),
                tuple([10, 244, 2, 7], client, 8080, 40002, UDP),
            ],
            "replies follow their flows"
        );
        assert_eq!(
            stale.sticky.iter().map(|key| key[0]).collect::<Vec<_>>(),
            vec![6, 7],
            "unconnected UDP sockets' choices follow the sets"
        );
        let mut fewer = kept.clone();
        fewer.listed.remove(&(backend(6).addr, 8080));
        assert!(kept.covers(&kept.clone()) && kept.covers(&fewer));
        assert!(!fewer.covers(&kept), "a backend stopped being listed: scan");
    }

    #[test]
    fn a_scan_repeats_after_five_minutes() {
        let kept = Kept {
            chosen: [(Ipv4Addr::new(10, 244, 2, 5), 8080)].into(),
            listed: [(Ipv4Addr::new(10, 244, 2, 5), 8080)].into(),
        };
        let at = Instant::now();
        let same = Some(&kept);
        assert!(needs_scan(None, &kept, None, at), "the first sync scans");
        assert!(!needs_scan(same, &kept, Some(at), at));
        assert!(!needs_scan(
            same,
            &kept,
            Some(at),
            at + Duration::from_secs(299)
        ));
        assert!(needs_scan(same, &kept, Some(at), at + RESCAN));
        let fewer = Kept::default();
        assert!(
            needs_scan(Some(&kept), &fewer, Some(at), at + Duration::from_secs(1)),
            "a backend left: scan at once"
        );
        assert!(needs_scan(same, &kept, None, at), "never scanned");
    }

    #[test]
    fn the_end_of_refusals_is_logged() {
        let high = Frontend {
            addr: Ipv4Addr::new(172, 18, 0, 3),
            port: 40000,
            protocol: TCP,
            scope: Scope::External,
        };
        let none: Vec<Frontend> = Vec::new();
        assert_eq!(refusal_log(&none, &none), RefusalLog::Quiet);
        assert_eq!(
            refusal_log(&none, std::slice::from_ref(&high)),
            RefusalLog::Refused(vec!["172.18.0.3:40000/tcp".into()])
        );
        assert_eq!(
            refusal_log(std::slice::from_ref(&high), std::slice::from_ref(&high)),
            RefusalLog::Quiet
        );
        assert_eq!(
            refusal_log(std::slice::from_ref(&high), &none),
            RefusalLog::Ended
        );
    }
}
