//! BGP: each node announces its pod CIDR, and the Service addresses it serves, to the routers
//! chosen for it, so the network routes those addresses to the nodes that hold them.
//!
//! The speaker only announces. It connects to every peer itself and listens on no port, and
//! it installs nothing a peer sends. A session runs RFC 4271's states without Active: the
//! agent connects and sends OPEN (`OpenSent`), checks the peer's OPEN and sends KEEPALIVE
//! (`OpenConfirm`), and on the peer's KEEPALIVE is `Established`. It then announces the
//! node's prefixes and sends End-of-RIB, and keepalives every third of the hold time. When
//! the prefixes change, it withdraws those that left and announces those that joined, in
//! the same session. Any error sends the NOTIFICATION that names it, when there is one,
//! closes the connection and retries after a delay that grows from 1 s to 30 s, each wait
//! drawn at random between half the step and the whole step.
//!
//! The OPEN offers graceful restart (RFC 4724) with the forwarding state kept, so a peer
//! that supports it keeps the node's routes while the agent restarts: the kernel keeps
//! forwarding meanwhile. The agent therefore stops by closing its connections without a
//! NOTIFICATION, which would make the peer drop the routes at once. A peer no longer chosen
//! for the node is different: the node leaves it on purpose, so its session ends with a
//! cease, and the peer withdraws the routes straight away.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::net::{Ipv4Addr, SocketAddr, SocketAddrV4};
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use bytes::{Buf, BufMut, BytesMut};
use ipnet::Ipv4Net;
use plexus_api::{BgpSession, BgpState};
use prometheus_client::metrics::family::Family;
use prometheus_client::metrics::gauge::Gauge;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;
use tokio::net::tcp::{ReadHalf, WriteHalf};
use tokio::sync::{Notify, watch};
use tokio::time::Instant;
use tracing::{debug, info, warn};

use crate::config::BgpPeer;
use crate::metrics::PeerLabels;

/// The node's prefixes: its pod CIDR and the Service addresses it announces. `None` until the
/// first set is known; sessions connect only once it is.
pub type Prefixes = watch::Receiver<Option<BTreeSet<Ipv4Net>>>;

/// The sessions as the inventory shows them, keyed by a number given to each session.
pub type Sessions = Arc<Mutex<BTreeMap<u64, BgpSession>>>;

/// `AS_TRANS` in a 2-octet field.
const AS_TRANS_16: u16 = 23_456;

/// The hold time the agent offers, in seconds.
pub const HOLD_TIME: u16 = 90;

/// How long a peer that supports graceful restart keeps the node's route after the session
/// drops, in seconds.
pub const RESTART_TIME: u16 = 120;

/// How long a connection may take to open.
const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);

/// The largest message without the extended message capability, which the agent does not
/// offer.
const MAX_MESSAGE: usize = 4096;

/// Marker, length and type.
const HEADER: usize = 19;

const OPEN: u8 = 1;
const UPDATE: u8 = 2;
const NOTIFICATION: u8 = 3;
const KEEPALIVE: u8 = 4;
const ROUTE_REFRESH: u8 = 5;

/// Path attribute flags: well-known transitive, and optional transitive.
const WELL_KNOWN: u8 = 0x40;
const OPTIONAL_TRANSITIVE: u8 = 0xc0;

/// Path attribute types.
const ORIGIN: u8 = 1;
const AS_PATH: u8 = 2;
const NEXT_HOP: u8 = 3;
const LOCAL_PREF: u8 = 5;
const AS4_PATH: u8 = 17;

/// `AS_SEQUENCE`, the AS path segment type for an ordered path.
const AS_SEQUENCE: u8 = 2;

/// Capability codes.
const CAP_MULTIPROTOCOL: u8 = 1;
const CAP_GRACEFUL_RESTART: u8 = 64;
const CAP_FOUR_OCTET_AS: u8 = 65;

/// The optional parameter that carries capabilities.
const PARAM_CAPABILITIES: u8 = 2;

/// How this node speaks to its peers.
#[derive(Debug, Clone)]
pub struct Speaker {
    /// The AS the node speaks as.
    pub asn: u32,
    /// Its router ID: the node's `InternalIP`.
    pub router_id: Ipv4Addr,
    /// The hold time it offers, in seconds.
    pub hold_time: u16,
    /// The first delay before connecting again, doubled after every failure.
    pub retry: Duration,
    /// The longest delay before connecting again.
    pub retry_max: Duration,
}

impl Speaker {
    /// A speaker with the default hold time and retry delays.
    #[must_use]
    pub const fn new(asn: u32, router_id: Ipv4Addr) -> Self {
        Self {
            asn,
            router_id,
            hold_time: HOLD_TIME,
            retry: Duration::from_secs(1),
            retry_max: Duration::from_secs(30),
        }
    }
}

/// A NOTIFICATION: an error code, a subcode and data.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Notification {
    /// The error code.
    pub code: u8,
    /// The error subcode.
    pub subcode: u8,
    /// Data that shows what was wrong.
    pub data: Vec<u8>,
}

impl Notification {
    const fn new(code: u8, subcode: u8) -> Self {
        Self {
            code,
            subcode,
            data: Vec::new(),
        }
    }

    fn with(code: u8, subcode: u8, data: &[u8]) -> Self {
        Self {
            code,
            subcode,
            data: data.to_vec(),
        }
    }
}

impl fmt::Display for Notification {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let (name, sub) = match (self.code, self.subcode) {
            (1, s) => (
                "message header error",
                match s {
                    1 => "connection not synchronized",
                    2 => "bad message length",
                    3 => "bad message type",
                    _ => "",
                },
            ),
            (2, s) => (
                "OPEN message error",
                match s {
                    1 => "unsupported version number",
                    2 => "bad peer AS",
                    3 => "bad BGP identifier",
                    4 => "unsupported optional parameter",
                    6 => "unacceptable hold time",
                    7 => "unsupported capability",
                    _ => "",
                },
            ),
            (3, _) => ("UPDATE message error", ""),
            (4, _) => ("hold timer expired", ""),
            (5, s) => (
                "finite state machine error",
                match s {
                    1 => "unexpected message in OpenSent",
                    2 => "unexpected message in OpenConfirm",
                    3 => "unexpected message in Established",
                    _ => "",
                },
            ),
            (6, s) => (
                "cease",
                match s {
                    1 => "maximum number of prefixes reached",
                    2 => "administrative shutdown",
                    3 => "peer de-configured",
                    4 => "administrative reset",
                    5 => "connection rejected",
                    6 => "other configuration change",
                    7 => "connection collision resolution",
                    8 => "out of resources",
                    9 => "hard reset",
                    _ => "",
                },
            ),
            _ => ("unknown error", ""),
        };
        write!(f, "{}/{} {name}", self.code, self.subcode)?;
        if !sub.is_empty() {
            write!(f, ": {sub}")?;
        }
        Ok(())
    }
}

/// A peer's OPEN, as far as the agent reads it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Open {
    /// The peer's AS: from the 4-octet capability, or the 2-octet field without it.
    pub asn: u32,
    /// The hold time it offers, in seconds.
    pub hold_time: u16,
    /// Its router ID.
    pub router_id: Ipv4Addr,
    /// Whether it speaks 4-octet AS numbers.
    pub four_octet: bool,
    /// Whether it supports graceful restart.
    pub graceful_restart: bool,
}

/// A message from the peer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Message {
    /// OPEN.
    Open(Open),
    /// UPDATE, which the agent does not read.
    Update,
    /// NOTIFICATION: the peer closes the session.
    Notification(Notification),
    /// KEEPALIVE.
    Keepalive,
    /// ROUTE-REFRESH, which the agent does not offer and ignores.
    RouteRefresh,
}

/// What the two OPENs agreed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Session {
    /// The hold time, in seconds; 0: no keepalives.
    pub hold_time: u16,
    /// Whether the peer is in the node's AS.
    pub internal: bool,
    /// Whether AS numbers are written with 4 octets.
    pub four_octet: bool,
}

/// One message with its header.
fn message(kind: u8, body: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(HEADER + body.len());
    out.extend_from_slice(&[0xff; 16]);
    // Every message the agent writes is far below 4,096 bytes.
    out.put_u16(u16::try_from(HEADER + body.len()).unwrap_or(u16::MAX));
    out.push(kind);
    out.extend_from_slice(body);
    out
}

/// The AS in a 2-octet field: itself, or `AS_TRANS` when it needs 4 octets.
fn two_octet(asn: u32) -> u16 {
    u16::try_from(asn).unwrap_or(AS_TRANS_16)
}

