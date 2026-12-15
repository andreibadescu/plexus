// SPDX-License-Identifier: MIT OR GPL-2.0
/*
 * The plexus datapath. Two traffic-control programs run on the host side of every pod's veth:
 * from_pod on its ingress hook (packets the pod sends) and to_pod on its egress hook (packets
 * the pod receives). Each parses a packet once, then:
 *
 * - enforces NetworkPolicy (ENFORCE): the pod's egress rules on packets it sends, its ingress
 *   rules on packets it receives, with connection tracking so that replies pass. Peers are
 *   judged by identity: the agent maps every pod address to the identity of its label set
 *   (IDENTITIES), every address-block prefix to one (CIDRS), and writes the allowed
 *   identity, protocol and port blocks per pod interface and direction (POLICY);
 * - observes flows (OBSERVE): a table of flows and an event in a ring buffer for a flow's
 *   first packet in a direction, for the first packet after IDLE_NS of silence, and for each
 *   TCP SYN, FIN or RST the flow has not reported yet, with the verdict.
 *
 * Packets are never changed; only the policy drops them. The programs read untagged
 * Ethernet frames carrying IPv4 and pass everything else: plexus routes only IPv4 and never
 * tags pod traffic. A TCP segment whose header is shorter than 20 bytes is not observed. A
 * TCP, UDP, SCTP or ICMP packet whose header does not fit within the IPv4 packet is not
 * observed either, and with ENFORCE it is dropped.
 *
 * struct flow_event is decoded field by field in crates/plexus-agent/src/flows.rs, and the
 * policy maps are written by crates/plexus-agent/src/datapath.rs. Change them together.
 */
#include <linux/bpf.h>
#include <linux/if_ether.h>
#include <linux/in.h>
#include <linux/ip.h>
#include <bpf/bpf_endian.h>
#include <bpf/bpf_helpers.h>

char LICENSE[] SEC("license") = "Dual MIT/GPL";

/* Set by the agent when it loads the programs; the verifier removes the code that is off. */
const volatile __u8 OBSERVE = 0;
const volatile __u8 ENFORCE = 0;

#define FROM_POD 0
#define TO_POD 1

#define KIND_NEW 1
#define KIND_TCP 2

#define VERDICT_FORWARDED 0
#define VERDICT_DROPPED 1

#define TCP_FIN 0x01
#define TCP_SYN 0x02
#define TCP_RST 0x04
#define TCP_ACK 0x10

#define ICMP_DEST_UNREACH 3
#define ICMP_TIME_EXCEEDED 11
#define ICMP_PARAMETERPROB 12

#define IPPROTO_SCTP_ 132

#define IP_OFFSET_MASK 0x1fff

/* The shortest header of each transport protocol the programs read. */
#define TCP_HEADER 20
#define UDP_HEADER 8
#define SCTP_HEADER 12
#define ICMP_HEADER 8

#define IDLE_NS (30ULL * 1000000000ULL)
#define CT_TCP_NS (6ULL * 3600 * 1000000000ULL)
#define CT_OTHER_NS (120ULL * 1000000000ULL)

/* Identities with a fixed meaning; the agent numbers the others. */
#define IDENTITY_ANY 0
#define IDENTITY_HOST 1

/* ENDPOINTS flags. */
#define ISOLATED_EGRESS 1
#define ISOLATED_INGRESS 2

/* Bits of a POLICY key after its prefix length: interface, identity, direction, protocol. */
#define POLICY_FULL_PREFIX 96

struct packet {
	__u32 ifindex;
	__be32 saddr;
	__be32 daddr;
	__u16 sport;
	__u16 dport;
	/* Offsets from the start of the frame: the transport header, and the IPv4 packet's end. */
	__u32 l4;
	__u32 end;
	__u8 protocol;
	__u8 tcp_flags;
	__u8 icmp_type;
	__u8 icmp_code;
	__u8 observable;
	/* The transport header does not fit within the IPv4 packet. */
	__u8 cut;
	__u8 pad[2];
};

/* A pod interface: its pod's address (0 if unknown) and whether the pod is isolated. */
struct endpoint {
	__be32 addr;
	__u32 flags;
};

struct cidr_key {
	__u32 prefixlen;
	__be32 addr;
};

/* Allowed peers. The port is in network order so a prefix covers a block of ports. */
struct policy_key {
	__u32 prefixlen;
	__u32 ifindex;
	__u32 identity;
	__u8 direction;
	__u8 protocol;
	__be16 port;
};

