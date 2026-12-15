//! The cluster objects network policies and the Service balancer depend on, kept in caches
//! that Kubernetes watches fill: pods, namespaces and network policies with policy on, and
//! Services and endpoint slices. Every change wakes the datapath, which recomputes the policy
//! maps from a snapshot; Service and endpoint slice changes also wake the balancer and the BGP
//! announcements.

use std::collections::{BTreeMap, HashMap};
use std::fmt::Debug;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use futures::StreamExt;
use k8s_openapi::api::core::v1::{Namespace, Pod, Service};
use k8s_openapi::api::discovery::v1::EndpointSlice;
use k8s_openapi::api::networking::v1::NetworkPolicy;
use kube::runtime::reflector::{self, ObjectRef, Store};
use kube::runtime::{WatchStreamExt, watcher};
use kube::{Api, Client, Resource, ResourceExt};
use serde::de::DeserializeOwned;
use tokio::sync::Notify;
use tracing::warn;

use crate::{policy, services};

/// The label that ties an endpoint slice to its Service.
const SERVICE_NAME: &str = "kubernetes.io/service-name";

/// The caches, filled by watches running in the background.
#[derive(Clone)]
pub struct Caches {
    /// Pods, namespaces and network policies: watched with policy on.
    pods: Option<Store<Pod>>,
    namespaces: Option<Store<Namespace>>,
    policies: Option<Store<NetworkPolicy>>,
    services: Store<Service>,
    slices: Store<EndpointSlice>,
    /// How many watches have listed everything once.
    synced: Arc<AtomicUsize>,
    /// How many watches run.
    watches: usize,
    /// Notified on every change once a watch is synced.
    pub changed: Arc<Notify>,
    /// Notified on every change to Services and endpoint slices once their watch is synced.
    pub services_changed: Arc<Notify>,
    /// The same, for the BGP announcements.
    pub announcements_changed: Arc<Notify>,
}

impl Debug for Caches {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Caches")
            .field("synced", &self.synced.load(Ordering::Relaxed))
            .field("watches", &self.watches)
            .finish_non_exhaustive()
    }
}

impl Caches {
    /// Starts the watches: Services and endpoint slices, and with `policy` pods, namespaces
    /// and network policies.
    #[must_use]
    pub fn start(client: &Client, policy: bool) -> Self {
        let synced = Arc::new(AtomicUsize::new(0));
        let changed = Arc::new(Notify::new());
        let services_changed = Arc::new(Notify::new());
        let announcements_changed = Arc::new(Notify::new());
        let watch = |kind, notify: Vec<&Arc<Notify>>| {
            let notify = notify.into_iter().map(Arc::clone).collect();
            (Arc::clone(&synced), notify, kind)
        };
        let policy_watch = |kind| watch(kind, vec![&changed]);
        let service_watch = |kind| {
            watch(
                kind,
                vec![&changed, &services_changed, &announcements_changed],
            )
        };
        Self {
            pods: policy.then(|| spawn(Api::all(client.clone()), policy_watch("pods"))),
            namespaces: policy.then(|| spawn(Api::all(client.clone()), policy_watch("namespaces"))),
            policies: policy
                .then(|| spawn(Api::all(client.clone()), policy_watch("network policies"))),
            services: spawn(Api::all(client.clone()), service_watch("services")),
            slices: spawn(Api::all(client.clone()), service_watch("endpoint slices")),
            synced,
            watches: if policy { 5 } else { 2 },
            changed,
            services_changed,
            announcements_changed,
        }
    }

    /// Whether every watch has listed everything once.
    #[must_use]
    pub fn synced(&self) -> bool {
        self.synced.load(Ordering::Acquire) >= self.watches
    }

    /// Whether the pod is in the cache.
    #[must_use]
    pub fn has_pod(&self, namespace: &str, name: &str) -> bool {
        self.pods
            .as_ref()
            .is_some_and(|pods| pods.get(&ObjectRef::new(name).within(namespace)).is_some())
    }

    /// Endpoint slices by the namespace and name of their Service.
    fn slices_by_service(&self) -> HashMap<(String, String), Vec<Arc<EndpointSlice>>> {
        let mut slices: HashMap<(String, String), Vec<Arc<EndpointSlice>>> = HashMap::new();
        for slice in self.slices.state() {
            let service = slice.labels().get(SERVICE_NAME).cloned();
            if let (Some(namespace), Some(service)) = (slice.namespace(), service) {
                slices.entry((namespace, service)).or_default().push(slice);
            }
        }
        slices
    }

    /// Converts every Service with its own endpoint slices.
    fn convert<T>(&self, convert: impl Fn(&Service, &[&EndpointSlice]) -> Option<T>) -> Vec<T> {
        let slices = self.slices_by_service();
        self.services
            .state()
            .iter()
            .filter_map(|s| {
                let key = (s.namespace()?, s.name_any());
                let own: Vec<&EndpointSlice> = slices
                    .get(&key)
                    .into_iter()
                    .flatten()
                    .map(AsRef::as_ref)
                    .collect();
                convert(s, &own)
            })
            .collect()
    }

    /// The cluster as policies see it. Empty but for Services without policy.
    #[must_use]
    pub fn snapshot(&self) -> policy::Cluster {
        policy::Cluster {
            pods: self
                .pods
                .iter()
                .flat_map(Store::state)
                .filter_map(|p| policy::Pod::from_k8s(&p))
                .collect(),
            namespaces: self
                .namespaces
                .iter()
                .flat_map(Store::state)
                .map(|n| (n.name_any(), n.labels().clone()))
                .collect::<BTreeMap<_, _>>(),
            policies: self
                .policies
                .iter()
                .flat_map(Store::state)
                .filter_map(|p| policy::Policy::from_k8s(&p))
                .collect(),
            services: self.convert(policy::Service::from_k8s),
        }
    }

    /// The Services as the balancer sees them.
    #[must_use]
    pub fn balanced_services(&self) -> Vec<services::Service> {
        self.convert(services::Service::from_k8s)
    }
}

/// Starts a watch that fills a cache, counts itself synced after its first full list and
/// notifies every change after that.
fn spawn<K>(
    api: Api<K>,
    (synced, changed, kind): (Arc<AtomicUsize>, Vec<Arc<Notify>>, &'static str),
) -> Store<K>
where
    K: Resource<DynamicType = ()> + Clone + Debug + DeserializeOwned + Send + Sync + 'static,
{
    let (reader, writer) = reflector::store();
    let events = watcher(api, watcher::Config::default())
        .modify(|object: &mut K| {
            // Only labels, specs and statuses matter here.
            object.meta_mut().managed_fields = None;
            object.meta_mut().annotations = None;
        })
        .default_backoff()
        .reflect(writer);
    tokio::spawn(async move {
        let mut events = std::pin::pin!(events);
        let mut ready = false;
        while let Some(event) = events.next().await {
            match event {
                Ok(watcher::Event::InitDone) => {
                    if !ready {
                        ready = true;
                        synced.fetch_add(1, Ordering::AcqRel);
                    }
                    for notify in &changed {
                        notify.notify_one();
                    }
                }
                Ok(watcher::Event::Apply(_) | watcher::Event::Delete(_)) if ready => {
                    for notify in &changed {
                        notify.notify_one();
                    }
                }
                Ok(_) => {}
                Err(e) => warn!(error = %e, kind, "watch failed; retrying"),
            }
        }
        warn!(kind, "watch ended");
    });
    reader
}
