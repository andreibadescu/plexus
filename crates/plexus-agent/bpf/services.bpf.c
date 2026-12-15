// SPDX-License-Identifier: MIT OR GPL-2.0
/*
 * plexus Service load balancing, in two places that read one table of frontends:
 *
 * - At the socket, for clients on the node (its pods and its own processes): connect4,
 *   sendmsg4, recvmsg4 and getpeername4 on the root of the node's cgroup hierarchy rewrite a
 *   TCP or UDP socket's destination from a frontend (a cluster IP, a NodePort on one of the
 *   node's addresses, an external or load-balancer IP) to one of its backends before the
 *   kernel routes anything, and show replies as coming from the frontend. Packets then carry
 *   the backend's address from the first one, so nothing is rewritten per packet.
 * - On the node's interfaces, for traffic from outside the node: from_network (TCX ingress)
 *   rewrites the destination of TCP and UDP packets for an external frontend to a backend
 *   and to_network (TCX egress) rewrites the source of the replies back. Traffic for a
 *   backend on another node is marked so the node's nftables masquerade it, and the kernel's
 *   connection tracking undoes that on the replies.
 *
 * A frontend's scope tells the two apart: SCOPE_LOCAL for clients on the node, which get
 * every backend, SCOPE_EXTERNAL for traffic from outside, which externalTrafficPolicy: Local
 * limits to the node's own backends.
 *
 * The agent writes SERVICES and BACKENDS (crates/plexus-agent/src/balancer.rs) and never
 * changes a backend set a frontend points to: a changed frontend is pointed at a new set in
 * one update, so a reader sees the old backends or the new ones. Change the layouts together.
 */
#include <linux/bpf.h>
#include <linux/if_ether.h>
#include <linux/in.h>
#include <linux/ip.h>
#include <bpf/bpf_endian.h>
#include <bpf/bpf_helpers.h>

char LICENSE[] SEC("license") = "Dual MIT/GPL";

#define SCOPE_LOCAL 0
#define SCOPE_EXTERNAL 1

/* BACKENDS flags: the backend runs on this node, so traffic from outside keeps its source. */
#define BACKEND_LOCAL 1

/* Marks traffic from outside for a backend on another node; nftables masquerades it. */
#define MASQUERADE_MARK 0x00400000

#define SOCK_STREAM_ 1
#define SOCK_DGRAM_ 2
#define ECONNREFUSED_ 111

#define TCP_SYN 0x02
#define TCP_ACK 0x10
#define IP_MF 0x2000
#define IP_OFFSET_MASK 0x1fff

#define TCP_HEADER 20
#define UDP_HEADER 8

#define IP_SRC_OFF (ETH_HLEN + __builtin_offsetof(struct iphdr, saddr))
#define IP_DST_OFF (ETH_HLEN + __builtin_offsetof(struct iphdr, daddr))
#define IP_CSUM_OFF (ETH_HLEN + __builtin_offsetof(struct iphdr, check))

struct frontend {
	__be32 addr;
	__be16 port;
	__u8 protocol;
	__u8 scope;
};

/* A frontend's backends: slots 0 to count - 1 of the set. */
struct service {
	__u32 set;
	__u16 count;
	__u16 flags;
};

struct backend_key {
	__u32 set;
	__u32 slot;
};

struct backend {
	__be32 addr;
	__be16 port;
	__u16 flags;
};

/* An address and port in network order. */
struct address {
	__be32 addr;
	__be16 port;
	__u16 pad;
};

/* A socket and an address it sent to or heard from. */
struct sock_key {
	__u64 cookie;
	__be32 addr;
	__be16 port;
	__u16 pad;
};

struct tuple {
	__be32 saddr;
	__be32 daddr;
	__be16 sport;
	__be16 dport;
	__u8 protocol;
	__u8 pad[3];
};

_Static_assert(sizeof(struct frontend) == 8, "balancer.rs writes 8-byte frontends");
_Static_assert(sizeof(struct service) == 8, "balancer.rs writes 8-byte services");
_Static_assert(sizeof(struct backend_key) == 8, "balancer.rs writes 8-byte backend keys");
_Static_assert(sizeof(struct backend) == 8, "balancer.rs writes 8-byte backends");
_Static_assert(sizeof(struct sock_key) == 16, "balancer.rs reads 16-byte socket keys");
_Static_assert(sizeof(struct tuple) == 16, "balancer.rs reads 16-byte tuples");

