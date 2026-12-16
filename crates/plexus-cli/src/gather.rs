//! Asking the cluster: the nodes, the agent pods, and each ready agent's inventory and flows,
//! which the agent prints inside its container (`plexus-agent inventory` and `plexus-agent
//! observe`, the way `kubectl exec` runs them).

use anyhow::Context;
use futures::future::join_all;
use k8s_openapi::api::core::v1::{Node, Pod};
use kube::api::{AttachParams, ListParams};
use kube::{Api, Client};
use plexus_api::{Inventory, ObserveMessage};
use tokio::io::{AsyncBufReadExt, AsyncReadExt};
use tokio::sync::mpsc;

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
        let pod_cidr = node.spec.as_ref().and_then(|s| {
            s.pod_cidrs
                .as_ref()
                .filter(|c| !c.is_empty())
                .map(|c| c.join(","))
                .or_else(|| s.pod_cidr.clone())
        });
        let pods = pods.clone();
        let pod = pod.cloned();
        async move {
            let mut agent_pod = None;
            let agent = match pod {
                None => Agent::Missing,
                Some(pod) => {
                    if let Some(why) = not_ready(&pod) {
                        Agent::NotReady(why)
                    } else {
                        let name = pod.metadata.name.clone().unwrap_or_default();
                        let agent = ask(&pods, &name).await;
                        agent_pod = Some(name);
                        agent
                    }
                }
            };
            NodeAgent {
                node: name,
                pod_cidr,
                agent,
                agent_pod,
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

/// What one agent's flow stream produced.
#[derive(Debug)]
pub(crate) enum FlowUpdate {
    /// A line of the agent's answer.
    Message(String, ObserveMessage),
    /// The stream ended, with the reason if it failed.
    Ended(String, Option<String>),
}

/// Runs `plexus-agent observe` in every ready agent and sends each line it prints, decoded, to
/// `updates`. Without `follow` every agent's stream is limited to [`EXEC_TIMEOUT`].
pub(crate) fn observe(
    client: &Client,
    namespace: &str,
    nodes: &[NodeAgent],
    follow: bool,
    updates: &mpsc::UnboundedSender<FlowUpdate>,
) {
    let pods: Api<Pod> = Api::namespaced(client.clone(), namespace);
    for node in nodes {
        let Some(pod) = node.agent_pod.clone() else {
            continue;
        };
        let (pods, name, updates) = (pods.clone(), node.node.clone(), updates.clone());
        tokio::spawn(async move {
            let stream = stream_flows(&pods, &pod, &name, follow, &updates);
            let failure = if follow {
                stream.await.err()
            } else {
                match tokio::time::timeout(EXEC_TIMEOUT, stream).await {
                    Ok(result) => result.err(),
                    Err(_) => Some(anyhow::anyhow!(
                        "no answer within {}s",
                        EXEC_TIMEOUT.as_secs()
                    )),
                }
            };
            let _ = updates.send(FlowUpdate::Ended(name, failure.map(|e| format!("{e:#}"))));
        });
    }
}

async fn stream_flows(
    pods: &Api<Pod>,
    pod: &str,
    node: &str,
    follow: bool,
    updates: &mpsc::UnboundedSender<FlowUpdate>,
) -> anyhow::Result<()> {
    let params = AttachParams::default()
        .container("agent")
        .stdin(false)
        .stdout(true)
        .stderr(true);
    let command: &[&str] = if follow {
        &["plexus-agent", "observe", "--follow"]
    } else {
        &["plexus-agent", "observe"]
    };
    let mut process = pods
        .exec(pod, command.iter().copied(), &params)
        .await
        .with_context(|| format!("running plexus-agent observe in {pod}"))?;
    let stdout = process.stdout().context("no output from the agent")?;
    let mut lines = tokio::io::BufReader::new(stdout).lines();
    while let Some(line) = lines.next_line().await? {
        if line.trim().is_empty() {
            continue;
        }
        let message = serde_json::from_str(&line).context("decoding the agent's flows")?;
        if updates
            .send(FlowUpdate::Message(node.to_string(), message))
            .is_err()
        {
            return Ok(());
        }
    }
    let mut stderr = String::new();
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
    Ok(())
}
