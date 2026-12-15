//! Prometheus metrics. Prometheus pulls: it fetches `/metrics` from every agent on a
//! schedule, and the agent only keeps counters and gauges in memory and renders them as text
//! on request (`OpenMetrics` format). `/healthz` answers for simple probes and load balancers.

use std::convert::Infallible;
use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Duration;

use bytes::Bytes;
use http_body_util::Full;
use hyper::body::Incoming;
use hyper::server::conn::http1;
use hyper::service::service_fn;
use hyper::{Method, Request, Response, StatusCode};
use hyper_util::rt::TokioIo;
use prometheus_client::encoding::EncodeLabelSet;
use prometheus_client::metrics::counter::Counter;
use prometheus_client::metrics::family::Family;
use prometheus_client::metrics::gauge::Gauge;
use prometheus_client::metrics::histogram::{Histogram, exponential_buckets};
use prometheus_client::registry::Registry;
use tokio::net::TcpListener;
use tracing::debug;

/// Labels of a plugin request.
#[derive(Debug, Clone, Hash, PartialEq, Eq, EncodeLabelSet)]
pub struct RequestLabels {
    /// `allocate`, `release`, `lookup`, `status`, `gc`, `inventory`, `observe` or `attach`.
    pub op: String,
    /// `ok`, or the error kind (`exhausted`, `invalid`, `internal`, `unavailable`).
    pub result: String,
}

/// Labels naming one operation.
#[derive(Debug, Clone, Hash, PartialEq, Eq, EncodeLabelSet)]
pub struct OpLabels {
    /// The operation.
    pub op: String,
}

/// Labels of a background sync.
#[derive(Debug, Clone, Hash, PartialEq, Eq, EncodeLabelSet)]
pub struct ResultLabels {
    /// `ok` or `error`.
    pub result: String,
}

/// Labels naming a direction of traffic, seen from the pod.
#[derive(Debug, Clone, Hash, PartialEq, Eq, EncodeLabelSet)]
pub struct DirectionLabels {
    /// `egress` (the pod sends) or `ingress` (the pod receives).
    pub direction: String,
}

/// Labels naming a BGP peer.
#[derive(Debug, Clone, Hash, PartialEq, Eq, EncodeLabelSet)]
pub struct PeerLabels {
    /// The peer's address and port.
    pub peer: String,
}

/// Labels of the build information metric.
#[derive(Debug, Clone, Hash, PartialEq, Eq, EncodeLabelSet)]
pub struct BuildLabels {
    /// The plexus version.
    pub version: String,
}

type HistogramFamily = Family<OpLabels, Histogram, fn() -> Histogram>;

/// Every metric the agent exports.
#[derive(Debug)]
pub struct Metrics {
    /// Plugin requests by operation and result.
    pub requests: Family<RequestLabels, Counter>,
    /// Time to answer plugin requests, by operation.
    pub request_seconds: HistogramFamily,
    /// Addresses the node's pod CIDR can hand out.
    pub ipam_capacity: Gauge,
    /// Addresses held by pods.
    pub ipam_allocated: Gauge,
    /// Routes to other nodes' pod CIDRs.
    pub node_routes: Gauge,
    /// WireGuard peers configured: other nodes that published a key.
    pub wireguard_peers: Gauge,
    /// 1 for each BGP peer whose session is established, 0 for the others.
    pub bgp_session_up: Family<PeerLabels, Gauge>,
    /// Route syncs by result.
    pub route_syncs: Family<ResultLabels, Counter>,
    /// Masquerade rule syncs by result.
    pub masquerade_syncs: Family<ResultLabels, Counter>,
    /// 1 while the flow observer runs, 0 when it is off or unavailable.
    pub flow_observer_up: Gauge,
    /// Pod interfaces the flow observer is attached to.
    pub flow_interfaces: Gauge,
    /// Flow events read from the kernel.
    pub flow_events: Counter,
    /// Flow events the kernel dropped because the ring buffer was full.
    pub flow_events_lost: Counter,
    /// Policy syncs by result.
    pub policy_syncs: Family<ResultLabels, Counter>,
    /// Pods on the node isolated for each direction.
    pub policy_isolated: Family<DirectionLabels, Gauge>,
    /// Entries in the policy rule map.
    pub policy_rules: Gauge,
    /// Packets the policy dropped, by direction.
    pub policy_drops: Family<DirectionLabels, Counter>,
    /// Service balancer syncs by result.
    pub service_syncs: Family<ResultLabels, Counter>,
    /// Frontends in the Service maps.
    pub service_frontends: Gauge,
    /// Entries in the Service backend sets.
    pub service_backends: Gauge,
    /// Node interfaces with the Service programs.
    pub service_interfaces: Gauge,
    /// Node interfaces the Service programs could not be attached to at the last sync.
    pub service_interfaces_failed: Gauge,
    /// Frontends from outside left out because their port receives masqueraded replies.
    pub service_frontends_refused: Gauge,
}