/// The agent's OPEN: version 4, its AS, hold time and router ID, and the capabilities for
/// IPv4 unicast, 4-octet AS numbers and graceful restart with the forwarding state kept.
#[must_use]
pub fn open(speaker: &Speaker) -> Vec<u8> {
    let mut caps = Vec::new();
    // IPv4 (AFI 1), unicast (SAFI 1).
    caps.extend_from_slice(&[CAP_MULTIPROTOCOL, 4, 0, 1, 0, 1]);
    caps.extend_from_slice(&[CAP_FOUR_OCTET_AS, 4]);
    caps.put_u32(speaker.asn);
    // Restart flags 0 and the restart time in 12 bits, then IPv4 unicast with the "forwarding
    // state preserved" flag.
    caps.extend_from_slice(&[CAP_GRACEFUL_RESTART, 6]);
    caps.put_u16(RESTART_TIME & 0x0fff);
    caps.extend_from_slice(&[0, 1, 1, 0x80]);
    let mut body = vec![4];
    body.put_u16(two_octet(speaker.asn));
    body.put_u16(speaker.hold_time);
    body.extend_from_slice(&speaker.router_id.octets());
    let caps_len = u8::try_from(caps.len()).unwrap_or(u8::MAX);
    body.push(caps_len + 2);
    body.extend_from_slice(&[PARAM_CAPABILITIES, caps_len]);
    body.extend_from_slice(&caps);
    message(OPEN, &body)
}

/// A prefix as UPDATE messages write it: the length, then as many octets as it needs.
fn encode_prefix(prefix: Ipv4Net) -> Vec<u8> {
    let len = prefix.prefix_len();
    let mut out = vec![len];
    out.extend_from_slice(&prefix.network().octets()[..usize::from(len.div_ceil(8))]);
    out
}

/// Groups encoded prefixes into runs of at most `room` bytes.
fn runs(prefixes: &[Ipv4Net], room: usize) -> Vec<Vec<u8>> {
    let mut out: Vec<Vec<u8>> = Vec::new();
    for encoded in prefixes.iter().map(|p| encode_prefix(*p)) {
        match out.last_mut() {
            Some(run) if run.len() + encoded.len() <= room => run.extend_from_slice(&encoded),
            _ => out.push(encoded),
        }
    }
    out
}

/// The path attributes of the node's announcements with `next_hop`.
fn attributes(speaker: &Speaker, session: Session, next_hop: Ipv4Addr) -> Vec<u8> {
    let mut attrs = vec![WELL_KNOWN, ORIGIN, 1, 0]; // IGP
    match (session.internal, session.four_octet) {
        // Inside the AS the path is empty.
        (true, _) => attrs.extend_from_slice(&[WELL_KNOWN, AS_PATH, 0]),
        (false, true) => {
            attrs.extend_from_slice(&[WELL_KNOWN, AS_PATH, 6, AS_SEQUENCE, 1]);
            attrs.put_u32(speaker.asn);
        }
        (false, false) => {
            attrs.extend_from_slice(&[WELL_KNOWN, AS_PATH, 4, AS_SEQUENCE, 1]);
            attrs.put_u16(two_octet(speaker.asn));
        }
    }
    attrs.extend_from_slice(&[WELL_KNOWN, NEXT_HOP, 4]);
    attrs.extend_from_slice(&next_hop.octets());
    if session.internal {
        attrs.extend_from_slice(&[WELL_KNOWN, LOCAL_PREF, 4]);
        attrs.put_u32(100);
    }
    // A peer without 4-octet AS numbers carries the real path in AS4_PATH (RFC 6793).
    if !session.internal && !session.four_octet && speaker.asn > u32::from(u16::MAX) {
        attrs.extend_from_slice(&[OPTIONAL_TRANSITIVE, AS4_PATH, 6, AS_SEQUENCE, 1]);
        attrs.put_u32(speaker.asn);
    }
    attrs
}

/// The UPDATEs announcing `prefixes` with `next_hop`, each at most 4,096 bytes.
#[must_use]
pub fn updates(
    speaker: &Speaker,
    session: Session,
    next_hop: Ipv4Addr,
    prefixes: &[Ipv4Net],
) -> Vec<Vec<u8>> {
    let attrs = attributes(speaker, session, next_hop);
    // The header, the empty withdrawn routes field and the attributes' length come first.
    let room = MAX_MESSAGE - HEADER - 4 - attrs.len();
    runs(prefixes, room)
        .into_iter()
        .map(|nlri| {
            let mut body = vec![0, 0]; // nothing withdrawn
            body.put_u16(u16::try_from(attrs.len()).unwrap_or(u16::MAX));
            body.extend_from_slice(&attrs);
            body.extend_from_slice(&nlri);
            message(UPDATE, &body)
        })
        .collect()
}

/// The UPDATEs withdrawing `prefixes`, each at most 4,096 bytes, without path attributes.
#[must_use]
pub fn withdrawals(prefixes: &[Ipv4Net]) -> Vec<Vec<u8>> {
    runs(prefixes, MAX_MESSAGE - HEADER - 4)
        .into_iter()
        .map(|withdrawn| {
            let mut body = Vec::with_capacity(withdrawn.len() + 4);
            body.put_u16(u16::try_from(withdrawn.len()).unwrap_or(u16::MAX));
            body.extend_from_slice(&withdrawn);
            body.put_u16(0); // no path attributes
            message(UPDATE, &body)
        })
        .collect()
}

/// End-of-RIB for IPv4 unicast: an UPDATE with nothing in it.
#[must_use]
pub fn end_of_rib() -> Vec<u8> {
    message(UPDATE, &[0, 0, 0, 0])
}

/// A KEEPALIVE.
#[must_use]
pub fn keepalive() -> Vec<u8> {
    message(KEEPALIVE, &[])
}

/// A NOTIFICATION.
#[must_use]
pub fn notification(n: &Notification) -> Vec<u8> {
    let mut body = vec![n.code, n.subcode];
    body.extend_from_slice(&n.data);
    message(NOTIFICATION, &body)
}

/// Takes one whole message off the front of `buf`; `None` until one has arrived.
///
/// # Errors
///
/// Returns the NOTIFICATION to send for a malformed message.
pub fn frame(buf: &mut BytesMut) -> Result<Option<Message>, Notification> {
    if buf.len() < HEADER {
        return Ok(None);
    }
    if buf[..16] != [0xff; 16] {
        return Err(Notification::new(1, 1));
    }
    let len = usize::from(u16::from_be_bytes([buf[16], buf[17]]));
    let kind = buf[18];
    let min = match kind {
        OPEN => 29,
        UPDATE | ROUTE_REFRESH => 23,
        NOTIFICATION => 21,
        KEEPALIVE => HEADER,
        _ => return Err(Notification::with(1, 3, &[kind])),
    };
    if len < min || len > MAX_MESSAGE || (kind == KEEPALIVE && len != HEADER) {
        return Err(Notification::with(1, 2, &buf[16..18]));
    }
    if buf.len() < len {
        return Ok(None);
    }
    let msg = buf.split_to(len);
    let body = &msg[HEADER..];
    Ok(Some(match kind {
        OPEN => Message::Open(decode_open(body)?),
        UPDATE => Message::Update,
        NOTIFICATION => Message::Notification(Notification::with(body[0], body[1], &body[2..])),
        KEEPALIVE => Message::Keepalive,
        _ => Message::RouteRefresh,
    }))
}

/// Reads an OPEN's body. Only version 4 and the capabilities optional parameter are
/// accepted; unknown capabilities are skipped.
fn decode_open(body: &[u8]) -> Result<Open, Notification> {
    let malformed = || Notification::new(2, 0);
    let mut b = body;
    let version = b.get_u8();
    if version != 4 {
        return Err(Notification::with(2, 1, &[0, 4]));
    }
    let asn2 = b.get_u16();
    let hold_time = b.get_u16();
    let router_id = Ipv4Addr::from(b.get_u32());
    let params_len = usize::from(b.get_u8());
    if params_len != b.len() {
        return Err(malformed());
    }
    let (mut asn4, mut graceful_restart) = (None, false);
    while b.has_remaining() {
        if b.len() < 2 {
            return Err(malformed());
        }
        let (kind, len) = (b.get_u8(), usize::from(b.get_u8()));
        if b.len() < len {
            return Err(malformed());
        }
        let (mut caps, rest) = b.split_at(len);
        b = rest;
        if kind != PARAM_CAPABILITIES {
            return Err(Notification::with(2, 4, &[kind]));
        }
        while caps.has_remaining() {
            if caps.len() < 2 {
                return Err(malformed());
            }
            let (code, len) = (caps.get_u8(), usize::from(caps.get_u8()));
            if caps.len() < len {
                return Err(malformed());
            }
            let (value, rest) = caps.split_at(len);
            caps = rest;
            match code {
                CAP_FOUR_OCTET_AS if len == 4 => {
                    asn4 = Some(u32::from_be_bytes([value[0], value[1], value[2], value[3]]));
                }
                CAP_GRACEFUL_RESTART => graceful_restart = true,
                _ => {}
            }
        }
    }
    Ok(Open {
        asn: asn4.unwrap_or_else(|| u32::from(asn2)),
        hold_time,
        router_id,
        four_octet: asn4.is_some(),
        graceful_restart,
    })
}

