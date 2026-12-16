//! The kernel side of the datapath: loads the eBPF programs (`bpf/datapath.bpf.c`), attaches
//! them to both hooks of every pod interface through TCX links, and writes the policy maps.
//!
//! With policy on, the policy maps are pinned under `PIN_ROOT/NODE/v1` and the links under
//! `PIN_ROOT/NODE/links`, so the programs keep enforcing while no agent runs. A new agent
//! reuses the maps and replaces the program of each pinned link atomically. With policy off,
//! nothing is pinned: the links close with the agent.
//!
//! The IPv6 maps (`ENDPOINTS6`, `IDENTITIES6`, `CIDRS6`, `CONNTRACK6`) sit next to the IPv4
//! ones in the same directory and leave their layout unchanged, so an agent from before them
//! finds its maps as it left them, and a new agent creates the IPv6 maps on first start.

use std::collections::{BTreeSet, HashMap};
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};
use std::path::{Path, PathBuf};

use anyhow::{Context, anyhow, bail};
use aya::maps::lpm_trie::Key;
use aya::maps::{HashMap as BpfHashMap, LpmTrie, MapData, PerCpuArray, RingBuf};
use aya::programs::links::{FdLink, PinnedLink};
use aya::programs::tc::{SchedClassifierLink, SchedClassifierLinkId};
use aya::programs::{LinkOrder, SchedClassifier, TcAttach, TcAttachType};
use aya::util::KernelVersion;
use aya::{Ebpf, EbpfLoader};
use ipnet::{IpNet, Ipv4Net, Ipv6Net};
use tracing::{debug, info, warn};

use crate::policy::{Change, Direction, Endpoint, RuleKey, State};

/// Where the BPF file system is mounted.
pub const BPF_FS: &str = "/sys/fs/bpf";

/// The directory under [`BPF_FS`] that holds every node's pins.
pub const PIN_ROOT: &str = "/sys/fs/bpf/plexus";

/// The layout version of the pinned maps. Change it with any change to their keys or values.
const MAPS_VERSION: &str = "v1";

/// The directory under a node's pins that holds the Service balancer's maps and links.
pub const SERVICES_DIR: &str = "services";

/// The pinned policy maps.
const POLICY_MAPS: [&str; 9] = [
    "ENDPOINTS",
    "IDENTITIES",
    "CIDRS",
    "POLICY",
    "CONNTRACK",
    "ENDPOINTS6",
    "IDENTITIES6",
    "CIDRS6",
    "CONNTRACK6",
];

/// The programs and the hook of the pod interface each runs on.
const PROGRAMS: [(&str, TcAttachType); 2] = [
    ("from_pod", TcAttachType::Ingress),
    ("to_pod", TcAttachType::Egress),
];

/// What the programs do.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Options {
    /// Report flows.
    pub observe: bool,
    /// Enforce network policy, with pinned maps and links.
    pub enforce: bool,
    /// The node's pin directory, `PIN_ROOT/NODE`.
    pub pins: PathBuf,
}

/// The maps the observer reads.
pub struct Events {
    /// Flow events.
    pub ring: RingBuf<MapData>,
    /// Events lost to a full ring buffer, per CPU.
    pub lost: PerCpuArray<MapData, u64>,
}

impl std::fmt::Debug for Events {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Events").finish_non_exhaustive()
    }
}

/// A pod interface the programs are attached to.
#[derive(Debug)]
pub struct Attached {
    /// The interface's name.
    pub name: String,
    /// Links the agent holds; empty when they are pinned.
    links: Vec<(&'static str, SchedClassifierLinkId)>,
}

/// The policy maps.
struct PolicyMaps {
    endpoints: BpfHashMap<MapData, u32, [u8; 8]>,
    identities: BpfHashMap<MapData, [u8; 4], u32>,
    cidrs: LpmTrie<MapData, [u8; 4], u32>,
    endpoints6: BpfHashMap<MapData, u32, [u8; 16]>,
    identities6: BpfHashMap<MapData, [u8; 16], u32>,
    cidrs6: LpmTrie<MapData, [u8; 16], u32>,
    rules: LpmTrie<MapData, [u8; 12], u8>,
    drops: PerCpuArray<MapData, u64>,
}

/// The loaded programs, the interfaces they are attached to and the policy maps.
pub struct Datapath {
    ebpf: Ebpf,
    options: Options,
    /// Attached pod interfaces, by index.
    pub attached: HashMap<u32, Attached>,
    maps: Option<PolicyMaps>,
    /// What the policy maps hold.
    current: State,
}

impl std::fmt::Debug for Datapath {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Datapath")
            .field("options", &self.options)
            .field("attached", &self.attached.len())
            .finish_non_exhaustive()
    }
}

