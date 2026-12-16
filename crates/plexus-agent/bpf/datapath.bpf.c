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
 * Ethernet frames carrying IPv4 or IPv6 and pass everything else: plexus never tags pod
 * traffic. IPv6 has maps of its own for what is keyed by address (ENDPOINTS6, IDENTITIES6,
 * CIDRS6, CONNTRACK6); POLICY is shared, since identities do not depend on the family. A TCP
 * segment whose header is shorter than 20 bytes is not observed. A TCP, UDP, SCTP, ICMP or
 * ICMPv6 packet whose header does not fit within the IP packet, and an IPv6 packet whose
 * transport header is not found within IP6_EXTENSIONS extension headers, are cut: not
 * observed, and with ENFORCE dropped. Neighbour discovery and multicast listener messages
 * addressed within the link, with the hop limits that keep them on it, pass untouched, as
 * ARP does: the node never forwards them. With ENFORCE, router advertisements and redirects
 * from a pod are dropped.
 *
 * struct flow_event is decoded field by field in crates/plexus-agent/src/flows.rs, and the
 * policy maps are written by crates/plexus-agent/src/datapath.rs. Change them together.
 */
#include <linux/bpf.h>
#include <linux/if_ether.h>
#include <linux/in.h>
#include <linux/ip.h>
#include <linux/ipv6.h>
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

#define ICMP6_DEST_UNREACH 1
#define ICMP6_PARAMPROB 4
#define ICMP6_MLD_QUERY 130
#define ICMP6_MLD_DONE 132
#define ICMP6_ROUTER_SOLICIT 133
#define ICMP6_ROUTER_ADVERT 134
#define ICMP6_NEIGHBOUR_SOLICIT 135
#define ICMP6_NEIGHBOUR_ADVERT 136
#define ICMP6_REDIRECT 137
#define ICMP6_MLD2_REPORT 143

/*
 * The hop limit neighbour discovery arrives with, which proves it was sent on the link, and
 * the one multicast listener messages are sent with, which keeps them on it.
 */
#define HOP_LIMIT_ND 255
#define HOP_LIMIT_MLD 1

#define IPPROTO_SCTP_ 132
#define IPPROTO_ICMPV6_ 58

/* IPv6 extension headers the programs step over. */
#define IP6_HOPOPTS 0
#define IP6_ROUTING 43
#define IP6_FRAGMENT 44
#define IP6_AH 51
#define IP6_DSTOPTS 60
#define IP6_EXTENSIONS 6

#define IP_OFFSET_MASK 0x1fff
#define IP6_OFFSET_MASK 0xfff8

#define FAMILY_IPV4 4
#define FAMILY_IPV6 6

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
	/* In network order. An IPv4 address takes the first word; the others are 0. */
	__u32 saddr[4];
	__u32 daddr[4];
	__u16 sport;
	__u16 dport;
	/* Offsets from the start of the frame: the transport header, and the IP packet's end. */
	__u32 l4;
	__u32 end;
	__u8 family;
	__u8 protocol;
	__u8 tcp_flags;
	__u8 icmp_type;
	__u8 icmp_code;
	__u8 observable;
	/* The transport header does not fit within the IP packet, or was not found. */
	__u8 cut;
	/* IPv6 only. */
	__u8 hop_limit;
};

/* A pod interface: its pod's IPv4 address (0 if unknown) and whether the pod is isolated. */
struct endpoint {
	__be32 addr;
	__u32 flags;
};

/* An IPv6 address in network order. */
struct addr6 {
	__u32 word[4];
};

struct cidr_key {
	__u32 prefixlen;
	__be32 addr;
};