/// The build information metric: the version as a label, always 1.
fn build_info() -> Family<BuildLabels, Gauge> {
    let build = Family::<BuildLabels, Gauge>::default();
    build
        .get_or_create(&BuildLabels {
            version: env!("CARGO_PKG_VERSION").into(),
        })
        .set(1);
    build
}

impl Metrics {
    /// Creates the metrics and registers them under the `plexus` prefix.
    pub fn register(registry: &mut Registry) -> Self {
        let metrics = Self {
            requests: Family::default(),
            request_seconds: Family::new_with_constructor(|| {
                Histogram::new(exponential_buckets(0.0005, 2.0, 14))
            }),
            ipam_capacity: Gauge::default(),
            ipam_allocated: Gauge::default(),
            node_routes: Gauge::default(),
            wireguard_peers: Gauge::default(),
            bgp_session_up: Family::default(),
            route_syncs: Family::default(),
            masquerade_syncs: Family::default(),
            flow_observer_up: Gauge::default(),
            flow_interfaces: Gauge::default(),
            flow_events: Counter::default(),
            flow_events_lost: Counter::default(),
            policy_syncs: Family::default(),
            policy_isolated: Family::default(),
            policy_rules: Gauge::default(),
            policy_drops: Family::default(),
            service_syncs: Family::default(),
            service_frontends: Gauge::default(),
            service_backends: Gauge::default(),
            service_interfaces: Gauge::default(),
            service_interfaces_failed: Gauge::default(),
            service_frontends_refused: Gauge::default(),
        };
        let r = registry.sub_registry_with_prefix("plexus");
        r.register("build_info", "plexus version (always 1)", build_info());
        r.register(
            "agent_requests",
            "Plugin requests by operation and result",
            metrics.requests.clone(),
        );
        r.register(
            "agent_request_duration_seconds",
            "Time to answer plugin requests",
            metrics.request_seconds.clone(),
        );
        r.register(
            "ipam_capacity_addresses",
            "Addresses the node's pod CIDR can hand out",
            metrics.ipam_capacity.clone(),
        );
        r.register(
            "ipam_allocated_addresses",
            "Addresses held by pods",
            metrics.ipam_allocated.clone(),
        );
        r.register(
            "node_routes",
            "Routes to other nodes' pod CIDRs",
            metrics.node_routes.clone(),
        );
        r.register(
            "wireguard_peers",
            "WireGuard peers configured: other nodes that published a key",
            metrics.wireguard_peers.clone(),
        );
        r.register(
            "bgp_session_up",
            "1 for each BGP peer whose session is established",
            metrics.bgp_session_up.clone(),
        );
        r.register(
            "route_syncs",
            "Route syncs by result",
            metrics.route_syncs.clone(),
        );
        r.register(
            "masquerade_syncs",
            "Masquerade rule syncs by result",
            metrics.masquerade_syncs.clone(),
        );
        r.register(
            "flow_observer_up",
            "1 while the flow observer runs",
            metrics.flow_observer_up.clone(),
        );
        r.register(
            "flow_interfaces",
            "Pod interfaces the flow observer is attached to",
            metrics.flow_interfaces.clone(),
        );
        r.register(
            "flow_events",
            "Flow events read from the kernel",
            metrics.flow_events.clone(),
        );
        r.register(
            "flow_events_lost",
            "Flow events dropped because the ring buffer was full",
            metrics.flow_events_lost.clone(),
        );
        metrics.register_policy(r);
        metrics.register_services(r);
        metrics
    }

