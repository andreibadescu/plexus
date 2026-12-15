//! The plexus node agent. One runs on every node (a `DaemonSet`). It owns the node's pod
//! addresses, answers the CNI plugin over a unix socket, routes to the other nodes' pod
//! CIDRs, masquerades traffic leaving the cluster, installs the plugin and its configuration,
//! and observes the pods' flows with eBPF.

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
pub mod policy;
pub mod routes;
pub mod server;
pub mod state;
