#!/usr/bin/env python3
"""Crafted packets for the datapath checks.

Usage: frames.py INTERFACE KIND PORT [COUNT]

  syn     a well-formed TCP SYN from 192.0.2.1:PORT to 192.0.2.2:80
  short   the same SYN with a data offset of 4, a header claiming 16 bytes
  tagged  the same SYN behind an 802.1Q tag (VLAN 100)
  cut     a UDP packet from 192.0.2.1:PORT to 192.0.2.2:9 whose total length ends after 2 bytes
          of its header; the frame carries the rest of the header after the packet's end
  tinyfrag  the first fragment of the SYN, holding only 8 bytes of its TCP header
  laterfrag the SYN's second fragment, the rest of its TCP header at offset 8
  flood   COUNT UDP packets from 192.0.2.1 to 192.0.2.2:9, from source port PORT upwards,
          each a new flow
  syn6    a TCP SYN from [2001:db8::1]:PORT to [2001:db8::2]:80
  ext6    the same SYN to port COUNT, behind a hop-by-hop and a destination options header
  deep6   the same SYN behind seven destination options headers, one more than the
          programs step over
  cut6    an IPv6 UDP packet from [2001:db8::1]:PORT whose payload length ends after 2
          bytes of its header; the frame carries the rest of the header after the packet
  laterfrag6 the SYN's second IPv6 fragment, the rest of its TCP header at offset 8
  ns6     a neighbour solicitation for 2001:db8::2 to ff02::1:ff00:2 with hop limit PORT
  mld6    an MLDv2 report from fe80::2 to ff02::16 behind a hop-by-hop header, hop limit PORT
  quote   PORT SOURCE DESTINATION INNER_SOURCE INNER_DESTINATION [VERSION]: an ICMP or ICMPv6
          port-unreachable error from SOURCE to DESTINATION quoting a UDP datagram from
          INNER_SOURCE:PORT to INNER_DESTINATION:PORT whose IP header says VERSION (by
          default the error's own); from a pod's eth0 too

Run these as root in the node's network namespace on the host side of a pod's veth. The
frames leave through the interface's egress hook, where the to_pod program sees them, and
reach the pod, which drops them: they are addressed to another MAC and to TEST-NET-1. A
frame the program drops fails to send with ENOBUFS and is counted as dropped.

Usage in a pod's network namespace:

  frames.py eth0 spoof PORT SOURCE DESTINATION
          a TCP SYN from SOURCE:PORT to DESTINATION:8080 out of the pod's interface, where
          the from_pod program sees it on the host side; IPv6 for IPv6 addresses
  frames.py eth0 router6 HOP_LIMIT SOURCE
          a router advertisement to ff02::1 and a redirect to fe80::1 from SOURCE
  frames.py - datagram PORT HOST
          one UDP datagram from PORT to HOST:PORT
  frames.py - udp PORT HOST [MESSAGE]
          sends MESSAGE (default "hostname") to HOST:PORT over UDP and prints "answered",
          "refused" (an ICMP or ICMPv6 port-unreachable error arrived) or "timeout"; HOST
          may be an IPv6 address
  frames.py - udpfrom PORT HOST [MESSAGE]
          the same from an unconnected socket; prints "answered from ADDRESS:PORT", the
          source of the reply, or "timeout"

Usage anywhere:

  frames.py - httpfrom PORT HOST SOURCE_PORT
          GET /hostname from HOST:PORT over TCP from SOURCE_PORT and print the body, or
          "(no answer)"; the socket ends with a reset, so SOURCE_PORT is free again at once
  frames.py - geneve PORT NODE INNER_SOURCE INNER_DESTINATION
          a Geneve packet (VNI 1, IPv4 inside) to NODE:6081 carrying a UDP datagram from
          INNER_SOURCE:PORT to INNER_DESTINATION:8081, sent from an ordinary UDP socket

Usage as root anywhere:

  frames.py INTERFACE capture SECONDS MARKER PORT PREFIX
          counts the frames on INTERFACE for SECONDS and prints "frames N marker N port N
          prefix N": all frames, those holding MARKER, IPv4 UDP ones from or to PORT, and
          IPv4 or IPv6 ones with an address starting with PREFIX
"""

import errno
import socket
import struct
import sys
import time

SRC = socket.inet_aton("192.0.2.1")
DST = socket.inet_aton("192.0.2.2")
SRC_MAC = bytes.fromhex("020000000001")
DST_MAC = bytes.fromhex("020000000002")