    fn register_services(&self, r: &mut Registry) {
        r.register(
            "service_syncs",
            "Service balancer syncs by result",
            self.service_syncs.clone(),
        );
        r.register(
            "service_frontends",
            "Addresses, ports and protocols the node balances Services on, per scope",
            self.service_frontends.clone(),
        );
        r.register(
            "service_backends",
            "Entries in the node's Service backend sets",
            self.service_backends.clone(),
        );
        r.register(
            "service_interfaces",
            "Node interfaces with the Service programs",
            self.service_interfaces.clone(),
        );
        r.register(
            "service_interfaces_failed",
            "Node interfaces the Service programs could not be attached to; the node is unavailable meanwhile",
            self.service_interfaces_failed.clone(),
        );
        r.register(
            "service_frontends_refused",
            "Frontends from outside not served because masqueraded replies use their port on a node address",
            self.service_frontends_refused.clone(),
        );
    }

    /// Records one Service balancer sync.
    pub fn service_sync(&self, ok: bool) {
        Self::sync(&self.service_syncs, ok);
    }

    /// Records what the Service maps hold.
    pub fn service_state(&self, frontends: usize, backends: usize) {
        self.service_frontends.set(gauge(frontends));
        self.service_backends.set(gauge(backends));
    }

    /// Records the node interfaces with the Service programs and those without.
    pub fn service_interfaces(&self, attached: usize, failed: usize) {
        self.service_interfaces.set(gauge(attached));
        self.service_interfaces_failed.set(gauge(failed));
    }

    /// Records the frontends from outside left out.
    pub fn service_refused(&self, refused: usize) {
        self.service_frontends_refused.set(gauge(refused));
    }

    fn register_policy(&self, r: &mut Registry) {
        r.register(
            "policy_syncs",
            "Network policy syncs by result",
            self.policy_syncs.clone(),
        );
        r.register(
            "policy_isolated_pods",
            "Pods on the node isolated by network policies, by direction",
            self.policy_isolated.clone(),
        );
        r.register(
            "policy_rules",
            "Entries in the network policy rule map",
            self.policy_rules.clone(),
        );
        r.register(
            "policy_drops",
            "Packets network policies dropped, by direction",
            self.policy_drops.clone(),
        );
    }

    /// Records one policy sync.
    pub fn policy_sync(&self, ok: bool) {
        Self::sync(&self.policy_syncs, ok);
    }

    /// Records what the policy maps hold.
    pub fn policy_state(&self, egress: usize, ingress: usize, rules: usize) {
        for (direction, count) in [("egress", egress), ("ingress", ingress)] {
            self.policy_isolated
                .get_or_create(&DirectionLabels {
                    direction: direction.into(),
                })
                .set(gauge(count));
        }
        self.policy_rules.set(gauge(rules));
    }

    /// Adds packets the policy dropped.
    pub fn policy_drops(&self, egress: u64, ingress: u64) {
        for (direction, count) in [("egress", egress), ("ingress", ingress)] {
            self.policy_drops
                .get_or_create(&DirectionLabels {
                    direction: direction.into(),
                })
                .inc_by(count);
        }
    }

    /// Records one plugin request.
    pub fn request(&self, op: &str, result: &str, took: Duration) {
        self.requests
            .get_or_create(&RequestLabels {
                op: op.into(),
                result: result.into(),
            })
            .inc();
        self.request_seconds
            .get_or_create(&OpLabels { op: op.into() })
            .observe(took.as_secs_f64());
    }

    /// Records one background sync.
    pub fn sync(family: &Family<ResultLabels, Counter>, ok: bool) {
        family
            .get_or_create(&ResultLabels {
                result: if ok { "ok" } else { "error" }.into(),
            })
            .inc();
    }
}

/// A count as a gauge value.
fn gauge(count: usize) -> i64 {
    i64::try_from(count).unwrap_or(i64::MAX)
}

/// Renders the registry in the `OpenMetrics` text format.
#[must_use]
pub fn render(registry: &Registry) -> String {
    let mut out = String::new();
    // Writing into a String cannot fail.
    let _ = prometheus_client::encoding::text::encode(&mut out, registry);
    out
}

