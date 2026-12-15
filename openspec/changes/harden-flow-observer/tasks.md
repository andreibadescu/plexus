<!-- markdownlint-disable-file MD013 -- ./flow reads every task and evidence row as one line. -->
# Tasks: harden the flow observer

## 1. Kernel programs

- [x] 1.1 `flow.bpf.c`: skip TCP segments whose data offset is below 5; document the untagged-frame limit

## 2. Agent

- [x] 2.1 `server.rs`: a 10-second deadline on every write to a flow client; unit test with a stalled and an active follower
- [x] 2.2 `observer.rs`: read the lost-event counter every second; warn at most every 30 seconds; unit tests

## 3. Docs and checks

- [x] 3.1 Docs: observability, architecture, troubleshooting, README
- [x] 3.2 E2E: crafted frames on a pod interface (short TCP header, tagged frame, a well-formed SYN) and lost events while the agent is paused

## Evidence

- PASS | A TCP header shorter than 20 bytes is not reported | scripts/e2e --fresh on dceeb7a (kind, Linux 6.8), frames.py on client-a's veth | no flow for the SYN with data offset 4 from 192.0.2.1:40002; the well-formed SYN from :40001 showed as ingress SYN on plexus-worker
- PASS | Tagged frames are not reported | scripts/e2e --fresh on dceeb7a, frames.py on client-a's veth | no flow for the SYN behind 802.1Q tag 100 from 192.0.2.1:40003
- PASS | A stalled follower is disconnected | cargo test: a_stalled_follower_is_disconnected (deadline 200 ms in the test) | the follower that stopped reading ended with TimedOut while 3,000 flows arrived; the other follower then received all 3,000 and one more
- PASS | Lost events reach the metric within seconds | scripts/e2e --fresh on dceeb7a | 8,000 new flows while plexus-worker's agent was paused: plexus_flow_events_lost_total 0 -> 2539, 26 ms after it resumed
- PASS | Warnings about lost events are limited | cargo test: warnings_about_lost_events_are_limited | losses at 1, 2 and 3 s all counted at once; warnings at 1 s (5) and 31 s (the 5 since), none at 30 s or 70 s