def checksum(data):
    total = sum(struct.unpack(f"!{len(data) // 2}H", data))
    while total > 0xFFFF:
        total = (total & 0xFFFF) + (total >> 16)
    return ~total & 0xFFFF


MORE_FRAGMENTS = 0x2000


def ipv4(protocol, payload, src=SRC, dst=DST, total=None, fragment=0, ident=0, version=4):
    """An IPv4 packet; total overrides its total length, fragment holds flags and offset, and
    version the header's version field."""
    length = 20 + len(payload) if total is None else total
    header = struct.pack("!BBHHHBBH4s4s", version << 4 | 5, 0, length, ident, fragment, 64, protocol, 0, src, dst)
    return header[:10] + struct.pack("!H", checksum(header)) + header[12:] + payload


SRC6 = socket.inet_pton(socket.AF_INET6, "2001:db8::1")
DST6 = socket.inet_pton(socket.AF_INET6, "2001:db8::2")
HOP_BY_HOP, DESTINATION_OPTIONS, FRAGMENT6 = 0, 60, 44


def ipv6(next_header, payload, src=SRC6, dst=DST6, length=None, hop_limit=64, version=6):
    """An IPv6 packet; length overrides its payload length, and version the header's version
    field."""
    length = len(payload) if length is None else length
    return struct.pack("!IHBB16s16s", version << 28, length, next_header, hop_limit, src, dst) + payload


def options(next_header):
    """An 8-byte hop-by-hop or destination options header: one PadN option."""
    return struct.pack("!BBBB4x", next_header, 0, 1, 4)


ICMP, ICMPV6 = 1, 58
ALL_NODES = socket.inet_pton(socket.AF_INET6, "ff02::1")
ROUTER = socket.inet_pton(socket.AF_INET6, "fe80::1")


def address(text):
    return socket.inet_pton(family(text), text)


def neighbour_solicitation(hop_limit):
    """A neighbour solicitation for 2001:db8::2 to its solicited-node group."""
    group = socket.inet_pton(socket.AF_INET6, "ff02::1:ff00:2")
    message = struct.pack("!BBH4x16s", 135, 0, 0, DST6)
    return ipv6(ICMPV6, message, dst=group, hop_limit=hop_limit)


def listener_report(hop_limit):
    """An MLDv2 report from fe80::2 to ff02::16, without records, behind a hop-by-hop header."""
    group = socket.inet_pton(socket.AF_INET6, "ff02::16")
    message = struct.pack("!BBH2xH", 143, 0, 0, 0)
    src = socket.inet_pton(socket.AF_INET6, "fe80::2")
    return ipv6(HOP_BY_HOP, options(ICMPV6) + message, src=src, dst=group, hop_limit=hop_limit)


def router_messages(hop_limit, src):
    """A router advertisement to ff02::1 and a redirect to fe80::1, both from src."""
    advert = struct.pack("!BBHBBHII", 134, 0, 0, 64, 0, 1800, 0, 0)
    redirect = struct.pack("!BBH4x16s16s", 137, 0, 0, ROUTER, DST6)
    return [
        ipv6(ICMPV6, advert, src=src, dst=ALL_NODES, hop_limit=hop_limit),
        ipv6(ICMPV6, redirect, src=src, dst=ROUTER, hop_limit=hop_limit),
    ]


def quote(port, src, dst, inner_src, inner_dst, version):
    """An ICMP or ICMPv6 port-unreachable error from src to dst quoting a UDP datagram from
    inner_src:port to inner_dst:port whose IP header carries version."""
    datagram = struct.pack("!HHHH", port, port, 8, 0)
    if ":" in src:
        inner = ipv6(17, datagram, src=address(inner_src), dst=address(inner_dst), version=version)
        return ipv6(ICMPV6, struct.pack("!BBH4x", 1, 4, 0) + inner, src=address(src), dst=address(dst))
    inner = ipv4(17, datagram, src=address(inner_src), dst=address(inner_dst), version=version)
    return ipv4(ICMP, struct.pack("!BBH4x", 3, 3, 0) + inner, src=address(src), dst=address(dst))


def datagram(port, host):
    """One UDP datagram from port to host:port."""
    with socket.socket(family(host), socket.SOCK_DGRAM) as sock:
        sock.bind(("", port))
        sock.sendto(b"quote me", (host, port))
    print(f"sent a UDP datagram from port {port} to {host}:{port}")


def tcp_syn(sport, data_offset, dport=80):
    # 20 bytes whatever the data offset says, so the program can read up to the flags.
    return struct.pack("!HHIIBBHHH", sport, dport, 1, 0, data_offset << 4, 0x02, 65535, 0, 0)