/* A packet allowed at a pod interface, as it crossed the interface. */
struct ct_key {
	__u32 ifindex;
	__be32 saddr;
	__be32 daddr;
	__u16 sport;
	__u16 dport;
	__u8 protocol;
	__u8 pad[3];
};

struct ct_entry {
	__u64 last_seen;
};

struct flow_key {
	__u32 ifindex;
	__be32 saddr;
	__be32 daddr;
	__u16 sport;
	__u16 dport;
	__u8 protocol;
	__u8 direction;
	__u8 verdict;
	__u8 pad;
};

struct flow_state {
	__u64 last_seen;
	__u64 packets;
	__u64 bytes;
	__u8 flags_seen;
	__u8 pad[7];
};

struct flow_event {
	__u32 ifindex;
	__be32 saddr;
	__be32 daddr;
	__u16 sport;
	__u16 dport;
	__u64 packets;
	__u64 bytes;
	__u8 protocol;
	__u8 direction;
	__u8 kind;
	__u8 tcp_flags;
	__u8 icmp_type;
	__u8 icmp_code;
	__u8 verdict;
	__u8 pad;
};

_Static_assert(sizeof(struct flow_event) == 40, "flows.rs decodes 40-byte events");
_Static_assert(sizeof(struct endpoint) == 8, "datapath.rs writes 8-byte endpoints");
_Static_assert(sizeof(struct policy_key) == 16, "datapath.rs writes 16-byte policy keys");
_Static_assert(sizeof(struct ct_key) == 20, "datapath.rs reads 20-byte conntrack keys");

/* The policy maps; the agent pins them so they outlive it. */
struct {
	__uint(type, BPF_MAP_TYPE_HASH);
	__uint(max_entries, 1024);
	__type(key, __u32);
	__type(value, struct endpoint);
} ENDPOINTS SEC(".maps");

struct {
	__uint(type, BPF_MAP_TYPE_HASH);
	__uint(max_entries, 65536);
	__type(key, __be32);
	__type(value, __u32);
} IDENTITIES SEC(".maps");

struct {
	__uint(type, BPF_MAP_TYPE_LPM_TRIE);
	__uint(max_entries, 4096);
	__uint(map_flags, BPF_F_NO_PREALLOC);
	__type(key, struct cidr_key);
	__type(value, __u32);
} CIDRS SEC(".maps");

struct {
	__uint(type, BPF_MAP_TYPE_LPM_TRIE);
	__uint(max_entries, 65536);
	__uint(map_flags, BPF_F_NO_PREALLOC);
	__type(key, struct policy_key);
	__type(value, __u8);
} POLICY SEC(".maps");

struct {
	__uint(type, BPF_MAP_TYPE_LRU_HASH);
	__uint(max_entries, 65536);
	__type(key, struct ct_key);
	__type(value, struct ct_entry);
} CONNTRACK SEC(".maps");

/* Packets the policy dropped, by direction (FROM_POD, TO_POD). */
struct {
	__uint(type, BPF_MAP_TYPE_PERCPU_ARRAY);
	__uint(max_entries, 2);
	__type(key, __u32);
	__type(value, __u64);
} DROPS SEC(".maps");

struct {
	__uint(type, BPF_MAP_TYPE_LRU_HASH);
	__uint(max_entries, 16384);
	__type(key, struct flow_key);
	__type(value, struct flow_state);
} FLOWS SEC(".maps");

struct {
	__uint(type, BPF_MAP_TYPE_RINGBUF);
	__uint(max_entries, 256 * 1024);
} EVENTS SEC(".maps");

/* Events dropped because the ring buffer was full. */
struct {
	__uint(type, BPF_MAP_TYPE_PERCPU_ARRAY);
	__uint(max_entries, 1);
	__type(key, __u32);
	__type(value, __u64);
} LOST SEC(".maps");

/*
 * Reads the packet's IPv4 and transport headers. Returns 0 for a packet to pass untouched:
 * not IPv4, tagged, malformed, or a later fragment, which carries no ports and is useless
 * without its first fragment. Marks a TCP, UDP, SCTP or ICMP packet cut when its header does
 * not fit within the IPv4 packet, a first fragment too short for it included: its ports
 * cannot be read, and receivers discard it.
 */