/// Checks the peer's OPEN against what the agent expects of it.
///
/// # Errors
///
/// Returns the NOTIFICATION for another AS, an unacceptable hold time or a bad router ID.
pub fn check(speaker: &Speaker, peer_asn: u32, open: &Open) -> Result<Session, Notification> {
    if open.asn != peer_asn {
        return Err(Notification::new(2, 2));
    }
    if open.hold_time == 1 || open.hold_time == 2 {
        return Err(Notification::new(2, 6));
    }
    let internal = peer_asn == speaker.asn;
    if open.router_id.is_unspecified() || (internal && open.router_id == speaker.router_id) {
        return Err(Notification::new(2, 3));
    }
    Ok(Session {
        hold_time: open.hold_time.min(speaker.hold_time),
        internal,
        four_octet: open.four_octet,
    })
}

/// Why a session or an attempt ended.
#[derive(Debug)]
enum End {
    /// Connecting failed.
    Connect(String),
    /// The peer closed the connection.
    Closed,
    /// Reading or writing failed.
    Io(std::io::Error),
    /// The peer sent a NOTIFICATION.
    Received(Notification),
    /// The agent sent a NOTIFICATION.
    Sent(Notification),
    /// The peer's OPEN did not come in time.
    NoOpen,
    /// The peer is no longer chosen for the node.
    Stopped,
}

impl fmt::Display for End {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Connect(e) => write!(f, "connecting: {e}"),
            Self::Closed => f.write_str("the peer closed the connection"),
            Self::Io(e) => write!(f, "connection failed: {e}"),
            Self::Received(n) => write!(f, "received NOTIFICATION {n}"),
            Self::Sent(n) => write!(f, "sent NOTIFICATION {n}"),
            Self::NoOpen => f.write_str("the peer sent no OPEN in time"),
            Self::Stopped => f.write_str("the peer is no longer chosen for this node"),
        }
    }
}

impl From<std::io::Error> for End {
    fn from(e: std::io::Error) -> Self {
        Self::Io(e)
    }
}

/// Where a session reports its state: its row in the shared sessions and its metric.
#[derive(Debug, Clone)]
pub struct Report {
    sessions: Sessions,
    id: u64,
    up: Gauge,
}

fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

impl Report {
    /// Changes the session's row; nothing once the row is gone, when the peer is no longer
    /// chosen.
    fn update(&self, f: impl FnOnce(&mut BgpSession)) {
        if let Ok(mut sessions) = self.sessions.lock()
            && let Some(s) = sessions.get_mut(&self.id)
        {
            f(s);
        }
    }

    fn state(&self, state: BgpState) {
        self.update(|s| {
            if s.state != state {
                s.state = state;
                s.since = now();
            }
        });
    }

    fn established(&self, peer: SocketAddrV4, prefixes: &BTreeSet<Ipv4Net>) {
        self.update(|s| {
            s.state = BgpState::Established;
            s.since = now();
            s.announced = prefixes.iter().copied().collect();
        });
        self.up.set(1);
        info!(%peer, prefixes = prefixes.len(), "BGP session established");
    }

    fn announced(&self, prefixes: &BTreeSet<Ipv4Net>) {
        self.update(|s| s.announced = prefixes.iter().copied().collect());
    }

    /// Records why the session or attempt ended; logs it as a warning when it differs from
    /// the last reason, so a peer that stays down is not reported every retry.
    fn ended(&self, peer: SocketAddrV4, why: &End, established: bool) {
        let error = why.to_string();
        let mut repeated = false;
        self.update(|s| {
            repeated = !established && s.last_error.as_deref() == Some(error.as_str());
            s.state = BgpState::Idle;
            s.since = now();
            s.announced.clear();
            s.last_error = Some(error.clone());
        });
        self.up.set(0);
        if repeated {
            debug!(%peer, error, "BGP session still failing");
        } else {
            warn!(%peer, error, established, "BGP session ended; connecting again");
        }
    }
}

/// The next delay before connecting again: doubled, at most `max`.
#[must_use]
pub fn backoff(delay: Duration, max: Duration) -> Duration {
    (delay * 2).min(max)
}

/// The wait before connecting again for a retry step `delay`: between half the step and the
/// whole step, placed by `random`. Agents that lost their sessions together, when a router
/// restarts, then do not all connect again at the same moment.
#[must_use]
pub fn jittered(delay: Duration, random: u64) -> Duration {
    let half = delay / 2;
    let spread = u64::try_from(delay.saturating_sub(half).as_nanos()).unwrap_or(u64::MAX);
    half + Duration::from_nanos(random % spread.saturating_add(1))
}

/// A random value for [`jittered`]: the hash of nothing, keyed by a fresh `RandomState`
/// whose keys come from the OS. Enough to spread reconnections; nothing depends on it being
/// secret.
fn random() -> u64 {
    use std::hash::{BuildHasher, Hasher, RandomState};
    RandomState::new().build_hasher().finish()
}

/// A running session's stop signal.
#[derive(Debug)]
struct Running {
    id: u64,
    stop: watch::Sender<bool>,
}

/// The node's sessions: one with every configured peer whose selector the node's labels
/// match, started and stopped as the labels change.
#[derive(Debug)]
pub struct Peers {
    speaker: Arc<Speaker>,
    configured: Vec<BgpPeer>,
    prefixes: Prefixes,
    sessions: Sessions,
    up: Family<PeerLabels, Gauge>,
    running: BTreeMap<SocketAddrV4, Running>,
    next_id: u64,
}

impl Peers {
    /// No sessions yet: [`Peers::choose`] starts them. `up` gets one series per chosen peer.
    #[must_use]
    pub fn new(
        speaker: Speaker,
        configured: Vec<BgpPeer>,
        prefixes: Prefixes,
        up: Family<PeerLabels, Gauge>,
    ) -> Self {
        Self {
            speaker: Arc::new(speaker),
            configured,
            prefixes,
            sessions: Sessions::default(),
            up,
            running: BTreeMap::new(),
            next_id: 0,
        }
    }

    /// The sessions, for the inventory.
    #[must_use]
    pub fn sessions(&self) -> Sessions {
        Arc::clone(&self.sessions)
    }

    /// Chooses the peers for a node with `labels`: starts a session with every peer newly
    /// chosen and stops the sessions with peers no longer chosen.
    pub fn choose(&mut self, labels: &BTreeMap<String, String>) {
        let chosen: BTreeMap<SocketAddrV4, &BgpPeer> = self
            .configured
            .iter()
            .filter(|p| p.selects(labels))
            .map(|p| (p.addr, p))
            .collect();
        let gone: Vec<SocketAddrV4> = self
            .running
            .keys()
            .filter(|addr| !chosen.contains_key(addr))
            .copied()
            .collect();
        for addr in gone {
            if let Some(running) = self.running.remove(&addr) {
                let _ = running.stop.send(true);
                if let Ok(mut sessions) = self.sessions.lock() {
                    sessions.remove(&running.id);
                }
                self.up.remove(&PeerLabels {
                    peer: addr.to_string(),
                });
                info!(peer = %addr, "BGP peer no longer chosen for this node; ending its session");
            }
        }
        for (addr, peer) in chosen {
            if self.running.contains_key(&addr) {
                continue;
            }
            let id = self.next_id;
            self.next_id += 1;
            if let Ok(mut sessions) = self.sessions.lock() {
                sessions.insert(
                    id,
                    BgpSession {
                        peer: addr,
                        asn: peer.asn,
                        state: BgpState::Idle,
                        since: now(),
                        announced: Vec::new(),
                        last_error: None,
                    },
                );
            }
            let report = Report {
                sessions: Arc::clone(&self.sessions),
                id,
                up: self
                    .up
                    .get_or_create(&PeerLabels {
                        peer: addr.to_string(),
                    })
                    .clone(),
            };
            let (stop, stopped) = watch::channel(false);
            tokio::spawn(run(
                Arc::clone(&self.speaker),
                peer.clone(),
                report,
                self.prefixes.clone(),
                stopped,
            ));
            self.running.insert(addr, Running { id, stop });
            info!(peer = %addr, asn = peer.asn, "BGP peer chosen for this node");
        }
    }
}

/// How long the announcements wait for changes to stop before they are recomputed.
const SETTLE: Duration = Duration::from_millis(200);

/// How often the announcements look for the Service addresses until they are known once.
const POLL: Duration = Duration::from_millis(500);