def udp(sport):
    return struct.pack("!HHHH", sport, 9, 8, 0)


def ethernet(payload, vlan=None):
    kind = 0x86DD if payload[0] >> 4 == 6 else 0x0800
    if vlan is None:
        return DST_MAC + SRC_MAC + struct.pack("!H", kind) + payload
    return DST_MAC + SRC_MAC + struct.pack("!HHH", 0x8100, vlan, kind) + payload


def send(sock, frame):
    """Sends a frame. False if a program on the interface dropped it."""
    try:
        return sock.send(frame) == len(frame)
    except OSError as e:
        if e.errno == errno.ENOBUFS:
            return False
        raise


def family(host):
    return socket.AF_INET6 if ":" in host else socket.AF_INET


def udp_probe(port, host, message):
    with socket.socket(family(host), socket.SOCK_DGRAM) as sock:
        sock.settimeout(3)
        sock.connect((host, port))
        try:
            sock.send(message.encode())
            sock.recv(1024)
            print("answered")
        except ConnectionRefusedError:
            print("refused")
        except TimeoutError:
            print("timeout")


def udp_from(port, host, message):
    with socket.socket(socket.AF_INET, socket.SOCK_DGRAM) as sock:
        sock.settimeout(3)
        sock.sendto(message.encode(), (host, port))
        try:
            _, (address, source_port) = sock.recvfrom(1024)
            print(f"answered from {address}:{source_port}")
        except TimeoutError:
            print("timeout")


def http_from(port, host, source_port):
    with socket.socket(socket.AF_INET, socket.SOCK_STREAM) as sock:
        sock.setsockopt(socket.SOL_SOCKET, socket.SO_REUSEADDR, 1)
        # Linger 0: close sends a reset and skips TIME_WAIT, so the port can connect again.
        sock.setsockopt(socket.SOL_SOCKET, socket.SO_LINGER, struct.pack("ii", 1, 0))
        sock.settimeout(3)
        try:
            sock.bind(("", source_port))
            sock.connect((host, port))
            sock.sendall(b"GET /hostname HTTP/1.0\r\n\r\n")
            reply = b""
            while chunk := sock.recv(4096):
                reply += chunk
            print(reply.partition(b"\r\n\r\n")[2].decode())
        except OSError:
            print("(no answer)")


def geneve(port, node, inner_src, inner_dst):
    payload = b"hostname"
    datagram = struct.pack("!HHHH", port, 8081, 8 + len(payload), 0) + payload
    inner = ipv4(17, datagram, src=socket.inet_aton(inner_src), dst=socket.inet_aton(inner_dst))
    # Version 0, no options, protocol IPv4, VNI 1.
    header = struct.pack("!BBH", 0, 0, 0x0800) + (1 << 8).to_bytes(4, "big")
    with socket.socket(socket.AF_INET, socket.SOCK_DGRAM) as sock:
        sock.sendto(header + inner, (node, 6081))
    print(f"sent a Geneve packet to {node}:6081 with {inner_src}:{port} -> {inner_dst}:8081 inside")


def capture(interface, seconds, marker, port, prefix):
    """Counts the frames on INTERFACE for SECONDS: all of them, those holding MARKER, IPv4 UDP
    ones from or to PORT, and IPv4 or IPv6 ones with an address starting with PREFIX."""
    counts = {"frames": 0, "marker": 0, "port": 0, "prefix": 0}
    mark = marker.encode()
    with socket.socket(socket.AF_PACKET, socket.SOCK_RAW, socket.htons(0x0003)) as sock:
        sock.bind((interface, 0))
        sock.settimeout(0.2)
        end = time.monotonic() + seconds
        while time.monotonic() < end:
            try:
                frame = sock.recv(65535)
            except TimeoutError:
                continue
            counts["frames"] += 1
            if mark in frame:
                counts["marker"] += 1
            if len(frame) >= 54 and frame[12:14] == b"\x86\xdd":
                src = socket.inet_ntop(socket.AF_INET6, frame[22:38])
                dst = socket.inet_ntop(socket.AF_INET6, frame[38:54])
                if src.startswith(prefix) or dst.startswith(prefix):
                    counts["prefix"] += 1
                continue
            if len(frame) < 34 or frame[12:14] != b"\x08\x00":
                continue
            packet = frame[14:]
            src, dst = socket.inet_ntoa(packet[12:16]), socket.inet_ntoa(packet[16:20])
            if src.startswith(prefix) or dst.startswith(prefix):
                counts["prefix"] += 1
            header = (packet[0] & 0x0F) * 4
            if packet[9] == 17 and len(packet) >= header + 4:
                if port in struct.unpack("!HH", packet[header : header + 4]):
                    counts["port"] += 1
    print(" ".join(f"{k} {v}" for k, v in counts.items()))