/// Whether a BPF file system is mounted at [`BPF_FS`], from `/proc/self/mountinfo`.
pub(crate) fn bpf_fs_mounted() -> bool {
    std::fs::read_to_string("/proc/self/mountinfo").is_ok_and(|info| {
        info.lines().any(|line| {
            let mut halves = line.splitn(2, " - ");
            let mount_point = halves.next().and_then(|h| h.split(' ').nth(4));
            let fs_type = halves.next().and_then(|h| h.split(' ').next());
            mount_point == Some(BPF_FS) && fs_type == Some("bpf")
        })
    })
}

/// Removes the node's policy pins: the links, which detaches their programs, and the maps.
/// The Service balancer's pins, under [`SERVICES_DIR`], are its own.
///
/// # Errors
///
/// Fails if the directory exists and an entry cannot be removed.
pub fn remove_pins(pins: &Path) -> anyhow::Result<()> {
    let entries = match std::fs::read_dir(pins) {
        Ok(entries) => entries,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(e) => return Err(e).with_context(|| format!("reading {}", pins.display())),
    };
    let mut removed = false;
    for entry in entries {
        let entry = entry.with_context(|| format!("reading {}", pins.display()))?;
        if entry.file_name() == SERVICES_DIR {
            continue;
        }
        let path = entry.path();
        let result = if path.is_dir() {
            std::fs::remove_dir_all(&path)
        } else {
            std::fs::remove_file(&path)
        };
        result.with_context(|| format!("removing {}", path.display()))?;
        removed = true;
    }
    // Empty once the balancer's pins are gone too.
    let _ = std::fs::remove_dir(pins);
    if removed {
        info!(dir = %pins.display(), "removed the pinned datapath");
    }
    Ok(())
}

pub(crate) fn create_dir(path: &Path) -> anyhow::Result<()> {
    use std::os::unix::fs::DirBuilderExt;
    std::fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(path)
        .with_context(|| format!("creating {}", path.display()))
}

impl Datapath {
    /// Loads the programs. With `enforce`, against the pinned maps, creating them if needed.
    ///
    /// # Errors
    ///
    /// Fails on kernels older than 6.6, without a BPF file system when enforcing, or when the
    /// kernel refuses a map or program.
    pub fn load(options: Options) -> anyhow::Result<(Self, Option<Events>)> {
        let version =
            KernelVersion::current().map_err(|e| anyhow!("reading the kernel version: {e}"))?;
        if version < KernelVersion::new(6, 6, 0) {
            bail!("Linux {version} is older than 6.6, which the datapath's TCX links need");
        }
        let map_dir = options.pins.join(MAPS_VERSION);
        let (observe, enforce) = (u8::from(options.observe), u8::from(options.enforce));
        let mut loader = EbpfLoader::new();
        loader
            .override_global("OBSERVE", &observe, true)
            .override_global("ENFORCE", &enforce, true);
        let paths: Vec<(&str, PathBuf)> = POLICY_MAPS
            .iter()
            .map(|name| (*name, map_dir.join(name)))
            .collect();
        if options.enforce {
            if !bpf_fs_mounted() {
                bail!(
                    "no BPF file system is mounted at {BPF_FS}, where the policy maps are pinned"
                );
            }
            create_dir(&map_dir)?;
            create_dir(&options.pins.join("links"))?;
            for (name, path) in &paths {
                loader.map_pin_path(name, path.as_path());
            }
        }
        let mut ebpf = loader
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
        let events = if options.observe {
            Some(Events {
                ring: RingBuf::try_from(ebpf.take_map("EVENTS").context("no EVENTS map")?)
                    .context("opening the flow ring buffer")?,
                lost: PerCpuArray::try_from(ebpf.take_map("LOST").context("no LOST map")?)
                    .context("opening the lost-event counter")?,
            })
        } else {
            None
        };
        let maps = if options.enforce {
            let mut take = |name: &str| {
                ebpf.take_map(name)
                    .with_context(|| format!("no {name} map"))
            };
            Some(PolicyMaps {
                endpoints: BpfHashMap::try_from(take("ENDPOINTS")?)?,
                identities: BpfHashMap::try_from(take("IDENTITIES")?)?,
                cidrs: LpmTrie::try_from(take("CIDRS")?)?,
                endpoints6: BpfHashMap::try_from(take("ENDPOINTS6")?)?,
                identities6: BpfHashMap::try_from(take("IDENTITIES6")?)?,
                cidrs6: LpmTrie::try_from(take("CIDRS6")?)?,
                rules: LpmTrie::try_from(take("POLICY")?)?,
                drops: PerCpuArray::try_from(take("DROPS")?)?,
            })
        } else {
            None
        };
        let mut datapath = Self {
            ebpf,
            options,
            attached: HashMap::new(),
            maps,
            current: State::default(),
        };
        datapath.current = datapath.read_state();
        Ok((datapath, events))
    }