static __always_inline int parse(struct __sk_buff *skb, struct packet *p)
{
	void *data = (void *)(long)skb->data;
	void *data_end = (void *)(long)skb->data_end;
	struct ethhdr *eth = data;
	__u8 header[14];

	if ((void *)(eth + 1) > data_end || eth->h_proto != bpf_htons(ETH_P_IP))
		return 0;
	struct iphdr *ip = (void *)(eth + 1);

	if ((void *)(ip + 1) > data_end || ip->ihl < 5)
		return 0;
	if (ip->frag_off & bpf_htons(IP_OFFSET_MASK))
		return 0;
	__builtin_memset(p, 0, sizeof(*p));
	__builtin_memset(header, 0, sizeof(header));
	p->ifindex = skb->ifindex;
	p->saddr = ip->saddr;
	p->daddr = ip->daddr;
	p->protocol = ip->protocol;
	p->observable = 1;
	/*
	 * The transport header follows the IP options, at a variable offset. Copying it with a
	 * helper keeps pointer arithmetic out of the program, which the kernel allows only with
	 * CAP_PERFMON. The helper reads the frame, which can run past the IPv4 packet (Ethernet
	 * padding, or bytes a pod appended), so the header must also end within the packet's
	 * total length. A GSO packet above 64 KiB (BIG TCP) has a total length of 0 and ends with
	 * the frame.
	 */
	__u32 total = bpf_ntohs(ip->tot_len);

	p->l4 = sizeof(*eth) + ip->ihl * 4;
	p->end = total ? sizeof(*eth) + total : skb->len;
	switch (p->protocol) {
	case IPPROTO_TCP:
		/* Ports, then the data offset in byte 12 and the flags in byte 13. */
		if (p->l4 + TCP_HEADER > p->end || bpf_skb_load_bytes(skb, p->l4, header, 14) < 0)
			goto cut;
		p->tcp_flags = header[13];
		/*
		 * A data offset below 5 words claims a header shorter than 20 bytes. Byte 13 may
		 * then not hold the flags, and the receiving kernel drops the segment. The policy
		 * still judges it by its ports; the observer skips it.
		 */
		if ((header[12] >> 4) < 5)
			p->observable = 0;
		break;
	case IPPROTO_UDP:
		if (p->l4 + UDP_HEADER > p->end || bpf_skb_load_bytes(skb, p->l4, header, 4) < 0)
			goto cut;
		break;
	case IPPROTO_SCTP_:
		if (p->l4 + SCTP_HEADER > p->end || bpf_skb_load_bytes(skb, p->l4, header, 4) < 0)
			goto cut;
		break;
	case IPPROTO_ICMP:
		if (p->l4 + ICMP_HEADER > p->end || bpf_skb_load_bytes(skb, p->l4, header, 2) < 0)
			goto cut;
		p->icmp_type = header[0];
		p->icmp_code = header[1];
		return 1;
	default:
		return 1;
	}
	/* TCP, UDP and SCTP start with the ports. */
	p->sport = (header[0] << 8) | header[1];
	p->dport = (header[2] << 8) | header[3];
	return 1;
cut:
	p->cut = 1;
	p->observable = 0;
	return 1;
}

/* Whether a fresh conntrack entry exists for the key; refreshes it. */
static __always_inline int ct_seen(const struct ct_key *key, __u64 now)
{
	struct ct_entry *entry = bpf_map_lookup_elem(&CONNTRACK, key);

	if (!entry)
		return 0;
	__u64 timeout = key->protocol == IPPROTO_TCP ? CT_TCP_NS : CT_OTHER_NS;

	if (now > entry->last_seen + timeout)
		return 0;
	entry->last_seen = now;
	return 1;
}

/* Whether the tuple, or its reverse, was allowed at this interface. */
static __always_inline int ct_known(__u32 ifindex, __be32 saddr, __be32 daddr, __u16 sport,
				    __u16 dport, __u8 protocol, __u64 now)
{
	struct ct_key key;

	__builtin_memset(&key, 0, sizeof(key));
	key.ifindex = ifindex;
	key.protocol = protocol;
	key.saddr = saddr;
	key.daddr = daddr;
	key.sport = sport;
	key.dport = dport;
	if (ct_seen(&key, now))
		return 1;
	key.saddr = daddr;
	key.daddr = saddr;
	key.sport = dport;
	key.dport = sport;
	return ct_seen(&key, now);
}