/// Serves `/metrics` and `/healthz` on `addr` until the listener fails.
///
/// # Errors
///
/// Returns the bind or accept error that stopped the server.
pub async fn serve(addr: SocketAddr, registry: Arc<Registry>) -> std::io::Result<()> {
    let listener = TcpListener::bind(addr).await?;
    loop {
        let (stream, _) = listener.accept().await?;
        let registry = Arc::clone(&registry);
        tokio::spawn(async move {
            let service = service_fn(move |request: Request<Incoming>| {
                let response = respond(&request, &registry);
                async move { Ok::<_, Infallible>(response) }
            });
            if let Err(e) = http1::Builder::new()
                .serve_connection(TokioIo::new(stream), service)
                .await
            {
                debug!(error = %e, "metrics connection ended");
            }
        });
    }
}

fn respond(request: &Request<Incoming>, registry: &Registry) -> Response<Full<Bytes>> {
    let (status, content_type, body) = match (request.method(), request.uri().path()) {
        (&Method::GET, "/metrics") => (
            StatusCode::OK,
            "application/openmetrics-text; version=1.0.0; charset=utf-8",
            render(registry),
        ),
        (&Method::GET, "/healthz") => (StatusCode::OK, "text/plain", "ok\n".into()),
        _ => (StatusCode::NOT_FOUND, "text/plain", "not found\n".into()),
    };
    let mut response = Response::new(Full::new(Bytes::from(body)));
    *response.status_mut() = status;
    if let Ok(value) = content_type.parse() {
        response
            .headers_mut()
            .insert(hyper::header::CONTENT_TYPE, value);
    }
    response
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn metrics_render_with_the_plexus_prefix() {
        let mut registry = Registry::default();
        let metrics = Metrics::register(&mut registry);
        metrics.request("allocate", "ok", Duration::from_millis(3));
        metrics.ipam_capacity.set(253);
        Metrics::sync(&metrics.route_syncs, false);
        let text = render(&registry);
        assert!(
            text.contains(r#"plexus_agent_requests_total{op="allocate",result="ok"} 1"#),
            "{text}"
        );
        assert!(
            text.contains("plexus_ipam_capacity_addresses 253"),
            "{text}"
        );
        assert!(
            text.contains(r#"plexus_route_syncs_total{result="error"} 1"#),
            "{text}"
        );
        assert!(
            text.contains(&format!(
                r#"plexus_build_info{{version="{}"}} 1"#,
                env!("CARGO_PKG_VERSION")
            )),
            "{text}"
        );
        assert!(
            text.contains("plexus_agent_request_duration_seconds_bucket"),
            "{text}"
        );
        metrics.flow_events.inc_by(3);
        let text = render(&registry);
        for want in [
            "plexus_flow_observer_up 0",
            "plexus_flow_interfaces 0",
            "plexus_flow_events_total 3",
            "plexus_flow_events_lost_total 0",
        ] {
            assert!(text.contains(want), "{want}: {text}");
        }
        metrics.policy_sync(true);
        metrics.policy_state(0, 1, 12);
        metrics.policy_drops(0, 4);
        let text = render(&registry);
        for want in [
            r#"plexus_policy_syncs_total{result="ok"} 1"#,
            r#"plexus_policy_isolated_pods{direction="ingress"} 1"#,
            "plexus_policy_rules 12",
            r#"plexus_policy_drops_total{direction="ingress"} 4"#,
        ] {
            assert!(text.contains(want), "{want}: {text}");
        }
        metrics.service_sync(true);
        metrics.service_state(7, 5);
        metrics.service_interfaces(2, 1);
        metrics.service_refused(3);
        let text = render(&registry);
        for want in [
            r#"plexus_service_syncs_total{result="ok"} 1"#,
            "plexus_service_frontends 7",
            "plexus_service_backends 5",
            "plexus_service_interfaces 2",
            "plexus_service_interfaces_failed 1",
            "plexus_service_frontends_refused 3",
        ] {
            assert!(text.contains(want), "{want}: {text}");
        }
        assert!(text.ends_with("# EOF\n"));
    }
}
