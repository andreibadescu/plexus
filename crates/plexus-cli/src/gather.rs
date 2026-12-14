//! Asking the cluster: the nodes, the agent pods, and each ready agent's inventory, which
//! the agent prints inside its container (`plexus-agent inventory`, the way `kubectl exec`
//! runs it).

use anyhow::Context;
use futures::future::join_all;
use k8s_openapi::api::core::v1::{Node, Pod};
use kube::api::{AttachParams, ListParams};
use kube::{Api, Client};
use plexus_api::Inventory;
use tokio::io::AsyncReadExt;

use crate::view::{Agent, NodeAgent};

/// The label every agent pod carries.
const SELECTOR: &str = "app.kubernetes.io/name=plexus-agent";

/// How long one agent may take to answer, so one stuck node can't hang the CLI.
const EXEC_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(20);

/// Every node with its agent's state, sorted by node name.
///
/// # Errors
///
/// Fails when nodes or pods cannot be listed (connection or permissions).
pub(crate) async fn cluster(client: &Client, namespace: &str) -> anyhow::Result<Vec<NodeAgent>> {
    let nodes = Api::<Node>::all(client.clone())
        .list(&ListParams::default())
        .await
        .context("listing nodes")?;
    let pods: Api<Pod> = Api::namespaced(client.clone(), namespace);
    let agents = pods
        .list(&ListParams::default().labels(SELECTOR))
        .await
        .with_context(|| format!("listing plexus agents in {namespace}"))?;

    let mut result = join_all(nodes.items.iter().map(|node| {
        let name = node.metadata.name.clone().unwrap_or_default();
        // During a rollout a node can briefly have two agent pods: prefer the ready one.
        let on_node: Vec<&Pod> = agents
            .items
            .iter()
            .filter(|p| p.spec.as_ref().and_then(|s| s.node_name.as_deref()) == Some(name.as_str()))
            .collect();
        let pod = on_node
            .iter()
            .find(|p| not_ready(p).is_none())
            .or_else(|| on_node.first())
            .copied();
        let pod_cidr = node.spec.as_ref().and_then(|s| s.pod_cidr.clone());
        let pods = pods.clone();
        let pod = pod.cloned();
        async move {
            let agent = match pod {
                None => Agent::Missing,
                Some(pod) => {
                    if let Some(why) = not_ready(&pod) {
                        Agent::NotReady(why)
                    } else {
                        ask(&pods, pod.metadata.name.as_deref().unwrap_or_default()).await
                    }
                }
            };
            NodeAgent {
                node: name,
                pod_cidr,
                agent,
            }
        }
    }))
    .await;
    result.sort_by(|a, b| a.node.cmp(&b.node));
    Ok(result)
}

/// Why the pod is not ready, or `None` when it is.
fn not_ready(pod: &Pod) -> Option<String> {
    let Some(status) = pod.status.as_ref() else {
        return Some("pending".into());
    };
    let phase = status.phase.clone().unwrap_or_else(|| "Unknown".into());
    if phase != "Running" {
        return Some(phase.to_lowercase());
    }
    let ready = status
        .conditions
        .iter()
        .flatten()
        .any(|c| c.type_ == "Ready" && c.status == "True");
    (!ready).then(|| "running, not ready".into())
}

/// Asks one agent, within [`EXEC_TIMEOUT`].
async fn ask(pods: &Api<Pod>, pod: &str) -> Agent {
    match tokio::time::timeout(EXEC_TIMEOUT, inventory(pods, pod)).await {
        Ok(Ok(inventory)) => Agent::Ready(Box::new(inventory)),
        Ok(Err(e)) => Agent::Unreachable(format!("{e:#}")),
        Err(_) => Agent::Unreachable(format!("no answer within {}s", EXEC_TIMEOUT.as_secs())),
    }
}

async fn inventory(pods: &Api<Pod>, pod: &str) -> anyhow::Result<Inventory> {
    let params = AttachParams::default()
        .container("agent")
        .stdin(false)
        .stdout(true)
        .stderr(true);
    let mut process = pods
        .exec(pod, ["plexus-agent", "inventory"], &params)
        .await
        .with_context(|| format!("running plexus-agent inventory in {pod}"))?;
    let mut stdout = String::new();
    let mut stderr = String::new();
    if let Some(mut out) = process.stdout() {
        out.read_to_string(&mut stdout).await?;
    }
    if let Some(mut err) = process.stderr() {
        err.read_to_string(&mut stderr).await?;
    }
    let status = match process.take_status() {
        Some(status) => status.await,
        None => None,
    };
    process.join().await.ok();
    if let Some(status) = status
        && status.status.as_deref() != Some("Success")
    {
        anyhow::bail!(
            "{}",
            stderr
                .trim()
                .lines()
                .last()
                .unwrap_or("the agent did not answer")
        );
    }
    serde_json::from_str(stdout.trim()).context("decoding the agent's inventory")
}