/// Publishes the node's prefixes into `prefixes`: its pod CIDR and the Service addresses
/// `addresses` returns, as /32s, recomputed after every notification on `changed` and every
/// `resync`. `addresses` returns `None` while they are not known. If they are not known
/// `wait` after the start, the pod CIDR is published alone, so the sessions announce it; the
/// Service addresses join when they are known.
pub async fn announce(
    prefixes: watch::Sender<Option<BTreeSet<Ipv4Net>>>,
    pod_cidr: Ipv4Net,
    wait: Duration,
    resync: Duration,
    changed: Arc<Notify>,
    mut addresses: impl FnMut() -> Option<BTreeSet<Ipv4Addr>> + Send,
) {
    let started = Instant::now();
    let mut resync = tokio::time::interval(resync);
    resync.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    let mut settle: Option<Instant> = None;
    let mut known = false;
    loop {
        let settled = async {
            match settle {
                Some(at) => tokio::time::sleep_until(at).await,
                None => std::future::pending().await,
            }
        };
        tokio::select! {
            () = changed.notified() => {
                settle.get_or_insert_with(|| Instant::now() + SETTLE);
                continue;
            }
            () = settled => settle = None,
            _ = resync.tick() => {}
            () = tokio::time::sleep(POLL), if !known => {}
        }
        let set = match addresses() {
            Some(addresses) => {
                known = true;
                addresses
            }
            None if started.elapsed() >= wait && prefixes.borrow().is_none() => {
                warn!(
                    waited = ?wait,
                    "the Services are not known yet; announcing the pod CIDR alone until they are"
                );
                BTreeSet::new()
            }
            None => continue,
        };
        let mut next: BTreeSet<Ipv4Net> = set.into_iter().map(Ipv4Net::from).collect();
        next.insert(pod_cidr);
        prefixes.send_if_modified(|current| {
            if current.as_ref() == Some(&next) {
                return false;
            }
            let before = current.take().unwrap_or_default();
            let added: Vec<String> = next.difference(&before).map(ToString::to_string).collect();
            let withdrawn: Vec<String> =
                before.difference(&next).map(ToString::to_string).collect();
            info!(
                ?added,
                ?withdrawn,
                prefixes = next.len(),
                "BGP announcements changed"
            );
            *current = Some(next);
            true
        });
    }
}

/// Waits until the session is told to stop; never when its stop signal is gone, as when the
/// agent itself stops, so sessions then end without a cease.
async fn stopped(stop: &mut watch::Receiver<bool>) {
    if stop.wait_for(|s| *s).await.is_err() {
        std::future::pending::<()>().await;
    }
}

/// Runs `f` unless the session is told to stop first.
async fn unless_stopped<F: Future>(stop: &mut watch::Receiver<bool>, f: F) -> Option<F::Output> {
    tokio::select! {
        biased;
        () = stopped(stop) => None,
        out = f => Some(out),
    }
}

/// Waits until the prefixes change; never when nothing publishes them any more.
async fn changed(prefixes: &mut Prefixes) {
    if prefixes.changed().await.is_err() {
        std::future::pending::<()>().await;
    }
}

/// Keeps a session with `peer` up until it is told to stop. Connects only once the node's
/// first prefix set is known.
pub async fn run(
    speaker: Arc<Speaker>,
    peer: BgpPeer,
    report: Report,
    mut prefixes: Prefixes,
    mut stop: watch::Receiver<bool>,
) {
    let known = async {
        if prefixes.wait_for(Option::is_some).await.is_err() {
            std::future::pending::<()>().await;
        }
    };
    if unless_stopped(&mut stop, known).await.is_none() {
        return;
    }
    let mut delay = speaker.retry;
    loop {
        report.state(BgpState::Connect);
        let mut established = false;
        let mut talking = Talking {
            report: &report,
            established: &mut established,
            prefixes: &mut prefixes,
            stop: &mut stop,
        };
        let why = session(&speaker, &peer, &mut talking).await;
        if matches!(why, End::Stopped) {
            report.up.set(0);
            return;
        }
        report.ended(peer.addr, &why, established);
        if established {
            delay = speaker.retry;
        }
        let wait = tokio::time::sleep(jittered(delay, random()));
        if unless_stopped(&mut stop, wait).await.is_none() {
            return;
        }
        delay = backoff(delay, speaker.retry_max);
    }
}

/// What a session reads and reports beyond its connection.
struct Talking<'a> {
    report: &'a Report,
    /// Set once the session got there.
    established: &'a mut bool,
    prefixes: &'a mut Prefixes,
    stop: &'a mut watch::Receiver<bool>,
}

/// The connection's read side, with the bytes read but not yet taken as messages.
struct Reader<'a> {
    half: ReadHalf<'a>,
    buf: BytesMut,
}

impl Reader<'_> {
    /// The next message, waiting until `deadline`; `None` when it passes.
    async fn next(&mut self, deadline: Option<Instant>) -> Result<Option<Message>, End> {
        loop {
            if let Some(msg) = frame(&mut self.buf).map_err(End::Sent)? {
                return Ok(Some(msg));
            }
            let read = self.half.read_buf(&mut self.buf);
            let n = match deadline {
                Some(at) => match tokio::time::timeout_at(at, read).await {
                    Ok(n) => n?,
                    Err(_) => return Ok(None),
                },
                None => read.await?,
            };
            if n == 0 {
                return Err(End::Closed);
            }
        }
    }

    /// The next message, as [`Reader::next`], unless the session is told to stop first.
    async fn next_or_stop(
        &mut self,
        deadline: Option<Instant>,
        stop: &mut watch::Receiver<bool>,
    ) -> Result<Option<Message>, End> {
        unless_stopped(stop, self.next(deadline))
            .await
            .unwrap_or(Err(End::Stopped))
    }
}

/// Sends a NOTIFICATION for `end` when it calls for one, so the peer learns why.
async fn finish(writer: &mut WriteHalf<'_>, end: End) -> End {
    if let End::Sent(n) = &end {
        let _ = writer.write_all(&notification(n)).await;
        let _ = writer.shutdown().await;
    }
    end
}

/// One connection, from connecting until it ends.
async fn session(speaker: &Speaker, peer: &BgpPeer, talking: &mut Talking<'_>) -> End {
    let connect = tokio::time::timeout(CONNECT_TIMEOUT, TcpStream::connect(peer.addr));
    let mut stream = match unless_stopped(talking.stop, connect).await {
        None => return End::Stopped,
        Some(Ok(Ok(stream))) => stream,
        Some(Ok(Err(e))) => return End::Connect(e.to_string()),
        Some(Err(_)) => return End::Connect("timed out".into()),
    };
    let _ = stream.set_nodelay(true);
    let next_hop = match stream.local_addr() {
        Ok(SocketAddr::V4(local)) => *local.ip(),
        Ok(other) => return End::Connect(format!("connected from {other}, not IPv4")),
        Err(e) => return End::Io(e),
    };
    let (read, mut writer) = stream.split();
    let mut reader = Reader {
        half: read,
        buf: BytesMut::with_capacity(MAX_MESSAGE),
    };
    let result = talk(speaker, peer, talking, next_hop, &mut reader, &mut writer).await;
    match result {
        Ok(never) => match never {},
        Err(end) => finish(&mut writer, end).await,
    }
}

/// The next keepalive tick; never without a hold time.
async fn tick(ticks: Option<&mut tokio::time::Interval>) {
    match ticks {
        Some(t) => {
            t.tick().await;
        }
        None => std::future::pending().await,
    }
}

/// Writes UPDATEs that turn the announced `before` into `after`: withdrawals first, then the
/// new prefixes.
async fn send_changes(
    writer: &mut WriteHalf<'_>,
    speaker: &Speaker,
    agreed: Session,
    next_hop: Ipv4Addr,
    before: &BTreeSet<Ipv4Net>,
    after: &BTreeSet<Ipv4Net>,
) -> Result<(), End> {
    let gone: Vec<Ipv4Net> = before.difference(after).copied().collect();
    let new: Vec<Ipv4Net> = after.difference(before).copied().collect();
    let mut out = Vec::new();
    for msg in withdrawals(&gone)
        .into_iter()
        .chain(updates(speaker, agreed, next_hop, &new))
    {
        out.extend_from_slice(&msg);
    }
    writer.write_all(&out).await?;
    Ok(())
}