    /// What the policy maps hold now. Entries that cannot be decoded are left out, so the
    /// next write replaces them.
    fn read_state(&self) -> State {
        let Some(maps) = &self.maps else {
            return State::default();
        };
        let mut state = State::default();
        for (ifindex, value) in maps.endpoints.iter().flatten() {
            state.endpoints.insert(ifindex, decode_endpoint(value));
        }
        for (ifindex, addr) in maps.endpoints6.iter().flatten() {
            state.endpoints6.insert(ifindex, Ipv6Addr::from(addr));
        }
        for (addr, identity) in maps.identities.iter().flatten() {
            state
                .identities
                .insert(Ipv4Addr::from(addr).into(), identity);
        }
        for (addr, identity) in maps.identities6.iter().flatten() {
            state
                .identities
                .insert(Ipv6Addr::from(addr).into(), identity);
        }
        for (key, identity) in maps.cidrs.iter().flatten() {
            let prefix = u8::try_from(key.prefix_len()).ok();
            if let Some(net) = prefix.and_then(|p| Ipv4Net::new(Ipv4Addr::from(key.data()), p).ok())
            {
                state.cidrs.insert(net.into(), identity);
            }
        }
        for (key, identity) in maps.cidrs6.iter().flatten() {
            let prefix = u8::try_from(key.prefix_len()).ok();
            if let Some(net) = prefix.and_then(|p| Ipv6Net::new(Ipv6Addr::from(key.data()), p).ok())
            {
                state.cidrs.insert(net.into(), identity);
            }
        }
        for key in maps.rules.keys().flatten() {
            if let Some(rule) = decode_rule(&key) {
                state.rules.insert(rule);
            }
        }
        state
    }

    /// The largest identity number the maps hold, so a new agent numbers above it.
    #[must_use]
    pub fn largest_identity(&self) -> u32 {
        let state = &self.current;
        state
            .identities
            .values()
            .chain(state.cidrs.values())
            .copied()
            .chain(state.rules.iter().map(|r| r.identity))
            .max()
            .unwrap_or(0)
    }

    /// What the policy maps hold, as last written.
    #[must_use]
    pub fn state(&self) -> &State {
        &self.current
    }

    /// Writes the difference between the maps and `desired`, in an order that never refuses
    /// what both allow. Returns the number of changes.
    ///
    /// # Errors
    ///
    /// Returns the first write that failed. The maps then hold part of the change, and the
    /// next call starts from what they actually hold.
    pub fn apply(&mut self, desired: &State) -> anyhow::Result<usize> {
        let Some(maps) = &mut self.maps else {
            return Ok(0);
        };
        let changes = crate::policy::changes(&self.current, desired);
        let result = write(maps, &changes);
        self.current = if result.is_ok() {
            desired.clone()
        } else {
            self.read_state()
        };
        result.map(|()| changes.len())
    }