/* The agent pins every map so Services keep working while it is away. */
struct {
	__uint(type, BPF_MAP_TYPE_HASH);
	__uint(max_entries, 65536);
	__uint(map_flags, BPF_F_NO_PREALLOC);
	__type(key, struct frontend);
	__type(value, struct service);
} SERVICES SEC(".maps");

struct {
	__uint(type, BPF_MAP_TYPE_HASH);
	__uint(max_entries, 262144);
	__uint(map_flags, BPF_F_NO_PREALLOC);
	__type(key, struct backend_key);
	__type(value, struct backend);
} BACKENDS SEC(".maps");

/* The frontend a socket sent to, by the backend it was sent to instead. */
struct {
	__uint(type, BPF_MAP_TYPE_LRU_HASH);
	__uint(max_entries, 65536);
	__type(key, struct sock_key);
	__type(value, struct address);
} SOCK_REVNAT SEC(".maps");

/* The backend an unconnected UDP socket uses for a frontend. */
struct {
	__uint(type, BPF_MAP_TYPE_LRU_HASH);
	__uint(max_entries, 65536);
	__type(key, struct sock_key);
	__type(value, struct backend);
} SOCK_STICKY SEC(".maps");

/* Flows from outside: the client's tuple to the frontend, and the backend it goes to. */
struct {
	__uint(type, BPF_MAP_TYPE_LRU_HASH);
	__uint(max_entries, 65536);
	__type(key, struct tuple);
	__type(value, struct backend);
} NAT_FWD SEC(".maps");

/* The same flows by the backend's replies, and the frontend they must come from. */
struct {
	__uint(type, BPF_MAP_TYPE_LRU_HASH);
	__uint(max_entries, 65536);
	__type(key, struct tuple);
	__type(value, struct address);
} NAT_REV SEC(".maps");

static __always_inline struct service *find(__be32 addr, __be16 port, __u8 protocol, __u8 scope)
{
	struct frontend key = { .addr = addr, .port = port, .protocol = protocol, .scope = scope };

	return bpf_map_lookup_elem(&SERVICES, &key);
}

/* A backend of a non-empty set, at random. */
static __always_inline struct backend *pick(const struct service *service)
{
	struct backend_key key = { .set = service->set };

	key.slot = bpf_get_prandom_u32() % service->count;
	return bpf_map_lookup_elem(&BACKENDS, &key);
}

/* The protocol of a socket the balancer handles, or 0. */
static __always_inline __u8 sock_protocol(const struct bpf_sock_addr *ctx)
{
	if (ctx->type == SOCK_STREAM_ && ctx->protocol == IPPROTO_TCP)
		return IPPROTO_TCP;
	if (ctx->type == SOCK_DGRAM_ && ctx->protocol == IPPROTO_UDP)
		return IPPROTO_UDP;
	return 0;
}

/* Sends the socket to the backend, remembering the frontend for its replies. */
static __always_inline void redirect(struct bpf_sock_addr *ctx, const struct backend *backend)
{
	struct sock_key key = {
		.cookie = bpf_get_socket_cookie(ctx),
		.addr = backend->addr,
		.port = backend->port,
	};
	struct address front = { .addr = ctx->user_ip4, .port = (__be16)ctx->user_port };

	bpf_map_update_elem(&SOCK_REVNAT, &key, &front, BPF_ANY);
	ctx->user_ip4 = backend->addr;
	ctx->user_port = backend->port;
}

/* Fails the call with ECONNREFUSED, as kube-proxy's reject does for a Service without backends. */
static __always_inline int refuse(void)
{
	bpf_set_retval(-ECONNREFUSED_);
	return 0;
}

SEC("cgroup/connect4")
int sock_connect(struct bpf_sock_addr *ctx)
{
	__u8 protocol = sock_protocol(ctx);

	if (!protocol)
		return 1;
	struct service *service = find(ctx->user_ip4, (__be16)ctx->user_port, protocol, SCOPE_LOCAL);

	if (!service)
		return 1;
	if (!service->count)
		return refuse();
	struct backend *backend = pick(service);

	if (!backend)
		return refuse();
	struct backend chosen = *backend;

	redirect(ctx, &chosen);
	return 1;
}