struct cidr6_key {
	__u32 prefixlen;
	__u32 addr[4];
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

/* The same for IPv6. */
struct ct6_key {
	__u32 ifindex;
	__u32 saddr[4];
	__u32 daddr[4];
	__u16 sport;
	__u16 dport;
	__u8 protocol;
	__u8 pad[3];
};

struct ct_entry {
	__u64 last_seen;
};

/* Addresses as in struct packet. */
struct flow_key {
	__u32 ifindex;
	__u32 saddr[4];
	__u32 daddr[4];
	__u16 sport;
	__u16 dport;
	__u8 protocol;
	__u8 direction;
	__u8 verdict;
	__u8 family;
};

struct flow_state {
	__u64 last_seen;
	__u64 packets;
	__u64 bytes;
	__u8 flags_seen;
	__u8 pad[7];
};

/* Addresses as in struct packet. */
struct flow_event {
	__u32 ifindex;
	__u32 saddr[4];
	__u32 daddr[4];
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
	__u8 family;
};

_Static_assert(sizeof(struct flow_event) == 64, "flows.rs decodes 64-byte events");
_Static_assert(sizeof(struct endpoint) == 8, "datapath.rs writes 8-byte endpoints");
_Static_assert(sizeof(struct addr6) == 16, "datapath.rs writes 16-byte IPv6 addresses");
_Static_assert(sizeof(struct cidr6_key) == 20, "datapath.rs writes 20-byte IPv6 prefixes");
_Static_assert(sizeof(struct policy_key) == 16, "datapath.rs writes 16-byte policy keys");
_Static_assert(sizeof(struct ct_key) == 20, "the pinned IPv4 connection table has 20-byte keys");
_Static_assert(sizeof(struct ct6_key) == 44, "the pinned IPv6 connection table has 44-byte keys");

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

/* The IPv6 policy maps, pinned next to the IPv4 ones, whose layout they leave unchanged. */
struct {
	__uint(type, BPF_MAP_TYPE_HASH);
	__uint(max_entries, 1024);
	__type(key, __u32);
	__type(value, struct addr6);
} ENDPOINTS6 SEC(".maps");

struct {
	__uint(type, BPF_MAP_TYPE_HASH);
	__uint(max_entries, 65536);
	__type(key, struct addr6);
	__type(value, __u32);
} IDENTITIES6 SEC(".maps");

struct {
	__uint(type, BPF_MAP_TYPE_LPM_TRIE);
	__uint(max_entries, 4096);
	__uint(map_flags, BPF_F_NO_PREALLOC);
	__type(key, struct cidr6_key);
	__type(value, __u32);
} CIDRS6 SEC(".maps");

struct {
	__uint(type, BPF_MAP_TYPE_LRU_HASH);
	__uint(max_entries, 65536);
	__type(key, struct ct6_key);
	__type(value, struct ct_entry);
} CONNTRACK6 SEC(".maps");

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
 * Whether an ICMPv6 message is neighbour discovery with the hop limit 255, or a multicast
 * listener message with the hop limit 1. Router advertisements and redirects are not: only
 * routers send them, and a pod is never one.
 */
static __always_inline int link_message(__u8 type, __u8 hop_limit)
{
	if (type == ICMP6_ROUTER_SOLICIT || type == ICMP6_NEIGHBOUR_SOLICIT ||
	    type == ICMP6_NEIGHBOUR_ADVERT)
		return hop_limit == HOP_LIMIT_ND;
	if ((type >= ICMP6_MLD_QUERY && type <= ICMP6_MLD_DONE) || type == ICMP6_MLD2_REPORT)
		return hop_limit == HOP_LIMIT_MLD;
	return 0;
}

/* A router advertisement or a redirect, which only routers send. */
static __always_inline int router_message(const struct packet *p)
{
	return p->family == FAMILY_IPV6 && p->protocol == IPPROTO_ICMPV6_ &&
	       (p->icmp_type == ICMP6_ROUTER_ADVERT || p->icmp_type == ICMP6_REDIRECT);
}

/*
 * Reads the transport header at p->l4. Returns 0 for a packet to pass untouched: neighbour
 * discovery and multicast listener messages addressed within the link, with their hop
 * limits (link_message). Marks a TCP, UDP, SCTP, ICMP or ICMPv6 packet cut when its header
 * does not fit within the IP packet, a first fragment too short for it included: its ports
 * cannot be read, and receivers discard it.
 */
static __always_inline int transport(struct __sk_buff *skb, struct packet *p)
{
	__u8 header[14];

	__builtin_memset(header, 0, sizeof(header));
	/*
	 * The transport header follows the IP options or extension headers, at a variable
	 * offset. Copying it with a helper keeps pointer arithmetic out of the program, which
	 * the kernel allows only with CAP_PERFMON. The helper reads the frame, which can run
	 * past the IP packet (Ethernet padding, or bytes a pod appended), so the header must
	 * also end within the packet's length.
	 */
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
	case IPPROTO_ICMPV6_:
		/* ICMP in IPv6, or ICMPv6 in IPv4, is just another protocol. */
		if ((p->protocol == IPPROTO_ICMP) != (p->family == FAMILY_IPV4))
			return 1;
		if (p->l4 + ICMP_HEADER > p->end || bpf_skb_load_bytes(skb, p->l4, header, 2) < 0)
			goto cut;
		p->icmp_type = header[0];
		p->icmp_code = header[1];
		if (p->protocol == IPPROTO_ICMPV6_ && link_message(header[0], p->hop_limit)) {
			/* To a link-local address or a link-local multicast group. */
			__u32 first = bpf_ntohl(p->daddr[0]);

			if ((first & 0xffc00000) == 0xfe800000 || (first & 0xffff0000) == 0xff020000)
				return 0;
		}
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

/*
 * Reads an IPv4 packet's header, then its transport header. Returns 0 for a packet to pass
 * untouched: malformed, or a later fragment, which carries no ports and is useless without
 * its first fragment. A GSO packet above 64 KiB (BIG TCP) has a total length of 0 and ends
 * with the frame.
 */
static __always_inline int parse4(struct __sk_buff *skb, struct packet *p, struct iphdr *ip,
				  void *data_end)
{
	if ((void *)(ip + 1) > data_end || ip->ihl < 5)
		return 0;
	if (ip->frag_off & bpf_htons(IP_OFFSET_MASK))
		return 0;
	p->ifindex = skb->ifindex;
	p->family = FAMILY_IPV4;
	p->saddr[0] = ip->saddr;
	p->daddr[0] = ip->daddr;
	p->protocol = ip->protocol;
	p->observable = 1;

	__u32 total = bpf_ntohs(ip->tot_len);

	p->l4 = sizeof(struct ethhdr) + ip->ihl * 4;
	p->end = total ? sizeof(struct ethhdr) + total : skb->len;
	return transport(skb, p);
}

static __always_inline int ip6_extension(__u8 next)
{
	return next == IP6_HOPOPTS || next == IP6_ROUTING || next == IP6_FRAGMENT ||
	       next == IP6_AH || next == IP6_DSTOPTS;
}

/*
 * Reads an IPv6 packet's header and steps over up to IP6_EXTENSIONS extension headers, each
 * within the payload length (0 for a GSO packet above 64 KiB, which ends with the frame),
 * then reads its transport header. Returns 0 for a packet to pass untouched: malformed, or a
 * later fragment. A packet whose transport header is not found by then is cut.
 */
static __always_inline int parse6(struct __sk_buff *skb, struct packet *p, struct ipv6hdr *ip6,
				  void *data_end)
{
	__u8 ext[4];

	if ((void *)(ip6 + 1) > data_end || ip6->version != 6)
		return 0;
	__builtin_memset(ext, 0, sizeof(ext));
	p->ifindex = skb->ifindex;
	p->family = FAMILY_IPV6;
	__builtin_memcpy(p->saddr, &ip6->saddr, sizeof(p->saddr));
	__builtin_memcpy(p->daddr, &ip6->daddr, sizeof(p->daddr));
	p->hop_limit = ip6->hop_limit;
	p->observable = 1;

	__u32 payload = bpf_ntohs(ip6->payload_len);
	__u8 next = ip6->nexthdr;

	p->l4 = sizeof(struct ethhdr) + sizeof(*ip6);
	p->end = payload ? p->l4 + payload : skb->len;
#pragma unroll
	for (int i = 0; i < IP6_EXTENSIONS; i++) {
		if (!ip6_extension(next))
			break;
		/* Each starts with the next header and its length; a fragment header is 8 bytes. */
		if (p->l4 + 8 > p->end || bpf_skb_load_bytes(skb, p->l4, ext, 4) < 0)
			goto cut;
		if (next == IP6_FRAGMENT) {
			if (((ext[2] << 8) | ext[3]) & IP6_OFFSET_MASK)
				return 0;
			p->l4 += 8;
		} else if (next == IP6_AH) {
			p->l4 += (ext[1] + 2) * 4;
		} else {
			p->l4 += (ext[1] + 1) * 8;
		}
		next = ext[0];
	}
	p->protocol = next;
	if (ip6_extension(next))
		goto cut;
	return transport(skb, p);
cut:
	p->protocol = next;
	p->cut = 1;
	p->observable = 0;
	return 1;
}

/* Reads the packet's headers. Returns 0 for a packet to pass untouched: not IP, or tagged. */
static __always_inline int parse(struct __sk_buff *skb, struct packet *p)
{
	void *data = (void *)(long)skb->data;
	void *data_end = (void *)(long)skb->data_end;
	struct ethhdr *eth = data;

	if ((void *)(eth + 1) > data_end)
		return 0;
	if (eth->h_proto == bpf_htons(ETH_P_IP))
		return parse4(skb, p, (void *)(eth + 1), data_end);
	if (eth->h_proto == bpf_htons(ETH_P_IPV6))
		return parse6(skb, p, (void *)(eth + 1), data_end);
	return 0;
}

/* Whether a conntrack entry is fresh; refreshes it. */
static __always_inline int ct_fresh(struct ct_entry *entry, __u8 protocol, __u64 now)
{
	if (!entry)
		return 0;
	__u64 timeout = protocol == IPPROTO_TCP ? CT_TCP_NS : CT_OTHER_NS;

	if (now > entry->last_seen + timeout)
		return 0;
	entry->last_seen = now;
	return 1;
}

/* Whether the tuple, or its reverse, was allowed at this interface. */
static __always_inline int ct_known(__u32 ifindex, __u8 family, const __u32 *saddr,
				    const __u32 *daddr, __u16 sport, __u16 dport, __u8 protocol,
				    __u64 now)
{
	if (family == FAMILY_IPV4) {
		struct ct_key key;

		__builtin_memset(&key, 0, sizeof(key));
		key.ifindex = ifindex;
		key.protocol = protocol;
		key.saddr = saddr[0];
		key.daddr = daddr[0];
		key.sport = sport;
		key.dport = dport;
		if (ct_fresh(bpf_map_lookup_elem(&CONNTRACK, &key), protocol, now))
			return 1;
		key.saddr = daddr[0];
		key.daddr = saddr[0];
		key.sport = dport;
		key.dport = sport;
		return ct_fresh(bpf_map_lookup_elem(&CONNTRACK, &key), protocol, now);
	}
	struct ct6_key key6;

	__builtin_memset(&key6, 0, sizeof(key6));
	key6.ifindex = ifindex;
	key6.protocol = protocol;
	__builtin_memcpy(key6.saddr, saddr, sizeof(key6.saddr));
	__builtin_memcpy(key6.daddr, daddr, sizeof(key6.daddr));
	key6.sport = sport;
	key6.dport = dport;
	if (ct_fresh(bpf_map_lookup_elem(&CONNTRACK6, &key6), protocol, now))
		return 1;
	__builtin_memcpy(key6.saddr, daddr, sizeof(key6.saddr));
	__builtin_memcpy(key6.daddr, saddr, sizeof(key6.daddr));
	key6.sport = dport;
	key6.dport = sport;
	return ct_fresh(bpf_map_lookup_elem(&CONNTRACK6, &key6), protocol, now);
}

static __always_inline void ct_record(const struct packet *p, __u64 now)
{
	struct ct_entry entry = { .last_seen = now };

	if (p->family == FAMILY_IPV4) {
		struct ct_key key;

		__builtin_memset(&key, 0, sizeof(key));
		key.ifindex = p->ifindex;
		key.saddr = p->saddr[0];
		key.daddr = p->daddr[0];
		key.sport = p->sport;
		key.dport = p->dport;
		key.protocol = p->protocol;
		bpf_map_update_elem(&CONNTRACK, &key, &entry, BPF_ANY);
		return;
	}
	struct ct6_key key6;

	__builtin_memset(&key6, 0, sizeof(key6));
	key6.ifindex = p->ifindex;
	__builtin_memcpy(key6.saddr, p->saddr, sizeof(key6.saddr));
	__builtin_memcpy(key6.daddr, p->daddr, sizeof(key6.daddr));
	key6.sport = p->sport;
	key6.dport = p->dport;
	key6.protocol = p->protocol;
	bpf_map_update_elem(&CONNTRACK6, &key6, &entry, BPF_ANY);
}

/*
 * Whether an ICMP error is about a connection allowed at this interface: it carries the IP
 * header and the first 8 bytes of the packet it reports. Only that packet's source gets an
 * error about it, so an error addressed elsewhere, which would let a pod reach a peer its
 * policies refuse by quoting a connection they allow, is judged as a new packet, and so is
 * one quoting a header of another IP version.
 */
static __always_inline int ct_related4(struct __sk_buff *skb, const struct packet *p, __u64 now)
{
	struct iphdr inner;
	__u8 ports[4];

	if (p->protocol != IPPROTO_ICMP ||
	    (p->icmp_type != ICMP_DEST_UNREACH && p->icmp_type != ICMP_TIME_EXCEEDED &&
	     p->icmp_type != ICMP_PARAMETERPROB))
		return 0;
	/* Like the packet's own headers, the reported packet must lie within the IPv4 packet. */
	if (p->l4 + 8 + sizeof(inner) > p->end ||
	    bpf_skb_load_bytes(skb, p->l4 + 8, &inner, sizeof(inner)) < 0 || inner.ihl < 5 ||
	    inner.version != 4 || inner.saddr != p->daddr[0])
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
	__u32 saddr[4] = { inner.saddr, 0, 0, 0 };
	__u32 daddr[4] = { inner.daddr, 0, 0, 0 };

	return ct_known(p->ifindex, FAMILY_IPV4, saddr, daddr, sport, dport, inner.protocol, now);
}

/*
 * The same for ICMPv6 errors (destination unreachable, packet too big, time exceeded,
 * parameter problem), which carry as much of the reported packet as fits. The ports are read
 * right after its IPv6 header; a reported packet with extension headers before them matches
 * no connection.
 */
static __always_inline int ct_related6(struct __sk_buff *skb, const struct packet *p, __u64 now)
{
	struct ipv6hdr inner;
	__u8 ports[4];

	if (p->protocol != IPPROTO_ICMPV6_ || p->icmp_type < ICMP6_DEST_UNREACH ||
	    p->icmp_type > ICMP6_PARAMPROB)
		return 0;
	if (p->l4 + 8 + sizeof(inner) > p->end ||
	    bpf_skb_load_bytes(skb, p->l4 + 8, &inner, sizeof(inner)) < 0 || inner.version != 6)
		return 0;
	if (inner.saddr.in6_u.u6_addr32[0] != p->daddr[0] ||
	    inner.saddr.in6_u.u6_addr32[1] != p->daddr[1] ||
	    inner.saddr.in6_u.u6_addr32[2] != p->daddr[2] ||
	    inner.saddr.in6_u.u6_addr32[3] != p->daddr[3])
		return 0;
	__u16 sport = 0, dport = 0;

	if (inner.nexthdr == IPPROTO_TCP || inner.nexthdr == IPPROTO_UDP ||
	    inner.nexthdr == IPPROTO_SCTP_) {
		__u32 at = p->l4 + 8 + sizeof(inner);

		if (at + 4 > p->end || bpf_ntohs(inner.payload_len) < 4 ||
		    bpf_skb_load_bytes(skb, at, ports, 4) < 0)
			return 0;
		sport = (ports[0] << 8) | ports[1];
		dport = (ports[2] << 8) | ports[3];
	}
	return ct_known(p->ifindex, FAMILY_IPV6, inner.saddr.in6_u.u6_addr32,
			inner.daddr.in6_u.u6_addr32, sport, dport, inner.nexthdr, now);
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

/* The identity of a pod, Service or node address, or IDENTITY_ANY. */
static __always_inline __u32 address_identity(__u8 family, const __u32 *addr)
{
	__u32 *known;

	if (family == FAMILY_IPV4) {
		__be32 addr4 = addr[0];

		known = bpf_map_lookup_elem(&IDENTITIES, &addr4);
	} else {
		struct addr6 addr6;

		__builtin_memcpy(&addr6, addr, sizeof(addr6));
		known = bpf_map_lookup_elem(&IDENTITIES6, &addr6);
	}
	return known ? *known : IDENTITY_ANY;
}

/* The identity of the address's longest prefix among the address blocks, or IDENTITY_ANY. */
static __always_inline __u32 prefix_identity(__u8 family, const __u32 *addr)
{
	__u32 *block;

	if (family == FAMILY_IPV4) {
		struct cidr_key prefix = { .prefixlen = 32, .addr = addr[0] };

		block = bpf_map_lookup_elem(&CIDRS, &prefix);
	} else {
		struct cidr6_key prefix6 = { .prefixlen = 128 };

		__builtin_memcpy(prefix6.addr, addr, sizeof(prefix6.addr));
		block = bpf_map_lookup_elem(&CIDRS6, &prefix6);
	}
	return block ? *block : IDENTITY_ANY;
}

/* Whether the pod's rules allow the peer: by its pod or Service identity, its prefix, or any. */
static __always_inline int policy_allows(const struct packet *p, __u8 direction,
					 const __u32 *peer, __u32 identity)
{
	if (identity != IDENTITY_ANY && rule_allows(p, direction, identity))
		return 1;
	__u32 block = prefix_identity(p->family, peer);

	if (block != IDENTITY_ANY && rule_allows(p, direction, block))
		return 1;
	return rule_allows(p, direction, IDENTITY_ANY);
}

/*
 * Whether a pod sent the packet with its own address. A pod with a known IPv4 address and no
 * IPv6 address sends no IPv6; a pod whose addresses are unknown (0) is not checked.
 */
static __always_inline int own_source(const struct packet *p, __be32 own)
{
	if (p->family == FAMILY_IPV4)
		return !own || p->saddr[0] == own;
	struct addr6 *own6 = bpf_map_lookup_elem(&ENDPOINTS6, &p->ifindex);

	if (!own6)
		return !own;
	return own6->word[0] == p->saddr[0] && own6->word[1] == p->saddr[1] &&
	       own6->word[2] == p->saddr[2] && own6->word[3] == p->saddr[3];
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
	if (direction == FROM_POD && !own_source(p, own))
		return 0;
	/* Nor does it send router messages, whatever its policies allow. */
	if (direction == FROM_POD && router_message(p))
		return 0;
	if (ct_known(p->ifindex, p->family, p->saddr, p->daddr, p->sport, p->dport, p->protocol,
		     now))
		return 1;
	if (p->family == FAMILY_IPV4 ? ct_related4(skb, p, now) : ct_related6(skb, p, now))
		return 1;
	__u32 peer[4];

	if (direction == FROM_POD)
		__builtin_memcpy(peer, p->daddr, sizeof(peer));
	else
		__builtin_memcpy(peer, p->saddr, sizeof(peer));
	__u32 isolated = flags & (direction == FROM_POD ? ISOLATED_EGRESS : ISOLATED_INGRESS);
	__u32 identity = address_identity(p->family, peer);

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
	__builtin_memcpy(event->saddr, key->saddr, sizeof(event->saddr));
	__builtin_memcpy(event->daddr, key->daddr, sizeof(event->daddr));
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
	event->family = key->family;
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
	__builtin_memcpy(key.saddr, p->saddr, sizeof(key.saddr));
	__builtin_memcpy(key.daddr, p->daddr, sizeof(key.daddr));
	key.sport = p->sport;
	key.dport = p->dport;
	key.protocol = p->protocol;
	key.direction = direction;
	key.verdict = verdict;
	key.family = p->family;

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

	/*
	 * Zeroed before parsing, on every path: without CAP_PERFMON the verifier refuses a read
	 * of stack it has not seen written, and it rejected p.cut on a path through parse6 when
	 * parse4 and parse6 zeroed the packet themselves.
	 */
	__builtin_memset(&p, 0, sizeof(p));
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
