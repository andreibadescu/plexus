// SPDX-License-Identifier: MIT OR GPL-2.0
/*
 * The plexus flow observer. Two traffic-control programs run on the host side of every pod's
 * veth: flow_from_pod on its ingress hook (packets the pod sends) and flow_to_pod on its
 * egress hook (packets the pod receives). They keep a table of flows and write an event to
 * a ring buffer for a flow's first packet in a direction, for the first packet after
 * IDLE_NS of silence, and for each TCP SYN, FIN or RST the flow has not reported yet.
 *
 * They only read headers, up to the ports and TCP flags, and always return TCX_NEXT: the
 * packet continues exactly as it would without them. They read untagged Ethernet frames
 * carrying IPv4: a frame that still has an 802.1Q or 802.1ad tag when it reaches them is not
 * observed (plexus never tags pod traffic), and neither is a TCP segment whose header is
 * shorter than 20 bytes.
 *
 * struct flow_event is decoded field by field in crates/plexus-agent/src/flows.rs. Change
 * both together.
 */
#include <linux/bpf.h>
#include <linux/if_ether.h>
#include <linux/in.h>
#include <linux/ip.h>
#include <bpf/bpf_endian.h>
#include <bpf/bpf_helpers.h>

char LICENSE[] SEC("license") = "Dual MIT/GPL";

#define FROM_POD 0
#define TO_POD 1

#define KIND_NEW 1
#define KIND_TCP 2

#define TCP_FIN 0x01
#define TCP_SYN 0x02
#define TCP_RST 0x04
#define TCP_ACK 0x10

#define IP_OFFSET_MASK 0x1fff
#define IDLE_NS (30ULL * 1000000000ULL)

struct flow_key {
	__u32 ifindex;
	__be32 saddr;
	__be32 daddr;
	__u16 sport;
	__u16 dport;
	__u8 protocol;
	__u8 direction;
	__u16 pad;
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
	__u16 pad;
};

_Static_assert(sizeof(struct flow_event) == 40, "flows.rs decodes 40-byte events");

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

static __always_inline void emit(const struct flow_key *key, __u64 packets, __u64 bytes,
				 __u8 kind, __u8 tcp_flags, __u8 icmp_type, __u8 icmp_code)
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
	event->tcp_flags = tcp_flags;
	event->icmp_type = icmp_type;
	event->icmp_code = icmp_code;
	event->pad = 0;
	bpf_ringbuf_submit(event, 0);
}

/* Records a flow's first packet and reports it. */
static __always_inline void start(const struct flow_key *key, __u64 now, __u32 len,
				  __u8 reportable, __u8 tcp_flags, __u8 icmp_type, __u8 icmp_code)
{
	struct flow_state fresh = {
		.last_seen = now,
		.packets = 1,
		.bytes = len,
		.flags_seen = reportable,
	};

	bpf_map_update_elem(&FLOWS, key, &fresh, BPF_ANY);
	emit(key, 1, len, KIND_NEW, tcp_flags, icmp_type, icmp_code);
}

static __always_inline int observe(struct __sk_buff *skb, __u8 direction)
{
	void *data = (void *)(long)skb->data;
	void *data_end = (void *)(long)skb->data_end;
	struct ethhdr *eth = data;
	struct flow_key key = {};
	__u8 tcp_flags = 0, icmp_type = 0, icmp_code = 0;

	if ((void *)(eth + 1) > data_end || eth->h_proto != bpf_htons(ETH_P_IP))
		return TCX_NEXT;
	struct iphdr *ip = (void *)(eth + 1);

	if ((void *)(ip + 1) > data_end || ip->ihl < 5)
		return TCX_NEXT;
	/* Later fragments carry no ports and belong to a flow the first one reported. */
	if (ip->frag_off & bpf_htons(IP_OFFSET_MASK))
		return TCX_NEXT;
	/*
	 * The transport header follows the IP options, at a variable offset. Copying it with a
	 * helper keeps pointer arithmetic out of the program, which the kernel allows only with
	 * CAP_PERFMON.
	 */
	__u32 l4 = sizeof(*eth) + ip->ihl * 4;
	__u8 header[14];

	key.ifindex = skb->ifindex;
	key.saddr = ip->saddr;
	key.daddr = ip->daddr;
	key.protocol = ip->protocol;
	key.direction = direction;
	switch (ip->protocol) {
	case IPPROTO_TCP:
		/* Ports, then the data offset in byte 12 and the flags in byte 13. */
		if (bpf_skb_load_bytes(skb, l4, header, 14) < 0)
			return TCX_NEXT;
		/*
		 * A data offset below 5 words claims a header shorter than 20 bytes. Byte 13 may then
		 * not hold the flags, and the receiving kernel drops the segment anyway.
		 */
		if ((header[12] >> 4) < 5)
			return TCX_NEXT;
		key.sport = (header[0] << 8) | header[1];
		key.dport = (header[2] << 8) | header[3];
		tcp_flags = header[13];
		break;
	case IPPROTO_UDP:
		if (bpf_skb_load_bytes(skb, l4, header, 4) < 0)
			return TCX_NEXT;
		key.sport = (header[0] << 8) | header[1];
		key.dport = (header[2] << 8) | header[3];
		break;
	case IPPROTO_ICMP:
		if (bpf_skb_load_bytes(skb, l4, header, 2) < 0)
			return TCX_NEXT;
		icmp_type = header[0];
		icmp_code = header[1];
		break;
	default:
		break;
	}

	__u64 now = bpf_ktime_get_ns();
	__u8 reportable = tcp_flags & (TCP_SYN | TCP_FIN | TCP_RST);
	struct flow_state *state = bpf_map_lookup_elem(&FLOWS, &key);

	/*
	 * Each test on state stays on its own path: without CAP_PERFMON the verifier also checks
	 * mispredicted branches, and a merged path that tests state again fails that check.
	 */
	if (!state) {
		start(&key, now, skb->len, reportable, tcp_flags, icmp_type, icmp_code);
		return TCX_NEXT;
	}
	/* Silent too long, or a SYN after FIN or RST: a new connection on a reused port. */
	if (now > state->last_seen + IDLE_NS ||
	    ((reportable & TCP_SYN) && !(tcp_flags & TCP_ACK) &&
	     (state->flags_seen & (TCP_FIN | TCP_RST)))) {
		start(&key, now, skb->len, reportable, tcp_flags, icmp_type, icmp_code);
		return TCX_NEXT;
	}
	state->last_seen = now;
	__sync_fetch_and_add(&state->packets, 1);
	__sync_fetch_and_add(&state->bytes, skb->len);
	if (reportable & ~state->flags_seen) {
		state->flags_seen |= reportable;
		emit(&key, state->packets, state->bytes, KIND_TCP, tcp_flags, 0, 0);
	}
	return TCX_NEXT;
}

SEC("classifier/from_pod")
int flow_from_pod(struct __sk_buff *skb)
{
	return observe(skb, FROM_POD);
}

SEC("classifier/to_pod")
int flow_to_pod(struct __sk_buff *skb)
{
	return observe(skb, TO_POD);
}