    /// Packets the policy dropped so far: egress, ingress.
    #[must_use]
    pub fn drops(&self) -> (u64, u64) {
        let Some(maps) = &self.maps else {
            return (0, 0);
        };
        let sum = |index: u32| {
            maps.drops
                .get(&index, 0)
                .map_or(0, |per_cpu| per_cpu.iter().sum())
        };
        (
            sum(Direction::Egress as u32),
            sum(Direction::Ingress as u32),
        )
    }

    /// Attaches the programs to an interface not yet attached. With policy on, an existing
    /// pinned link gets the new program atomically, and a new link is pinned.
    ///
    /// # Errors
    ///
    /// Fails if a program cannot be attached; the interface is then left as it was.
    pub fn attach(&mut self, index: u32, name: &str) -> anyhow::Result<()> {
        if self.attached.contains_key(&index) {
            return Ok(());
        }
        let mut links = Vec::new();
        for (program_name, hook) in PROGRAMS {
            let result = if self.options.enforce {
                let path = self.link_pin(index, name, program_name);
                pin_attach(program(&mut self.ebpf, program_name)?, index, hook, &path)
                    .map(|()| None)
            } else {
                attach_owned(program(&mut self.ebpf, program_name)?, index, hook).map(Some)
            };
            match result {
                Ok(Some(link)) => links.push((program_name, link)),
                Ok(None) => {}
                Err(e) => {
                    self.detach(links);
                    return Err(e.context(format!("attaching {program_name} to {name}")));
                }
            }
        }
        debug!(interface = name, index, "attached");
        self.attached.insert(
            index,
            Attached {
                name: name.into(),
                links,
            },
        );
        Ok(())
    }

    /// Detaches from an interface, which may be gone already.
    pub fn forget(&mut self, index: u32) {
        if let Some(attached) = self.attached.remove(&index) {
            debug!(interface = %attached.name, index, "detached");
            if self.options.enforce {
                for (program_name, _) in PROGRAMS {
                    let _ =
                        std::fs::remove_file(self.link_pin(index, &attached.name, program_name));
                }
            }
            self.detach(attached.links);
        }
    }

    /// Removes pins for interfaces that are not in `present`, and map directories of other
    /// layout versions once every present interface runs these programs.
    pub fn remove_stale_pins(&self, present: &HashMap<u32, String>) {
        if !self.options.enforce {
            return;
        }
        let wanted: BTreeSet<PathBuf> = present
            .iter()
            .flat_map(|(index, name)| {
                PROGRAMS
                    .iter()
                    .map(move |(program_name, _)| self.link_pin(*index, name, program_name))
            })
            .collect();
        let links = self.options.pins.join("links");
        for entry in std::fs::read_dir(&links).into_iter().flatten().flatten() {
            let path = entry.path();
            if !wanted.contains(&path) {
                debug!(pin = %path.display(), "removing a stale link pin");
                let _ = std::fs::remove_file(&path);
            }
        }
        if present
            .keys()
            .all(|index| self.attached.contains_key(index))
        {
            for entry in std::fs::read_dir(&self.options.pins)
                .into_iter()
                .flatten()
                .flatten()
            {
                let name = entry.file_name();
                if name != MAPS_VERSION && name != "links" && name != SERVICES_DIR {
                    info!(dir = %entry.path().display(), "removing maps of another layout");
                    let _ = std::fs::remove_dir_all(entry.path());
                }
            }
        }
    }

    fn link_pin(&self, index: u32, name: &str, program_name: &str) -> PathBuf {
        self.options
            .pins
            .join("links")
            .join(format!("{index}-{name}-{program_name}"))
    }