static __always_inline void ct_record(const struct packet *p, __u64 now)
{
	struct ct_key key;
	struct ct_entry entry = { .last_seen = now };

	__builtin_memset(&key, 0, sizeof(key));
	key.ifindex = p->ifindex;
	key.saddr = p->saddr;
	key.daddr = p->daddr;
	key.sport = p->sport;
	key.dport = p->dport;
	key.protocol = p->protocol;
	bpf_map_update_elem(&CONNTRACK, &key, &entry, BPF_ANY);
}

/*
 * Whether an ICMP error is about a connection allowed at this interface: it carries the IP
 * header and the first 8 bytes of the packet it reports.
 */
static __always_inline int ct_related(struct __sk_buff *skb, const struct packet *p, __u64 now)
{
	struct iphdr inner;
	__u8 ports[4];

	if (p->icmp_type != ICMP_DEST_UNREACH && p->icmp_type != ICMP_TIME_EXCEEDED &&
	    p->icmp_type != ICMP_PARAMETERPROB)
		return 0;
	/* Like the packet's own headers, the reported packet must lie within the IPv4 packet. */
	if (p->l4 + 8 + sizeof(inner) > p->end ||
	    bpf_skb_load_bytes(skb, p->l4 + 8, &inner, sizeof(inner)) < 0 || inner.ihl < 5)
		return 0;
	__u16 sport = 0, dport = 0;

	if (inner.protocol == IPPROTO_TCP || inner.protocol == IPPROTO_UDP ||
	    inner.protocol == IPPROTO_SCTP_) {
		__u32 at = p->l4 + 8 + inner.ihl * 4;

		/* The ports lie within the outer packet and within the reported packet's own length. */
		if (at + 4 > p->end || inner.ihl * 4 + 4 > bpf_ntohs(inner.tot_len) ||
		    bpf_skb_load_bytes(skb, at, ports, 4) < 0)
			return 0;
		sport = (ports[0] << 8) | ports[1];
		dport = (ports[2] << 8) | ports[3];
	}
	return ct_known(p->ifindex, inner.saddr, inner.daddr, sport, dport, inner.protocol, now);
}

static __always_inline int rule_allows(const struct packet *p, __u8 direction, __u32 identity)
{
	struct policy_key key;

	__builtin_memset(&key, 0, sizeof(key));
	key.prefixlen = POLICY_FULL_PREFIX;
	key.ifindex = p->ifindex;
	key.identity = identity;
	key.direction = direction;
	key.protocol = p->protocol;
	key.port = bpf_htons(p->dport);
	return bpf_map_lookup_elem(&POLICY, &key) != NULL;
}

/* Whether the pod's rules allow the peer: by its pod or Service identity, its prefix, or any. */
static __always_inline int policy_allows(const struct packet *p, __u8 direction, __be32 peer,
					 __u32 identity)
{
	struct cidr_key prefix = { .prefixlen = 32, .addr = peer };

	if (identity != IDENTITY_ANY && rule_allows(p, direction, identity))
		return 1;
	__u32 *block = bpf_map_lookup_elem(&CIDRS, &prefix);

	if (block) {
		__u32 block_identity = *block;

		if (rule_allows(p, direction, block_identity))
			return 1;
	}
	return rule_allows(p, direction, IDENTITY_ANY);
}

/* Whether the packet may pass. Records allowed new connections. */
static __always_inline int decide(struct __sk_buff *skb, const struct packet *p, __u8 direction,
				  __u64 now)
{
	struct endpoint *endpoint = bpf_map_lookup_elem(&ENDPOINTS, &p->ifindex);

	/* The agent writes the entry before it attaches: without one, fail closed. */
	if (!endpoint)
		return 0;
	__be32 own = endpoint->addr;
	__u32 flags = endpoint->flags;

	/* A pod sends only with its own address, so nobody can borrow another's identity. */
	if (direction == FROM_POD && own && p->saddr != own)
		return 0;
	if (ct_known(p->ifindex, p->saddr, p->daddr, p->sport, p->dport, p->protocol, now))
		return 1;
	if (p->protocol == IPPROTO_ICMP && ct_related(skb, p, now))
		return 1;
	__be32 peer = direction == FROM_POD ? p->daddr : p->saddr;
	__u32 isolated = flags & (direction == FROM_POD ? ISOLATED_EGRESS : ISOLATED_INGRESS);
	__u32 identity = IDENTITY_ANY;
	__u32 *known = bpf_map_lookup_elem(&IDENTITIES, &peer);

	if (known)
		identity = *known;
	/* Traffic between a pod and its own node is always allowed. */
	if (identity == IDENTITY_HOST || !isolated || policy_allows(p, direction, peer, identity)) {
		ct_record(p, now);
		return 1;
	}
	return 0;
}