/// The session's messages; returns only how it ended.
async fn talk(
    speaker: &Speaker,
    peer: &BgpPeer,
    talking: &mut Talking<'_>,
    next_hop: Ipv4Addr,
    reader: &mut Reader<'_>,
    writer: &mut WriteHalf<'_>,
) -> Result<std::convert::Infallible, End> {
    let report = talking.report;
    writer.write_all(&open(speaker)).await?;
    report.state(BgpState::OpenSent);
    let wait = Instant::now() + Duration::from_secs(u64::from(HOLD_TIME));
    let theirs = match reader.next_or_stop(Some(wait), talking.stop).await? {
        Some(Message::Open(open)) => open,
        Some(Message::Notification(n)) => return Err(End::Received(n)),
        Some(_) => return Err(End::Sent(Notification::new(5, 1))),
        None => return Err(End::NoOpen),
    };
    let agreed = check(speaker, peer.asn, &theirs).map_err(End::Sent)?;
    writer.write_all(&keepalive()).await?;
    report.state(BgpState::OpenConfirm);
    let hold = (agreed.hold_time > 0).then(|| Duration::from_secs(u64::from(agreed.hold_time)));
    let wait = Instant::now() + hold.unwrap_or(Duration::from_secs(u64::from(HOLD_TIME)));
    match reader.next_or_stop(Some(wait), talking.stop).await? {
        Some(Message::Keepalive) => {}
        Some(Message::Notification(n)) => return Err(End::Received(n)),
        Some(_) => return Err(End::Sent(Notification::new(5, 2))),
        None => return Err(End::Sent(Notification::new(4, 0))),
    }
    *talking.established = true;
    let mut announced = talking
        .prefixes
        .borrow_and_update()
        .clone()
        .unwrap_or_default();
    report.established(peer.addr, &announced);
    send_changes(
        writer,
        speaker,
        agreed,
        next_hop,
        &BTreeSet::new(),
        &announced,
    )
    .await?;
    writer.write_all(&end_of_rib()).await?;

    // Keepalives every third of the hold time; none when it is 0.
    let mut ticks = hold.map(|h| {
        let mut t = tokio::time::interval_at(Instant::now() + h / 3, h / 3);
        t.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        t
    });
    let mut expires = hold.map(|h| Instant::now() + h);
    loop {
        tokio::select! {
            biased;
            () = stopped(talking.stop) => {
                // The node leaves this peer on purpose: the peer should withdraw its routes
                // now rather than keep them for a restart.
                let _ = writer.write_all(&notification(&Notification::new(6, 3))).await;
                let _ = writer.shutdown().await;
                return Err(End::Stopped);
            }
            () = tick(ticks.as_mut()) => {
                writer.write_all(&keepalive()).await?;
            }
            () = changed(talking.prefixes) => {
                let next = talking.prefixes.borrow_and_update().clone();
                if let Some(next) = next.filter(|n| *n != announced) {
                    send_changes(writer, speaker, agreed, next_hop, &announced, &next).await?;
                    announced = next;
                    report.announced(&announced);
                }
            }
            msg = reader.next(expires) => match msg? {
                Some(Message::Keepalive | Message::Update | Message::RouteRefresh) => {
                    expires = hold.map(|h| Instant::now() + h);
                }
                Some(Message::Notification(n)) => return Err(End::Received(n)),
                Some(Message::Open(_)) => return Err(End::Sent(Notification::new(5, 3))),
                None => return Err(End::Sent(Notification::new(4, 0))),
            },
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::net::TcpListener;

    const ROUTER: Ipv4Addr = Ipv4Addr::new(192, 0, 2, 1);

    fn speaker(asn: u32) -> Speaker {
        Speaker {
            retry: Duration::from_millis(50),
            retry_max: Duration::from_millis(200),
            ..Speaker::new(asn, Ipv4Addr::new(10, 0, 0, 1))
        }
    }

    fn net(text: &str) -> Ipv4Net {
        text.parse().unwrap()
    }

    /// The pod CIDR alone.
    fn pod_cidr() -> BTreeSet<Ipv4Net> {
        BTreeSet::from([net("10.244.1.0/24")])
    }

    fn bgp_peer(addr: SocketAddrV4, asn: u32, selector: &[(&str, &str)]) -> BgpPeer {
        BgpPeer {
            addr,
            asn,
            node_selector: selector
                .iter()
                .map(|(k, v)| ((*k).to_string(), (*v).to_string()))
                .collect(),
        }
    }

    async fn listen() -> (TcpListener, SocketAddrV4) {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let SocketAddr::V4(addr) = listener.local_addr().unwrap() else {
            unreachable!()
        };
        (listener, addr)
    }

    /// A peer's OPEN: version, 2-octet AS, hold time, router ID and optional parameters.
    fn peer_open(version: u8, asn: u16, hold: u16, id: Ipv4Addr, params: &[u8]) -> Vec<u8> {
        let mut body = vec![version];
        body.put_u16(asn);
        body.put_u16(hold);
        body.extend_from_slice(&id.octets());
        body.push(u8::try_from(params.len()).unwrap());
        body.extend_from_slice(params);
        message(OPEN, &body)
    }

    /// The capabilities parameter with the 4-octet AS capability for `asn`.
    fn four_octet(asn: u32) -> Vec<u8> {
        let mut p = vec![PARAM_CAPABILITIES, 6, CAP_FOUR_OCTET_AS, 4];
        p.put_u32(asn);
        p
    }

    /// Reads one whole message as the peer.
    async fn read(stream: &mut TcpStream) -> Vec<u8> {
        let mut header = [0; HEADER];
        stream.read_exact(&mut header).await.unwrap();
        let len = usize::from(u16::from_be_bytes([header[16], header[17]]));
        let mut msg = header.to_vec();
        msg.resize(len, 0);
        stream.read_exact(&mut msg[HEADER..]).await.unwrap();
        msg
    }

    fn kind(msg: &[u8]) -> u8 {
        msg[18]
    }

    struct Harness {
        listener: TcpListener,
        sessions: Sessions,
        up: Gauge,
        prefixes: watch::Sender<Option<BTreeSet<Ipv4Net>>>,
        task: tokio::task::JoinHandle<()>,
    }

    impl Harness {
        async fn start(speaker: Speaker, peer_asn: u32) -> Self {
            Self::with(speaker, peer_asn, Some(pod_cidr())).await
        }

        async fn with(
            speaker: Speaker,
            peer_asn: u32,
            prefixes: Option<BTreeSet<Ipv4Net>>,
        ) -> Self {
            let (listener, addr) = listen().await;
            let up = Gauge::default();
            let sessions = Sessions::default();
            sessions.lock().unwrap().insert(
                0,
                BgpSession {
                    peer: addr,
                    asn: peer_asn,
                    state: BgpState::Idle,
                    since: 0,
                    announced: Vec::new(),
                    last_error: None,
                },
            );
            let report = Report {
                sessions: Arc::clone(&sessions),
                id: 0,
                up: up.clone(),
            };
            let (prefixes, receiver) = watch::channel(prefixes);
            // Nothing stops these sessions: without its sender the stop signal never comes.
            let (_, stopped) = watch::channel(false);
            let task = tokio::spawn(run(
                Arc::new(speaker),
                bgp_peer(addr, peer_asn, &[]),
                report,
                receiver,
                stopped,
            ));
            Self {
                listener,
                sessions,
                up,
                prefixes,
                task,
            }
        }

        async fn accept(&self) -> TcpStream {
            tokio::time::timeout(Duration::from_secs(5), self.listener.accept())
                .await
                .expect("the agent connects")
                .unwrap()
                .0
        }

        fn session(&self) -> BgpSession {
            self.sessions.lock().unwrap()[&0].clone()
        }

        /// Waits until the last error is `error`.
        async fn ended_with(&self, error: &str) {
            for _ in 0..100 {
                if self.session().last_error.as_deref() == Some(error)
                    && self.session().state != BgpState::Established
                {
                    return;
                }
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
            panic!("last error {:?}, wanted {error:?}", self.session());
        }
    }

    impl Drop for Harness {
        fn drop(&mut self) {
            self.task.abort();
        }
    }

    /// Exchanges OPENs and KEEPALIVEs as the peer on an accepted connection, and returns the
    /// agent's OPEN and its first UPDATE, checking that End-of-RIB follows.
    async fn handshake(conn: &mut TcpStream, theirs: &[u8]) -> (Vec<u8>, Vec<u8>) {
        let ours = read(conn).await;
        assert_eq!(kind(&ours), OPEN);
        conn.write_all(theirs).await.unwrap();
        assert_eq!(read(conn).await, keepalive());
        conn.write_all(&keepalive()).await.unwrap();
        let update = read(conn).await;
        assert_eq!(read(conn).await, end_of_rib());
        (ours, update)
    }

    /// Accepts the agent's connection, exchanges OPENs and KEEPALIVEs as the peer, and returns
    /// the connection with the agent's OPEN and its UPDATE.
    async fn establish(h: &Harness, theirs: &[u8]) -> (TcpStream, Vec<u8>, Vec<u8>) {
        let mut conn = h.accept().await;
        let ours = read(&mut conn).await;
        assert_eq!(kind(&ours), OPEN);
        assert_eq!(h.session().state, BgpState::OpenSent);
        conn.write_all(theirs).await.unwrap();
        assert_eq!(read(&mut conn).await, keepalive());
        conn.write_all(&keepalive()).await.unwrap();
        let update = read(&mut conn).await;
        assert_eq!(read(&mut conn).await, end_of_rib());
        (conn, ours, update)
    }

    /// The prefixes in an encoded run.
    fn decode_prefixes(mut b: &[u8]) -> Vec<Ipv4Net> {
        let mut out = Vec::new();
        while let Some((&len, rest)) = b.split_first() {
            let n = usize::from(len.div_ceil(8));
            let mut octets = [0; 4];
            octets[..n].copy_from_slice(&rest[..n]);
            out.push(Ipv4Net::new(Ipv4Addr::from(octets), len).unwrap());
            b = &rest[n..];
        }
        out
    }

    /// An UPDATE's withdrawn routes, path attributes and announced prefixes.
    fn decode_update(msg: &[u8]) -> (Vec<Ipv4Net>, Vec<u8>, Vec<Ipv4Net>) {
        assert_eq!(kind(msg), UPDATE);
        assert_eq!(
            usize::from(u16::from_be_bytes([msg[16], msg[17]])),
            msg.len()
        );
        let body = &msg[HEADER..];
        let withdrawn_len = usize::from(u16::from_be_bytes([body[0], body[1]]));
        let withdrawn = decode_prefixes(&body[2..2 + withdrawn_len]);
        let rest = &body[2 + withdrawn_len..];
        let attrs_len = usize::from(u16::from_be_bytes([rest[0], rest[1]]));
        let attrs = rest[2..2 + attrs_len].to_vec();
        (withdrawn, attrs, decode_prefixes(&rest[2 + attrs_len..]))
    }

    fn header(len: u16, kind: u8) -> Vec<u8> {
        let mut h = vec![0xff; 16];
        h.put_u16(len);
        h.push(kind);
        h
    }

    #[tokio::test]
    async fn a_bgp_session_announces_the_pod_cidr() {
        // eBGP with a peer that speaks 4-octet AS numbers, hold time 3 s.
        let h = Harness::start(speaker(64513), 64512).await;
        let theirs = peer_open(4, 64512, 3, ROUTER, &four_octet(64512));
        let (mut conn, ours, update) = establish(&h, &theirs).await;
        let mut open = header(51, OPEN);
        open.extend_from_slice(&[4, 0xfc, 0x01, 0, 90, 10, 0, 0, 1, 22, 2, 20]);
        open.extend_from_slice(&[1, 4, 0, 1, 0, 1]); // IPv4 unicast
        open.extend_from_slice(&[65, 4, 0, 0, 0xfc, 0x01]); // AS 64513 in 4 octets
        open.extend_from_slice(&[64, 6, 0, 120, 0, 1, 1, 0x80]); // graceful restart, 120 s
        assert_eq!(ours, open);
        let mut expected = header(47, UPDATE);
        expected.extend_from_slice(&[0, 0, 0, 20]);
        expected.extend_from_slice(&[0x40, 1, 1, 0]); // ORIGIN IGP
        expected.extend_from_slice(&[0x40, 2, 6, 2, 1, 0, 0, 0xfc, 0x01]); // AS_PATH 64513
        expected.extend_from_slice(&[0x40, 3, 4, 127, 0, 0, 1]); // NEXT_HOP, the local address
        expected.extend_from_slice(&[24, 10, 244, 1]); // 10.244.1.0/24
        assert_eq!(update, expected);
        let s = h.session();
        assert_eq!(s.state, BgpState::Established);
        assert_eq!(
            s.announced,
            vec!["10.244.1.0/24".parse::<Ipv4Net>().unwrap()]
        );
        assert_eq!(h.up.get(), 1);
        // Keepalives every second, a third of the hold time.
        let started = Instant::now();
        for _ in 0..2 {
            conn.write_all(&keepalive()).await.unwrap();
            assert_eq!(read(&mut conn).await, keepalive());
        }
        let took = started.elapsed();
        assert!(
            took >= Duration::from_millis(1500) && took < Duration::from_millis(2900),
            "{took:?}"
        );
        // A NOTIFICATION ends the session.
        conn.write_all(&notification(&Notification::new(6, 2)))
            .await
            .unwrap();
        h.ended_with("received NOTIFICATION 6/2 cease: administrative shutdown")
            .await;
        assert_eq!(h.up.get(), 0);
        assert_eq!(h.session().announced, Vec::<Ipv4Net>::new());
    }

    #[tokio::test]
    async fn sessions_inside_the_as_and_without_four_octet_numbers() {
        // iBGP with a 4-octet AS: AS_TRANS in the OPEN, an empty AS_PATH and LOCAL_PREF 100.
        let h = Harness::start(speaker(4_200_000_000), 4_200_000_000).await;
        let theirs = peer_open(4, 23456, 0, ROUTER, &four_octet(4_200_000_000));
        let (mut conn, ours, update) = establish(&h, &theirs).await;
        assert_eq!(&ours[20..22], &[0x5b, 0xa0]); // AS_TRANS
        assert_eq!(&ours[37..43], &[65, 4, 0xfa, 0x56, 0xea, 0x00]); // 4200000000
        let mut expected = header(48, UPDATE);
        expected.extend_from_slice(&[0, 0, 0, 21]);
        expected.extend_from_slice(&[0x40, 1, 1, 0]);
        expected.extend_from_slice(&[0x40, 2, 0]); // empty AS_PATH
        expected.extend_from_slice(&[0x40, 3, 4, 127, 0, 0, 1]);
        expected.extend_from_slice(&[0x40, 5, 4, 0, 0, 0, 100]); // LOCAL_PREF 100
        expected.extend_from_slice(&[24, 10, 244, 1]);
        assert_eq!(update, expected);
        // Hold time 0: no keepalives, and silence does not end the session.
        let quiet = tokio::time::timeout(Duration::from_millis(1500), read(&mut conn)).await;
        assert!(quiet.is_err(), "the agent sent {quiet:?}");
        assert_eq!(h.session().state, BgpState::Established);
        drop(h);

        // eBGP with a peer without 4-octet AS numbers: 2-octet AS_PATH with AS_TRANS, and the
        // real path in AS4_PATH.
        let h = Harness::start(speaker(4_200_000_000), 64512).await;
        let theirs = peer_open(4, 64512, 90, ROUTER, &[]);
        let (_conn, _, update) = establish(&h, &theirs).await;
        let mut expected = header(54, UPDATE);
        expected.extend_from_slice(&[0, 0, 0, 27]);
        expected.extend_from_slice(&[0x40, 1, 1, 0]);
        expected.extend_from_slice(&[0x40, 2, 4, 2, 1, 0x5b, 0xa0]); // AS_TRANS
        expected.extend_from_slice(&[0x40, 3, 4, 127, 0, 0, 1]);
        expected.extend_from_slice(&[0xc0, 17, 6, 2, 1, 0xfa, 0x56, 0xea, 0x00]); // AS4_PATH
        expected.extend_from_slice(&[24, 10, 244, 1]);
        assert_eq!(update, expected);
    }

    #[tokio::test]
    async fn the_peers_open_is_checked() {
        let own = Ipv4Addr::new(10, 0, 0, 1);
        for (local, peer, theirs, code, error) in [
            (
                64513,
                64512,
                peer_open(4, 64500, 90, ROUTER, &[]),
                [2, 2],
                "2/2 OPEN message error: bad peer AS",
            ),
            (
                64513,
                64512,
                peer_open(3, 64512, 90, ROUTER, &[]),
                [2, 1],
                "2/1 OPEN message error: unsupported version number",
            ),
            (
                64513,
                64512,
                peer_open(4, 64512, 1, ROUTER, &[]),
                [2, 6],
                "2/6 OPEN message error: unacceptable hold time",
            ),
            (
                64513,
                64512,
                peer_open(4, 64512, 90, Ipv4Addr::UNSPECIFIED, &[]),
                [2, 3],
                "2/3 OPEN message error: bad BGP identifier",
            ),
            (
                64513,
                64513,
                peer_open(4, 64513, 90, own, &[]),
                [2, 3],
                "2/3 OPEN message error: bad BGP identifier",
            ),
            (
                64513,
                64512,
                peer_open(4, 64512, 90, ROUTER, &[1, 2, 0, 0]),
                [2, 4],
                "2/4 OPEN message error: unsupported optional parameter",
            ),
        ] {
            let h = Harness::start(speaker(local), peer).await;
            let mut conn = h.accept().await;
            read(&mut conn).await;
            conn.write_all(&theirs).await.unwrap();
            let sent = read(&mut conn).await;
            assert_eq!(kind(&sent), NOTIFICATION, "{error}");
            assert_eq!(&sent[19..21], &code, "{error}");
            let mut rest = [0; 1];
            assert_eq!(
                conn.read(&mut rest).await.unwrap(),
                0,
                "{error}: not closed"
            );
            h.ended_with(&format!("sent NOTIFICATION {error}")).await;
        }
        // The same OPEN from the expected peer is fine: the router ID only matters inside the AS.
        let open = Open {
            asn: 64512,
            hold_time: 30,
            router_id: own,
            four_octet: false,
            graceful_restart: true,
        };
        assert_eq!(
            check(&speaker(64513), 64512, &open),
            Ok(Session {
                hold_time: 30,
                internal: false,
                four_octet: false
            })
        );
    }

    #[tokio::test]
    async fn a_lost_session_is_retried() {
        let h = Harness::start(speaker(64513), 64512).await;
        // The peer closes the connection after the agent's OPEN.
        let mut conn = h.accept().await;
        read(&mut conn).await;
        drop(conn);
        h.ended_with("the peer closed the connection").await;
        // Established, then silent for the hold time: NOTIFICATION 4 and a new connection.
        let theirs = peer_open(4, 64512, 3, ROUTER, &four_octet(64512));
        let (mut conn, _, _) = establish(&h, &theirs).await;
        let started = Instant::now();
        let sent = loop {
            let msg = read(&mut conn).await;
            if kind(&msg) != KEEPALIVE {
                break msg;
            }
        };
        assert!(
            started.elapsed() >= Duration::from_millis(2500),
            "{:?}",
            started.elapsed()
        );
        assert_eq!(sent, notification(&Notification::new(4, 0)));
        h.ended_with("sent NOTIFICATION 4/0 hold timer expired")
            .await;
        let conn = h.accept().await;
        drop(conn);
        // Malformed messages are answered with the header error.
        let mut conn = h.accept().await;
        read(&mut conn).await;
        conn.write_all(&header(19, 9)).await.unwrap();
        assert_eq!(
            read(&mut conn).await,
            notification(&Notification::with(1, 3, &[9]))
        );
        h.ended_with("sent NOTIFICATION 1/3 message header error: bad message type")
            .await;
        // And connects again after every failure. The delay doubles up to 30 s.
        drop(h.accept().await);
        let mut delay = Duration::from_secs(1);
        let mut delays = vec![delay];
        for _ in 0..6 {
            delay = backoff(delay, Duration::from_secs(30));
            delays.push(delay);
        }
        assert_eq!(
            delays.iter().map(Duration::as_secs).collect::<Vec<_>>(),
            [1, 2, 4, 8, 16, 30, 30]
        );
    }

    #[test]
    fn retry_delays_are_spread() {
        // Each step's wait lies between half the step and the step.
        for secs in [1, 2, 4, 8, 16, 30] {
            let step = Duration::from_secs(secs);
            assert_eq!(jittered(step, 0), step / 2);
            assert_eq!(
                jittered(step, u64::try_from((step / 2).as_nanos()).unwrap()),
                step
            );
            assert!((step / 2..=step).contains(&jittered(step, u64::MAX)));
        }
        // Drawn waits for the 30 s step stay in bounds and differ.
        let step = Duration::from_secs(30);
        let waits: BTreeSet<Duration> = (0..100).map(|_| jittered(step, random())).collect();
        assert!(waits.iter().all(|w| (step / 2..=step).contains(w)));
        assert!(waits.len() > 90, "{} distinct waits of 100", waits.len());
    }

    #[tokio::test]
    async fn a_refused_connection_is_reported() {
        // A port nothing listens on.
        let (listener, addr) = listen().await;
        drop(listener);
        let (_prefixes, receiver) = watch::channel(Some(pod_cidr()));
        let mut peers = Peers::new(
            speaker(64513),
            vec![bgp_peer(addr, 64512, &[])],
            receiver,
            Family::default(),
        );
        peers.choose(&BTreeMap::new());
        let sessions = peers.sessions();
        for _ in 0..100 {
            let s = sessions.lock().unwrap().values().next().unwrap().clone();
            if let Some(error) = s.last_error {
                assert!(
                    error.to_lowercase().contains("connection refused"),
                    "{error}"
                );
                return;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        panic!("no error reported");
    }

    #[tokio::test]
    async fn changed_prefixes_are_announced_and_withdrawn() {
        let h = Harness::start(speaker(64513), 64512).await;
        let theirs = peer_open(4, 64512, 0, ROUTER, &four_octet(64512));
        let (mut conn, _, first) = establish(&h, &theirs).await;
        let (_, attrs, announced) = decode_update(&first);
        assert_eq!(announced, vec![net("10.244.1.0/24")]);
        // Two Service addresses join.
        let mut set = pod_cidr();
        set.extend([net("198.51.100.80/32"), net("198.51.100.81/32")]);
        h.prefixes.send_replace(Some(set.clone()));
        let added = read(&mut conn).await;
        assert_eq!(
            decode_update(&added),
            (
                Vec::new(),
                attrs.clone(),
                vec![net("198.51.100.80/32"), net("198.51.100.81/32")]
            )
        );
        // One leaves: a withdrawal without path attributes.
        set.remove(&net("198.51.100.80/32"));
        h.prefixes.send_replace(Some(set.clone()));
        let gone = read(&mut conn).await;
        let mut expected = header(28, UPDATE);
        expected.extend_from_slice(&[0, 5, 32, 198, 51, 100, 80, 0, 0]);
        assert_eq!(gone, expected);
        // The same set again sends nothing; the session stays up.
        h.prefixes.send_replace(Some(set.clone()));
        let quiet = tokio::time::timeout(Duration::from_millis(300), read(&mut conn)).await;
        assert!(quiet.is_err(), "the agent sent {quiet:?}");
        let s = h.session();
        assert_eq!(s.state, BgpState::Established);
        assert_eq!(
            s.announced,
            vec![net("10.244.1.0/24"), net("198.51.100.81/32")]
        );
    }

    #[test]
    fn long_updates_and_withdrawals_are_split() {
        let session = Session {
            hold_time: 90,
            internal: false,
            four_octet: true,
        };
        let mut prefixes = vec![net("10.244.1.0/24")];
        prefixes.extend((0..2000u32).map(|i| {
            Ipv4Net::new(Ipv4Addr::from(0xc633_0000 + i), 32).unwrap() // 198.51.0.0 onwards
        }));
        let messages = updates(&speaker(64513), session, ROUTER, &prefixes);
        assert!(messages.len() >= 3, "{} messages", messages.len());
        let mut seen = Vec::new();
        for msg in &messages {
            assert!(msg.len() <= MAX_MESSAGE, "{}", msg.len());
            let (withdrawn, attrs, nlri) = decode_update(msg);
            assert_eq!(withdrawn, Vec::<Ipv4Net>::new());
            assert_eq!(attrs, attributes(&speaker(64513), session, ROUTER));
            seen.extend(nlri);
        }
        assert_eq!(seen, prefixes);
        let messages = withdrawals(&prefixes[1..]);
        let mut seen = Vec::new();
        for msg in &messages {
            assert!(msg.len() <= MAX_MESSAGE, "{}", msg.len());
            let (withdrawn, attrs, nlri) = decode_update(msg);
            assert!(attrs.is_empty() && nlri.is_empty());
            seen.extend(withdrawn);
        }
        assert_eq!(seen, &prefixes[1..]);
        assert_eq!(
            updates(&speaker(64513), session, ROUTER, &[]),
            Vec::<Vec<u8>>::new()
        );
        assert_eq!(withdrawals(&[]), Vec::<Vec<u8>>::new());
    }

    #[tokio::test]
    async fn large_announcements_are_split() {
        let services: BTreeSet<Ipv4Net> = (0..2000u32)
            .map(|i| Ipv4Net::new(Ipv4Addr::from(0xc633_0000 + i), 32).unwrap())
            .collect();
        let mut set = pod_cidr();
        set.extend(services.iter().copied());
        let h = Harness::with(speaker(64513), 64512, Some(set.clone())).await;
        let mut conn = h.accept().await;
        read(&mut conn).await;
        conn.write_all(&peer_open(4, 64512, 0, ROUTER, &four_octet(64512)))
            .await
            .unwrap();
        assert_eq!(read(&mut conn).await, keepalive());
        conn.write_all(&keepalive()).await.unwrap();
        // UPDATEs until End-of-RIB, each within 4,096 bytes, announcing every prefix once.
        let mut announced = Vec::new();
        let mut messages = 0;
        loop {
            let msg = read(&mut conn).await;
            assert!(msg.len() <= MAX_MESSAGE, "{}", msg.len());
            if msg == end_of_rib() {
                break;
            }
            messages += 1;
            announced.extend(decode_update(&msg).2);
        }
        assert!(messages >= 3, "{messages} UPDATEs");
        assert_eq!(announced.len(), set.len());
        assert_eq!(announced.into_iter().collect::<BTreeSet<_>>(), set);
        // All 2,000 withdrawn.
        h.prefixes.send_replace(Some(pod_cidr()));
        let mut withdrawn = Vec::new();
        while withdrawn.len() < services.len() {
            let msg = read(&mut conn).await;
            assert!(msg.len() <= MAX_MESSAGE, "{}", msg.len());
            let (gone, attrs, nlri) = decode_update(&msg);
            assert!(attrs.is_empty() && nlri.is_empty());
            withdrawn.extend(gone);
        }
        assert_eq!(withdrawn.len(), services.len());
        assert_eq!(withdrawn.into_iter().collect::<BTreeSet<_>>(), services);
        assert_eq!(h.session().announced, vec![net("10.244.1.0/24")]);
    }

    #[tokio::test]
    async fn the_first_announcement_waits_for_the_set() {
        // No set yet: the agent does not connect.
        let h = Harness::with(speaker(64513), 64512, None).await;
        let early = tokio::time::timeout(Duration::from_millis(400), h.listener.accept()).await;
        assert!(early.is_err(), "connected before the set was known");
        assert_eq!(h.session().state, BgpState::Idle);
        let mut set = pod_cidr();
        set.insert(net("198.51.100.80/32"));
        h.prefixes.send_replace(Some(set));
        let theirs = peer_open(4, 64512, 0, ROUTER, &four_octet(64512));
        let (_conn, _, update) = establish(&h, &theirs).await;
        assert_eq!(
            decode_update(&update).2,
            vec![net("10.244.1.0/24"), net("198.51.100.80/32")]
        );
    }

    #[tokio::test]
    async fn announcements_wait_for_the_services_at_most_the_wait() {
        let pod = net("10.244.1.0/24");
        let known: Arc<Mutex<Option<BTreeSet<Ipv4Addr>>>> = Arc::default();
        let (sender, mut prefixes) = watch::channel(None);
        let changed = Arc::new(Notify::new());
        let source = Arc::clone(&known);
        let task = tokio::spawn(announce(
            sender,
            pod,
            Duration::from_millis(1500),
            Duration::from_secs(60),
            Arc::clone(&changed),
            move || source.lock().unwrap().clone(),
        ));
        // Nothing while the Services are not known and the wait lasts.
        let started = Instant::now();
        prefixes.changed().await.unwrap();
        let waited = started.elapsed();
        assert!(waited >= Duration::from_millis(1400), "{waited:?}");
        assert_eq!(*prefixes.borrow_and_update(), Some(BTreeSet::from([pod])));
        // Then the Service addresses join once they are known.
        *known.lock().unwrap() = Some(BTreeSet::from([Ipv4Addr::new(198, 51, 100, 80)]));
        tokio::time::timeout(Duration::from_secs(2), prefixes.changed())
            .await
            .unwrap()
            .unwrap();
        assert_eq!(
            *prefixes.borrow_and_update(),
            Some(BTreeSet::from([pod, net("198.51.100.80/32")]))
        );
        // And follow changes after a notification.
        *known.lock().unwrap() = Some(BTreeSet::new());
        changed.notify_one();
        tokio::time::timeout(Duration::from_secs(1), prefixes.changed())
            .await
            .unwrap()
            .unwrap();
        assert_eq!(*prefixes.borrow_and_update(), Some(BTreeSet::from([pod])));
        task.abort();

        // Known at once: published without waiting.
        let (sender, mut prefixes) = watch::channel(None);
        let task = tokio::spawn(announce(
            sender,
            pod,
            Duration::from_secs(30),
            Duration::from_secs(60),
            Arc::new(Notify::new()),
            || Some(BTreeSet::from([Ipv4Addr::new(198, 51, 100, 81)])),
        ));
        tokio::time::timeout(Duration::from_secs(2), prefixes.changed())
            .await
            .unwrap()
            .unwrap();
        assert_eq!(
            *prefixes.borrow(),
            Some(BTreeSet::from([pod, net("198.51.100.81/32")]))
        );
        task.abort();
    }

    /// The agent's connection to `l` within `wait` milliseconds, if it comes.
    async fn accept(l: &TcpListener, wait: u64) -> Option<TcpStream> {
        tokio::time::timeout(Duration::from_millis(wait), l.accept())
            .await
            .ok()
            .map(|r| r.unwrap().0)
    }

    #[tokio::test]
    async fn peers_follow_the_nodes_labels() {
        let (any, any_addr) = listen().await;
        let (rack_a, a_addr) = listen().await;
        let (rack_b, b_addr) = listen().await;
        let (_prefixes, receiver) = watch::channel(Some(pod_cidr()));
        let up: Family<PeerLabels, Gauge> = Family::default();
        let mut peers = Peers::new(
            speaker(64513),
            vec![
                bgp_peer(any_addr, 64512, &[]),
                bgp_peer(a_addr, 64512, &[("rack", "a")]),
                bgp_peer(b_addr, 64512, &[("rack", "b")]),
            ],
            receiver,
            up.clone(),
        );
        let sessions = peers.sessions();
        let rows = || -> Vec<(SocketAddrV4, BgpState)> {
            let mut rows: Vec<_> = sessions
                .lock()
                .unwrap()
                .values()
                .map(|s| (s.peer, s.state))
                .collect();
            rows.sort_by_key(|(peer, _)| *peer);
            rows
        };
        let labels = |value: Option<&str>| -> BTreeMap<String, String> {
            value.map_or_else(BTreeMap::new, |v| {
                BTreeMap::from([("rack".to_string(), v.to_string())])
            })
        };
        let established = |peers: &[SocketAddrV4]| {
            let mut rows: Vec<_> = peers.iter().map(|p| (*p, BgpState::Established)).collect();
            rows.sort_by_key(|(peer, _)| *peer);
            rows
        };
        let theirs = peer_open(4, 64512, 0, ROUTER, &four_octet(64512));
        let series = |addr: SocketAddrV4| {
            up.get(&PeerLabels {
                peer: addr.to_string(),
            })
            .is_some()
        };

        // No labels: only the peer without a selector.
        peers.choose(&labels(None));
        let mut any_conn = accept(&any, 2000).await.expect("the agent connects to any");
        handshake(&mut any_conn, &theirs).await;
        assert!(accept(&rack_a, 300).await.is_none());
        assert!(accept(&rack_b, 100).await.is_none());
        assert_eq!(rows().len(), 1);
        assert!(series(any_addr) && !series(a_addr));

        // rack=a: the second peer too.
        peers.choose(&labels(Some("a")));
        let mut a_conn = accept(&rack_a, 2000)
            .await
            .expect("the agent connects to rack a");
        handshake(&mut a_conn, &theirs).await;
        assert_eq!(rows(), established(&[any_addr, a_addr]));
        assert!(series(a_addr));

        // rack=b: the second peer gets a cease and its row and series go; the third connects.
        peers.choose(&labels(Some("b")));
        assert_eq!(rows().len(), 2);
        assert!(rows().iter().all(|(peer, _)| *peer != a_addr));
        assert!(!series(a_addr) && series(b_addr));
        let cease = tokio::time::timeout(Duration::from_secs(2), read(&mut a_conn))
            .await
            .unwrap();
        assert_eq!(cease, notification(&Notification::new(6, 3)));
        let mut rest = [0; 1];
        assert_eq!(a_conn.read(&mut rest).await.unwrap(), 0, "not closed");
        let b_conn = accept(&rack_b, 2000)
            .await
            .expect("the agent connects to rack b");

        // rack=a again at once: the third ends before it was established, the second gets a
        // new row that the ended session cannot change.
        peers.choose(&labels(Some("a")));
        let mut rest = [0; 1];
        let mut b_conn = b_conn;
        let closed = tokio::time::timeout(Duration::from_secs(2), b_conn.read(&mut rest)).await;
        assert!(matches!(closed, Ok(Ok(0))), "{closed:?}");
        let mut a_again = accept(&rack_a, 2000)
            .await
            .expect("the agent connects to rack a again");
        handshake(&mut a_again, &theirs).await;
        tokio::time::sleep(Duration::from_millis(200)).await;
        assert_eq!(rows(), established(&[any_addr, a_addr]));
        assert!(series(a_addr) && !series(b_addr));
        assert!(
            sessions
                .lock()
                .unwrap()
                .values()
                .all(|s| s.last_error.is_none())
        );
    }

    #[test]
    fn messages_are_framed_and_checked() {
        let mut buf = BytesMut::new();
        assert_eq!(frame(&mut buf), Ok(None));
        let ka = keepalive();
        buf.extend_from_slice(&ka[..10]);
        assert_eq!(frame(&mut buf), Ok(None));
        buf.extend_from_slice(&ka[10..]);
        buf.extend_from_slice(&notification(&Notification::new(6, 4)));
        assert_eq!(frame(&mut buf), Ok(Some(Message::Keepalive)));
        assert_eq!(
            frame(&mut buf),
            Ok(Some(Message::Notification(Notification::new(6, 4))))
        );
        assert!(buf.is_empty());
        let mut bad = BytesMut::from(&[0u8; 19][..]);
        assert_eq!(frame(&mut bad), Err(Notification::new(1, 1)));
        let mut long = BytesMut::from(&header(4097, UPDATE)[..]);
        assert_eq!(
            frame(&mut long),
            Err(Notification::with(1, 2, &[0x10, 0x01]))
        );
        let mut keepalive_with_body = BytesMut::from(&header(20, KEEPALIVE)[..]);
        assert_eq!(
            frame(&mut keepalive_with_body),
            Err(Notification::with(1, 2, &[0, 20]))
        );
        // An OPEN with graceful restart and an unknown capability.
        let mut params = vec![PARAM_CAPABILITIES, 12, CAP_FOUR_OCTET_AS, 4, 0, 0, 0xfc, 0];
        params.extend_from_slice(&[CAP_GRACEFUL_RESTART, 2, 0, 120, 99, 0]);
        let mut buf = BytesMut::from(&peer_open(4, 64512, 9, ROUTER, &params)[..]);
        assert_eq!(
            frame(&mut buf),
            Ok(Some(Message::Open(Open {
                asn: 64512,
                hold_time: 9,
                router_id: ROUTER,
                four_octet: true,
                graceful_restart: true,
            })))
        );
        // A capability that runs past its parameter.
        let mut buf = BytesMut::from(&peer_open(4, 64512, 9, ROUTER, &[2, 2, 65, 4])[..]);
        assert_eq!(frame(&mut buf), Err(Notification::new(2, 0)));
        assert_eq!(
            Notification::new(4, 0).to_string(),
            "4/0 hold timer expired"
        );
        assert_eq!(Notification::new(9, 9).to_string(), "9/9 unknown error");
    }
}
