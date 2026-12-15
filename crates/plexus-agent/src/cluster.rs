//! The cluster objects network policies depend on, kept in caches that Kubernetes watches
//! fill: pods, namespaces, network policies, Services and endpoint slices. Every change
//! wakes the datapath, which recomputes the policy maps from a snapshot.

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

use crate::policy;

/// The label that ties an endpoint slice to its Service.
const SERVICE_NAME: &str = "kubernetes.io/service-name";

/// The caches, filled by watches running in the background.
#[derive(Clone)]
pub struct Caches {
    pods: Store<Pod>,
    namespaces: Store<Namespace>,
    policies: Store<NetworkPolicy>,
    services: Store<Service>,
    slices: Store<EndpointSlice>,
    /// How many watches have listed everything once.
    synced: Arc<AtomicUsize>,
    /// Notified on every change once a watch is synced.
    pub changed: Arc<Notify>,
}

impl Debug for Caches {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Caches")
            .field("synced", &self.synced.load(Ordering::Relaxed))
            .finish_non_exhaustive()
    }
}

const WATCHES: usize = 5;

impl Caches {
    /// Starts the watches.
    #[must_use]
    pub fn start(client: &Client) -> Self {
        let synced = Arc::new(AtomicUsize::new(0));
        let changed = Arc::new(Notify::new());
        let watch = |kind| (Arc::clone(&synced), Arc::clone(&changed), kind);
        Self {
            pods: spawn(Api::all(client.clone()), watch("pods")),
            namespaces: spawn(Api::all(client.clone()), watch("namespaces")),
            policies: spawn(Api::all(client.clone()), watch("network policies")),
            services: spawn(Api::all(client.clone()), watch("services")),
            slices: spawn(Api::all(client.clone()), watch("endpoint slices")),
            synced,
            changed,
        }
    }

    /// Whether every watch has listed everything once.
    #[must_use]
    pub fn synced(&self) -> bool {
        self.synced.load(Ordering::Acquire) >= WATCHES
    }

    /// Whether the pod is in the cache.
    #[must_use]
    pub fn has_pod(&self, namespace: &str, name: &str) -> bool {
        self.pods
            .get(&ObjectRef::new(name).within(namespace))
            .is_some()
    }

    /// The cluster as policies see it.
    #[must_use]
    pub fn snapshot(&self) -> policy::Cluster {
        let mut slices: HashMap<(String, String), Vec<Arc<EndpointSlice>>> = HashMap::new();
        for slice in self.slices.state() {
            let service = slice.labels().get(SERVICE_NAME).cloned();
            if let (Some(namespace), Some(service)) = (slice.namespace(), service) {
                slices.entry((namespace, service)).or_default().push(slice);
            }
        }
        policy::Cluster {
            pods: self
                .pods
                .state()
                .iter()
                .filter_map(|p| policy::Pod::from_k8s(p))
                .collect(),
            namespaces: self
                .namespaces
                .state()
                .iter()
                .map(|n| (n.name_any(), n.labels().clone()))
                .collect::<BTreeMap<_, _>>(),
            policies: self
                .policies
                .state()
                .iter()
                .filter_map(|p| policy::Policy::from_k8s(p))
                .collect(),
            services: self
                .services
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
                    policy::Service::from_k8s(s, &own)
                })
                .collect(),
        }
    }
}

/// Starts a watch that fills a cache, counts itself synced after its first full list and
/// notifies every change after that.
fn spawn<K>(
    api: Api<K>,
    (synced, changed, kind): (Arc<AtomicUsize>, Arc<Notify>, &'static str),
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
                    changed.notify_one();
                }
                Ok(watcher::Event::Apply(_) | watcher::Event::Delete(_)) if ready => {
                    changed.notify_one();
                }
                Ok(_) => {}
                Err(e) => warn!(error = %e, kind, "watch failed; retrying"),
            }
        }
        warn!(kind, "watch ended");
    });
    reader
}
