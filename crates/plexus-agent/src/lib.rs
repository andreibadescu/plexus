//! The plexus node agent. One runs on every node (a `DaemonSet`). It owns the node's pod
//! addresses, answers the CNI plugin over a unix socket, routes to the other nodes' pod
//! CIDRs, natively, through a Geneve overlay or encrypted in WireGuard, masquerades traffic
//! leaving the cluster, installs the plugin and its configuration, enforces network
//! policies, observes the pods' flows and balances Services with eBPF.

pub mod balancer;
pub mod bgp;
pub mod cluster;
pub mod config;
pub mod controller;
pub mod datapath;
pub mod flows;
pub mod install;
pub mod ipam;
pub mod masq;
pub mod metrics;
pub mod observer;
pub mod overlay;
pub mod policy;
pub mod routes;
pub mod server;
pub mod services;
pub mod state;
pub mod wireguard;