    /// Closes links the agent holds. The kernel has already removed them if the interface is
    /// gone.
    fn detach(&mut self, links: Vec<(&'static str, SchedClassifierLinkId)>) {
        for (program_name, link) in links {
            if let Ok(program) = program(&mut self.ebpf, program_name) {
                let _ = program.detach(link);
            }
        }
    }
}

fn attach_owned(
    program: &mut SchedClassifier,
    index: u32,
    hook: TcAttachType,
) -> anyhow::Result<SchedClassifierLinkId> {
    program
        .attach(
            index,
            TcAttach::Tcx {
                attach_type: hook,
                order: LinkOrder::default(),
            },
        )
        .map_err(anyhow::Error::from)
}

/// Gives the pinned link at `path` this program, or attaches it anew and pins the link.
pub(crate) fn pin_attach(
    program: &mut SchedClassifier,
    index: u32,
    hook: TcAttachType,
    path: &Path,
) -> anyhow::Result<()> {
    if path.exists() {
        match PinnedLink::from_pin(path) {
            Ok(pinned) => {
                // The pin stays, so the link stays attached whatever happens to this fd.
                let link = SchedClassifierLink::try_from(FdLink::from(pinned))
                    .context("the pinned link is not a traffic-control link")?;
                let id = program
                    .attach_to_link(link)
                    .context("replacing the program of the pinned link")?;
                drop(program.take_link(id));
                return Ok(());
            }
            Err(e) => {
                warn!(pin = %path.display(), error = %e, "unusable link pin; attaching anew");
                let _ = std::fs::remove_file(path);
            }
        }
    }
    let id = attach_owned(program, index, hook)?;
    let link = FdLink::try_from(program.take_link(id)?).context("taking the new link")?;
    link.pin(path)
        .with_context(|| format!("pinning the link at {}", path.display()))?;
    Ok(())
}

fn program<'a>(ebpf: &'a mut Ebpf, name: &str) -> anyhow::Result<&'a mut SchedClassifier> {
    ebpf.program_mut(name)
        .with_context(|| format!("no program {name}"))?
        .try_into()
        .with_context(|| format!("{name} is not a traffic-control program"))
}

/// Writes `changes` in their order.
fn write(maps: &mut PolicyMaps, changes: &[Change]) -> anyhow::Result<()> {
    for change in changes {
        let result = match change {
            Change::AddRule(rule) => maps.rules.insert(&encode_rule(rule), &1, 0),
            Change::RemoveRule(rule) => maps.rules.remove(&encode_rule(rule)),
            Change::SetCidr(IpNet::V4(net), identity) => {
                maps.cidrs.insert(&encode_cidr(*net), identity, 0)
            }
            Change::SetCidr(IpNet::V6(net), identity) => {
                maps.cidrs6.insert(&encode_cidr6(*net), identity, 0)
            }
            Change::RemoveCidr(IpNet::V4(net)) => maps.cidrs.remove(&encode_cidr(*net)),
            Change::RemoveCidr(IpNet::V6(net)) => maps.cidrs6.remove(&encode_cidr6(*net)),
            Change::SetIdentity(IpAddr::V4(addr), identity) => {
                maps.identities.insert(&addr.octets(), identity, 0)
            }
            Change::SetIdentity(IpAddr::V6(addr), identity) => {
                maps.identities6.insert(&addr.octets(), identity, 0)
            }
            Change::RemoveIdentity(IpAddr::V4(addr)) => maps.identities.remove(&addr.octets()),
            Change::RemoveIdentity(IpAddr::V6(addr)) => maps.identities6.remove(&addr.octets()),
            Change::SetEndpoint(ifindex, endpoint) => {
                maps.endpoints
                    .insert(ifindex, &encode_endpoint(endpoint), 0)
            }
            Change::RemoveEndpoint(ifindex) => maps.endpoints.remove(ifindex),
            Change::SetEndpoint6(ifindex, addr) => {
                maps.endpoints6.insert(ifindex, &addr.octets(), 0)
            }
            Change::RemoveEndpoint6(ifindex) => maps.endpoints6.remove(ifindex),
        };
        result.with_context(|| format!("writing {change:?}"))?;
    }
    Ok(())
}

/// `struct endpoint`: the address in network order, then the flags.
#[must_use]
pub fn encode_endpoint(endpoint: &Endpoint) -> [u8; 8] {
    let mut value = [0; 8];
    value[..4].copy_from_slice(&endpoint.addr.octets());
    value[4..].copy_from_slice(&endpoint.flags.to_ne_bytes());
    value
}