SEC("cgroup/sendmsg4")
int sock_sendmsg(struct bpf_sock_addr *ctx)
{
	if (sock_protocol(ctx) != IPPROTO_UDP)
		return 1;
	struct service *service = find(ctx->user_ip4, (__be16)ctx->user_port, IPPROTO_UDP, SCOPE_LOCAL);

	if (!service)
		return 1;
	if (!service->count)
		return refuse();
	struct sock_key key = {
		.cookie = bpf_get_socket_cookie(ctx),
		.addr = ctx->user_ip4,
		.port = (__be16)ctx->user_port,
	};
	struct backend chosen;
	struct backend *sticky = bpf_map_lookup_elem(&SOCK_STICKY, &key);

	if (sticky) {
		chosen = *sticky;
	} else {
		struct backend *backend = pick(service);

		if (!backend)
			return refuse();
		chosen = *backend;
		bpf_map_update_elem(&SOCK_STICKY, &key, &chosen, BPF_ANY);
	}
	redirect(ctx, &chosen);
	return 1;
}

/* Shows a backend's address as the frontend the socket sent to. */
static __always_inline void unredirect(struct bpf_sock_addr *ctx)
{
	struct sock_key key = {
		.cookie = bpf_get_socket_cookie(ctx),
		.addr = ctx->user_ip4,
		.port = (__be16)ctx->user_port,
	};
	struct address *front = bpf_map_lookup_elem(&SOCK_REVNAT, &key);

	if (front) {
		ctx->user_ip4 = front->addr;
		ctx->user_port = front->port;
	}
}

SEC("cgroup/recvmsg4")
int sock_recvmsg(struct bpf_sock_addr *ctx)
{
	unredirect(ctx);
	return 1;
}

SEC("cgroup/getpeername4")
int sock_getpeername(struct bpf_sock_addr *ctx)
{
	unredirect(ctx);
	return 1;
}

struct packet {
	__u32 l4;
	__be32 saddr;
	__be32 daddr;
	__be16 sport;
	__be16 dport;
	__u8 protocol;
	__u8 tcp_flags;
	__u8 pad[2];
};

/*
 * Reads an untagged IPv4 TCP or UDP packet that is not a fragment and whose header lies
 * within the IPv4 packet. Returns 0 for anything else, which passes untouched. As in
 * datapath.bpf.c, headers after the IP options are copied with a helper.
 */
static __always_inline int parse(struct __sk_buff *skb, struct packet *p)
{
	void *data = (void *)(long)skb->data;
	void *data_end = (void *)(long)skb->data_end;
	struct ethhdr *eth = data;

	if ((void *)(eth + 1) > data_end || eth->h_proto != bpf_htons(ETH_P_IP))
		return 0;
	struct iphdr *ip = (void *)(eth + 1);

	if ((void *)(ip + 1) > data_end || ip->ihl < 5)
		return 0;
	if (ip->frag_off & bpf_htons(IP_MF | IP_OFFSET_MASK))
		return 0;
	if (ip->protocol != IPPROTO_TCP && ip->protocol != IPPROTO_UDP)
		return 0;
	__builtin_memset(p, 0, sizeof(*p));
	p->protocol = ip->protocol;
	p->saddr = ip->saddr;
	p->daddr = ip->daddr;
	p->l4 = sizeof(*eth) + ip->ihl * 4;
	/* A GSO packet above 64 KiB has a total length of 0 and ends with the frame. */
	__u32 total = bpf_ntohs(ip->tot_len);
	__u32 end = total ? sizeof(*eth) + total : skb->len;
	struct {
		__be16 source;
		__be16 dest;
	} ports;

	if (p->protocol == IPPROTO_TCP) {
		if (p->l4 + TCP_HEADER > end ||
		    bpf_skb_load_bytes(skb, p->l4 + 13, &p->tcp_flags, 1) < 0)
			return 0;
	} else if (p->l4 + UDP_HEADER > end) {
		return 0;
	}
	if (bpf_skb_load_bytes(skb, p->l4, &ports, sizeof(ports)) < 0)
		return 0;
	p->sport = ports.source;
	p->dport = ports.dest;
	return 1;
}

