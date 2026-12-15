<!-- markdownlint-disable-file MD013 -- ./flow reads every task and evidence row as one line. -->
# Tasks: harden the flow observer

## 1. Kernel programs

- [ ] 1.1 `flow.bpf.c`: skip TCP segments whose data offset is below 5; document the untagged-frame limit

## 2. Agent

- [ ] 2.1 `server.rs`: a 10-second deadline on every write to a flow client; unit test with a stalled and an active follower
- [ ] 2.2 `observer.rs`: read the lost-event counter every second; warn at most every 30 seconds; unit tests

## 3. Docs and checks

- [ ] 3.1 Docs: observability, architecture, troubleshooting, README
- [ ] 3.2 E2E: crafted frames on a pod interface (short TCP header, tagged frame, a well-formed SYN) and lost events while the agent is paused

## Evidence