fn decode_endpoint(value: [u8; 8]) -> Endpoint {
    Endpoint {
        addr: Ipv4Addr::new(value[0], value[1], value[2], value[3]),
        flags: u32::from_ne_bytes([value[4], value[5], value[6], value[7]]),
    }
}

fn encode_cidr(net: Ipv4Net) -> Key<[u8; 4]> {
    Key::new(u32::from(net.prefix_len()), net.network().octets())
}

/// `struct cidr6_key`: the prefix length, then the address in network order.
fn encode_cidr6(net: Ipv6Net) -> Key<[u8; 16]> {
    Key::new(u32::from(net.prefix_len()), net.network().octets())
}

/// `struct policy_key` after its prefix length: interface and identity in native order, the
/// direction, the protocol and the port in network order. Bits past the prefix are zero, so
/// the key reads back as written.
#[must_use]
pub fn encode_rule(rule: &RuleKey) -> Key<[u8; 12]> {
    let mut data = [0; 12];
    data[..4].copy_from_slice(&rule.ifindex.to_ne_bytes());
    data[4..8].copy_from_slice(&rule.identity.to_ne_bytes());
    data[8] = rule.direction as u8;
    if let Some(protocol) = rule.protocol {
        data[9] = protocol;
        if let Some((port, _)) = rule.ports {
            data[10..].copy_from_slice(&port.to_be_bytes());
        }
    }
    Key::new(rule.prefix_len(), data)
}

fn decode_rule(key: &Key<[u8; 12]>) -> Option<RuleKey> {
    let data = key.data();
    let direction = match data[8] {
        0 => Direction::Egress,
        1 => Direction::Ingress,
        _ => return None,
    };
    let prefix = key.prefix_len();
    let (protocol, ports) = match prefix {
        72 => (None, None),
        80 => (Some(data[9]), None),
        81..=96 => (
            Some(data[9]),
            Some((
                u16::from_be_bytes([data[10], data[11]]),
                u8::try_from(prefix - 80).ok()?,
            )),
        ),
        _ => return None,
    };
    Some(RuleKey {
        ifindex: u32::from_ne_bytes([data[0], data[1], data[2], data[3]]),
        identity: u32::from_ne_bytes([data[4], data[5], data[6], data[7]]),
        direction,
        protocol,
        ports,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn map_entries_read_back_as_written() {
        let rules = [
            RuleKey {
                ifindex: 7,
                identity: 300,
                direction: Direction::Ingress,
                protocol: None,
                ports: None,
            },
            RuleKey {
                ifindex: 7,
                identity: 0,
                direction: Direction::Egress,
                protocol: Some(17),
                ports: None,
            },
            RuleKey {
                ifindex: 9,
                identity: 301,
                direction: Direction::Egress,
                protocol: Some(6),
                ports: Some((8000, 14)),
            },
        ];
        for rule in rules {
            let key = encode_rule(&rule);
            assert_eq!(decode_rule(&key), Some(rule));
        }
        let key = encode_rule(&rules[2]);
        assert_eq!(key.prefix_len(), 94);
        assert_eq!(
            &key.data()[8..],
            &[0, 6, 0x1f, 0x40],
            "port 8000 in network order"
        );
        let endpoint = Endpoint {
            addr: Ipv4Addr::new(10, 244, 1, 5),
            flags: 3,
        };
        let value = encode_endpoint(&endpoint);
        assert_eq!(&value[..4], &[10, 244, 1, 5]);
        assert_eq!(decode_endpoint(value), endpoint);
        let cidr = encode_cidr("10.244.0.0/16".parse().unwrap());
        assert_eq!((cidr.prefix_len(), cidr.data()), (16, [10, 244, 0, 0]));
        let cidr6 = encode_cidr6("fd00:10:244::/56".parse().unwrap());
        assert_eq!(cidr6.prefix_len(), 56);
        assert_eq!(
            Ipv6Addr::from(cidr6.data()),
            "fd00:10:244::".parse::<Ipv6Addr>().unwrap(),
            "the address in network order, as the trie compares it"
        );
        assert_eq!(&cidr6.data()[..4], &[0xfd, 0, 0, 0x10]);
    }
}