/* Rewrites the destination (or the source) address and port, with their checksums. */
static __always_inline int rewrite(struct __sk_buff *skb, const struct packet *p, int destination,
				   __be32 from_addr, __be32 to_addr, __be16 from_port, __be16 to_port)
{
	__u32 addr_off = destination ? IP_DST_OFF : IP_SRC_OFF;
	__u32 port_off = p->l4 + (destination ? 2 : 0);
	__u32 csum_off = p->l4 + (p->protocol == IPPROTO_TCP ? 16 : 6);
	/* A UDP checksum of 0 means none, and stays 0. */
	__u64 flags = p->protocol == IPPROTO_UDP ? BPF_F_MARK_MANGLED_0 : 0;

	if (bpf_l4_csum_replace(skb, csum_off, from_addr, to_addr,
				flags | BPF_F_PSEUDO_HDR | sizeof(to_addr)) < 0 ||
	    bpf_l4_csum_replace(skb, csum_off, from_port, to_port, flags | sizeof(to_port)) < 0 ||
	    bpf_l3_csum_replace(skb, IP_CSUM_OFF, from_addr, to_addr, sizeof(to_addr)) < 0 ||
	    bpf_skb_store_bytes(skb, addr_off, &to_addr, sizeof(to_addr), 0) < 0 ||
	    bpf_skb_store_bytes(skb, port_off, &to_port, sizeof(to_port), 0) < 0)
		return -1;
	return 0;
}

SEC("classifier/from_network")
int from_network(struct __sk_buff *skb)
{
	struct packet p;

	if (!parse(skb, &p))
		return TCX_NEXT;
	struct service *service = find(p.daddr, p.dport, p.protocol, SCOPE_EXTERNAL);

	if (!service)
		return TCX_NEXT;
	struct tuple key;

	__builtin_memset(&key, 0, sizeof(key));
	key.saddr = p.saddr;
	key.daddr = p.daddr;
	key.sport = p.sport;
	key.dport = p.dport;
	key.protocol = p.protocol;

	struct tuple reply;

	__builtin_memset(&reply, 0, sizeof(reply));
	reply.daddr = p.saddr;
	reply.dport = p.sport;
	reply.protocol = p.protocol;

	struct address front = { .addr = p.daddr, .port = p.dport };
	struct backend chosen;
	struct backend *known = bpf_map_lookup_elem(&NAT_FWD, &key);

	if (known) {
		chosen = *known;
		reply.saddr = chosen.addr;
		reply.sport = chosen.port;
		/* Replies keep it fresh; a one-way flow may have lost it. */
		if (!bpf_map_lookup_elem(&NAT_REV, &reply))
			bpf_map_update_elem(&NAT_REV, &reply, &front, BPF_ANY);
	} else {
		/*
		 * Only a SYN starts a TCP flow. Another TCP packet without a flow can be a reply
		 * to a connection the node made from a port that is also a NodePort.
		 */
		if (p.protocol == IPPROTO_TCP && (p.tcp_flags & (TCP_SYN | TCP_ACK)) != TCP_SYN)
			return TCX_NEXT;
		if (!service->count)
			return TCX_DROP;
		struct backend *backend = pick(service);

		if (!backend)
			return TCX_DROP;
		chosen = *backend;
		reply.saddr = chosen.addr;
		reply.sport = chosen.port;
		bpf_map_update_elem(&NAT_REV, &reply, &front, BPF_ANY);
		bpf_map_update_elem(&NAT_FWD, &key, &chosen, BPF_ANY);
	}
	if (!(chosen.flags & BACKEND_LOCAL))
		skb->mark |= MASQUERADE_MARK;
	if (rewrite(skb, &p, 1, p.daddr, chosen.addr, p.dport, chosen.port) < 0)
		return TCX_DROP;
	return TCX_NEXT;
}

SEC("classifier/to_network")
int to_network(struct __sk_buff *skb)
{
	struct packet p;

	if (!parse(skb, &p))
		return TCX_NEXT;
	struct tuple key;

	__builtin_memset(&key, 0, sizeof(key));
	key.saddr = p.saddr;
	key.daddr = p.daddr;
	key.sport = p.sport;
	key.dport = p.dport;
	key.protocol = p.protocol;
	struct address *front = bpf_map_lookup_elem(&NAT_REV, &key);

	if (!front)
		return TCX_NEXT;
	struct address f = *front;

	if (rewrite(skb, &p, 0, p.saddr, f.addr, p.sport, f.port) < 0)
		return TCX_DROP;
	return TCX_NEXT;
}