static __always_inline void count_drop(__u8 direction)
{
	__u32 index = direction;
	__u64 *drops = bpf_map_lookup_elem(&DROPS, &index);

	if (drops)
		*drops += 1;
}

static __always_inline void emit(const struct flow_key *key, __u64 packets, __u64 bytes,
				 __u8 kind, const struct packet *p)
{
	struct flow_event *event = bpf_ringbuf_reserve(&EVENTS, sizeof(*event), 0);

	if (!event) {
		__u32 zero = 0;
		__u64 *lost = bpf_map_lookup_elem(&LOST, &zero);

		if (lost)
			*lost += 1;
		return;
	}
	event->ifindex = key->ifindex;
	event->saddr = key->saddr;
	event->daddr = key->daddr;
	event->sport = key->sport;
	event->dport = key->dport;
	event->packets = packets;
	event->bytes = bytes;
	event->protocol = key->protocol;
	event->direction = key->direction;
	event->kind = kind;
	event->tcp_flags = p->tcp_flags;
	event->icmp_type = p->icmp_type;
	event->icmp_code = p->icmp_code;
	event->verdict = key->verdict;
	event->pad = 0;
	bpf_ringbuf_submit(event, 0);
}

/* Records a flow's first packet and reports it. */
static __always_inline void start(const struct flow_key *key, __u64 now, __u32 len,
				  __u8 reportable, const struct packet *p)
{
	struct flow_state fresh = {
		.last_seen = now,
		.packets = 1,
		.bytes = len,
		.flags_seen = reportable,
	};

	bpf_map_update_elem(&FLOWS, key, &fresh, BPF_ANY);
	emit(key, 1, len, KIND_NEW, p);
}

static __always_inline void observe(struct __sk_buff *skb, const struct packet *p,
				    __u8 direction, __u8 verdict, __u64 now)
{
	struct flow_key key;

	__builtin_memset(&key, 0, sizeof(key));
	key.ifindex = p->ifindex;
	key.saddr = p->saddr;
	key.daddr = p->daddr;
	key.sport = p->sport;
	key.dport = p->dport;
	key.protocol = p->protocol;
	key.direction = direction;
	key.verdict = verdict;

	__u8 reportable = p->tcp_flags & (TCP_SYN | TCP_FIN | TCP_RST);
	struct flow_state *state = bpf_map_lookup_elem(&FLOWS, &key);

	/*
	 * Each test on state stays on its own path: without CAP_PERFMON the verifier also checks
	 * mispredicted branches, and a merged path that tests state again fails that check.
	 */
	if (!state) {
		start(&key, now, skb->len, reportable, p);
		return;
	}
	/* Silent too long, or a SYN after FIN or RST: a new connection on a reused port. */
	if (now > state->last_seen + IDLE_NS ||
	    ((reportable & TCP_SYN) && !(p->tcp_flags & TCP_ACK) &&
	     (state->flags_seen & (TCP_FIN | TCP_RST)))) {
		start(&key, now, skb->len, reportable, p);
		return;
	}
	state->last_seen = now;
	__sync_fetch_and_add(&state->packets, 1);
	__sync_fetch_and_add(&state->bytes, skb->len);
	if (reportable & ~state->flags_seen) {
		state->flags_seen |= reportable;
		emit(&key, state->packets, state->bytes, KIND_TCP, p);
	}
}

static __always_inline int handle(struct __sk_buff *skb, __u8 direction)
{
	struct packet p;

	if (!parse(skb, &p))
		return TCX_NEXT;
	__u64 now = bpf_ktime_get_ns();
	__u8 verdict = VERDICT_FORWARDED;

	/* A cut packet has no ports to judge it by: with policy on it never passes. */
	if (ENFORCE && (p.cut || !decide(skb, &p, direction, now))) {
		verdict = VERDICT_DROPPED;
		count_drop(direction);
	}
	if (OBSERVE && p.observable)
		observe(skb, &p, direction, verdict, now);
	return verdict == VERDICT_DROPPED ? TCX_DROP : TCX_NEXT;
}

SEC("classifier/from_pod")
int from_pod(struct __sk_buff *skb)
{
	return handle(skb, FROM_POD);
}

SEC("classifier/to_pod")
int to_pod(struct __sk_buff *skb)
{
	return handle(skb, TO_POD);
}