def main():
    interface, kind, port = sys.argv[1], sys.argv[2], int(sys.argv[3])
    if kind == "capture":
        capture(interface, port, sys.argv[4], int(sys.argv[5]), sys.argv[6])
        return
    if kind == "geneve":
        geneve(port, sys.argv[4], sys.argv[5], sys.argv[6])
        return
    if kind in ("udp", "udpfrom"):
        probe = udp_probe if kind == "udp" else udp_from
        probe(port, sys.argv[4], sys.argv[5] if len(sys.argv) > 5 else "hostname")
        return
    if kind == "httpfrom":
        http_from(port, sys.argv[4], int(sys.argv[5]))
        return
    if kind == "datagram":
        datagram(port, sys.argv[4])
        return
    count = int(sys.argv[4]) if len(sys.argv) > 4 and kind == "flood" else 1
    if kind == "ns6":
        frames = [ethernet(neighbour_solicitation(port))]
    elif kind == "mld6":
        frames = [ethernet(listener_report(port))]
    elif kind == "router6":
        frames = [ethernet(packet) for packet in router_messages(port, address(sys.argv[4]))]
    elif kind == "quote":
        own = 6 if ":" in sys.argv[4] else 4
        version = int(sys.argv[8]) if len(sys.argv) > 8 else own
        frames = [ethernet(quote(port, *sys.argv[4:8], version))]
    elif kind == "spoof" and ":" in sys.argv[4]:
        src = socket.inet_pton(socket.AF_INET6, sys.argv[4])
        dst = socket.inet_pton(socket.AF_INET6, sys.argv[5])
        frames = [ethernet(ipv6(6, tcp_syn(port, 5, dport=8080), src=src, dst=dst))]
    elif kind == "spoof":
        src, dst = socket.inet_aton(sys.argv[4]), socket.inet_aton(sys.argv[5])
        frames = [ethernet(ipv4(6, tcp_syn(port, 5, dport=8080), src=src, dst=dst))]
    elif kind == "syn6":
        frames = [ethernet(ipv6(6, tcp_syn(port, 5)))]
    elif kind == "ext6":
        syn = tcp_syn(port, 5, dport=int(sys.argv[4]))
        frames = [ethernet(ipv6(HOP_BY_HOP, options(DESTINATION_OPTIONS) + options(6) + syn))]
    elif kind == "deep6":
        headers = b"".join(options(DESTINATION_OPTIONS) for _ in range(6)) + options(6)
        frames = [ethernet(ipv6(DESTINATION_OPTIONS, headers + tcp_syn(port, 5)))]
    elif kind == "cut6":
        frames = [ethernet(ipv6(17, udp(port), length=2))]
    elif kind == "laterfrag6":
        # Offset 1 (8 bytes), no more fragments.
        fragment = struct.pack("!BBHI", 6, 0, 1 << 3, port)
        frames = [ethernet(ipv6(FRAGMENT6, fragment + tcp_syn(port, 5)[8:]))]
    elif kind == "syn":
        frames = [ethernet(ipv4(6, tcp_syn(port, 5)))]
    elif kind == "short":
        frames = [ethernet(ipv4(6, tcp_syn(port, 4)))]
    elif kind == "tagged":
        frames = [ethernet(ipv4(6, tcp_syn(port, 5)), vlan=100)]
    elif kind == "cut":
        frames = [ethernet(ipv4(17, udp(port), total=20 + 2))]
    elif kind == "tinyfrag":
        frames = [ethernet(ipv4(6, tcp_syn(port, 5)[:8], fragment=MORE_FRAGMENTS, ident=port))]
    elif kind == "laterfrag":
        frames = [ethernet(ipv4(6, tcp_syn(port, 5)[8:], fragment=1, ident=port))]
    elif kind == "flood":
        frames = (ethernet(ipv4(17, udp(port + i))) for i in range(count))
    else:
        sys.exit(f"unknown kind {kind}")
    sent = dropped = 0
    with socket.socket(socket.AF_PACKET, socket.SOCK_RAW) as sock:
        sock.bind((interface, 0))
        for frame in frames:
            if send(sock, frame):
                sent += 1
            else:
                dropped += 1
    print(f"sent {sent} {kind} frames on {interface}, {dropped} dropped there")


if __name__ == "__main__":
    main()
