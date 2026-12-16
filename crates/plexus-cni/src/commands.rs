//! The CNI commands that change or inspect pod networking.

use std::net::IpAddr;
use std::path::Path;
use std::time::Duration;

use plexus_api::{Attachment, ClientError, ErrorKind, Request, Response};
use serde::Serialize;

use crate::conf::{Env, Names, NetConf};
use crate::datapath::{self, Setup, Wired};
use crate::{CniError, ErrorCode, to_json};

/// How long to wait for the agent.
const TIMEOUT: Duration = Duration::from_secs(30);

/// ADD: reserve an address, wire the pod and wait until the agent has attached the datapath
/// with the pod's network policies. Undoes everything on failure.
///
/// # Errors
///
/// Returns a CNI error describing the failed step.
pub fn add(env: &Env, conf: &NetConf) -> Result<String, CniError> {
    let attachment = env.attachment()?;
    let netns = env.netns()?;
    let (ip, gateway, ip6) = match agent(
        conf,
        &Request::Allocate {
            attachment: attachment.clone(),
            pod: env.pod(),
        },
    )? {
        Response::Allocated {
            ip,
            gateway,
            ip6,
            gateway6,
        } => (
            ip,
            gateway,
            ip6.map(|a| (a, gateway6.unwrap_or(plexus_api::GATEWAY6))),
        ),
        other => return Err(unexpected(&other)),
    };
    let names = Names::new(&attachment);
    let setup = Setup {
        netns: Path::new(netns),
        ifname: &attachment.ifname,
        names: &names,
        ip,
        gateway,
        ip6,
        mtu: conf.mtu,
    };
    let wired = match datapath::setup(&setup) {
        Ok(wired) => wired,
        Err(e) => {
            undo(conf, &names, attachment);
            return Err(CniError::new(ErrorCode::Datapath, "wiring the pod failed")
                .with_details(e.to_string()));
        }
    };
    // The pod's containers start after ADD returns, so they never run without their policies.
    match agent(
        conf,
        &Request::Attach {
            attachment: attachment.clone(),
        },
    ) {
        Ok(Response::Attached) => to_json(&AddResult::new(conf, &setup, &wired)),
        Ok(other) => {
            undo(conf, &names, attachment);
            Err(unexpected(&other))
        }
        Err(e) => {
            undo(conf, &names, attachment);
            Err(e)
        }
    }
}

/// Removes the interfaces and frees the address of a failed ADD. Best effort: the runtime
/// calls DEL after a failed ADD, which repeats both steps.
fn undo(conf: &NetConf, names: &Names, attachment: Attachment) {
    let _ = datapath::teardown(names);
    let _ = agent(conf, &Request::Release { attachment });
}

/// DEL: unwire the pod and free its address. Repeating it is harmless.
///
/// # Errors
///
/// Returns a CNI error if the interfaces cannot be deleted or the agent cannot be reached;
/// the runtime retries.
pub fn del(env: &Env, conf: &NetConf) -> Result<(), CniError> {
    let attachment = env.attachment()?;
    datapath::teardown(&Names::new(&attachment)).map_err(|e| {
        CniError::new(ErrorCode::Datapath, "removing the pod interfaces failed")
            .with_details(e.to_string())
    })?;
    match agent(conf, &Request::Release { attachment })? {
        Response::Released => Ok(()),
        other => Err(unexpected(&other)),
    }
}

/// CHECK: verify the pod still has its address and interfaces.
///
/// # Errors
///
/// Returns a CNI error naming what is missing.
pub fn check(env: &Env, conf: &NetConf) -> Result<(), CniError> {
    let attachment = env.attachment()?;
    let netns = env.netns()?;
    let (ip, ip6) = match agent(
        conf,
        &Request::Lookup {
            attachment: attachment.clone(),
        },
    )? {
        Response::Found { ip: Some(ip), ip6 } => (ip, ip6),
        Response::Found { ip: None, .. } => {
            return Err(CniError::new(
                ErrorCode::UnknownContainer,
                "the agent holds no address for this pod",
            ));
        }
        other => return Err(unexpected(&other)),
    };
    datapath::check(
        &Names::new(&attachment),
        Path::new(netns),
        &attachment.ifname,
        ip,
        ip6,
    )
    .map_err(|e| {
        CniError::new(ErrorCode::Datapath, "the pod's network is broken")
            .with_details(e.to_string())
    })
}

/// STATUS: succeed only if the agent is ready to allocate.
///
/// # Errors
///
/// Returns code 50 when the agent is not available.
pub fn status(conf: &NetConf) -> Result<(), CniError> {
    match agent(conf, &Request::Status) {
        Ok(Response::Ready { .. }) => Ok(()),
        Ok(other) => Err(unexpected(&other)),
        Err(e) if e.code() == ErrorCode::TryAgainLater as u32 => Err(CniError::new(
            ErrorCode::PluginNotAvailable,
            "the plexus agent is not available",
        )
        .with_details(e.message().to_string())),
        Err(e) => Err(e),
    }
}

/// GC: free the addresses and interfaces of attachments the runtime no longer uses.
///
/// # Errors
///
/// Returns a CNI error if the agent cannot be reached.
pub fn gc(conf: &NetConf) -> Result<(), CniError> {
    let valid = conf
        .valid_attachments
        .iter()
        .map(|v| Attachment {
            container_id: v.container_id.clone(),
            ifname: v.ifname.clone(),
        })
        .collect();
    match agent(conf, &Request::Gc { valid })? {
        Response::Collected { released } => {
            for attachment in &released {
                // The interface may already be gone with its pod; the address is what mattered.
                let _ = datapath::teardown(&Names::new(attachment));
            }
            Ok(())
        }
        other => Err(unexpected(&other)),
    }
}

fn agent(conf: &NetConf, request: &Request) -> Result<Response, CniError> {
    match plexus_api::call(&conf.socket(), request, TIMEOUT) {
        Ok(Response::Error { kind, message }) => Err(match kind {
            ErrorKind::Exhausted => CniError::new(ErrorCode::Exhausted, message),
            ErrorKind::Invalid | ErrorKind::Internal => CniError::new(ErrorCode::Agent, message),
            ErrorKind::Unavailable => CniError::new(ErrorCode::TryAgainLater, message),
        }),
        Ok(response) => Ok(response),
        Err(e @ ClientError::Unavailable { .. }) => Err(CniError::new(
            ErrorCode::TryAgainLater,
            "the plexus agent is not running on this node",
        )
        .with_details(e.to_string())),
        Err(e) => Err(
            CniError::new(ErrorCode::Agent, "talking to the plexus agent failed")
                .with_details(e.to_string()),
        ),
    }
}

fn unexpected(response: &Response) -> CniError {
    CniError::new(ErrorCode::Agent, "unexpected answer from the plexus agent")
        .with_details(format!("{response:?}"))
}

/// The ADD result, as the CNI specification defines it.
#[derive(Debug, Serialize)]
struct AddResult {
    #[serde(rename = "cniVersion")]
    cni_version: String,
    interfaces: Vec<Interface>,
    ips: Vec<IpConfig>,
    routes: Vec<Route>,
    dns: Dns,
}

#[derive(Debug, Serialize)]
struct Interface {
    name: String,
    mac: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    sandbox: Option<String>,
}

#[derive(Debug, Serialize)]
struct IpConfig {
    address: String,
    gateway: IpAddr,
    interface: usize,
}

#[derive(Debug, Serialize)]
struct Route {
    dst: &'static str,
    gw: IpAddr,
}

#[derive(Debug, Serialize)]
struct Dns {}

impl AddResult {
    fn new(conf: &NetConf, setup: &Setup<'_>, wired: &Wired) -> Self {
        Self {
            cni_version: conf.cni_version.clone(),
            interfaces: vec![
                Interface {
                    name: setup.names.host.clone(),
                    mac: wired.host_mac.clone(),
                    sandbox: None,
                },
                Interface {
                    name: setup.ifname.to_string(),
                    mac: wired.pod_mac.clone(),
                    sandbox: Some(setup.netns.display().to_string()),
                },
            ],
            ips: std::iter::once(IpConfig {
                address: format!("{}/32", setup.ip),
                gateway: IpAddr::V4(setup.gateway),
                interface: 1,
            })
            .chain(setup.ip6.map(|(ip6, gateway6)| IpConfig {
                address: format!("{ip6}/128"),
                gateway: IpAddr::V6(gateway6),
                interface: 1,
            }))
            .collect(),
            routes: std::iter::once(Route {
                dst: "0.0.0.0/0",
                gw: IpAddr::V4(setup.gateway),
            })
            .chain(setup.ip6.map(|(_, gateway6)| Route {
                dst: "::/0",
                gw: IpAddr::V6(gateway6),
            }))
            .collect(),
            dns: Dns {},
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// An agent that answers every request with `answer`.
    fn fake_agent(name: &str, answer: &'static str) -> (NetConf, std::path::PathBuf) {
        use std::io::{Read, Write};
        let dir = std::env::temp_dir().join(format!("plexus-cni-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let socket = dir.join("agent.sock");
        let listener = std::os::unix::net::UnixListener::bind(&socket).unwrap();
        std::thread::spawn(move || {
            for mut conn in listener.incoming().flatten() {
                let mut request = Vec::new();
                let _ = conn.read_to_end(&mut request);
                let _ = conn.write_all(answer.as_bytes());
            }
        });
        let conf = NetConf::parse(
            format!(
                r#"{{"cniVersion":"1.1.0","socket":"{}"}}"#,
                socket.display()
            )
            .as_bytes(),
        )
        .unwrap();
        (conf, dir)
    }

    #[test]
    fn an_agent_that_cannot_attach_yet_asks_to_retry() {
        let (conf, dir) = fake_agent(
            "unavailable",
            r#"{"result":"error","kind":"unavailable","message":"the datapath is not ready"}"#,
        );
        let attach = Request::Attach {
            attachment: Attachment {
                container_id: "c".into(),
                ifname: "eth0".into(),
            },
        };
        let err = agent(&conf, &attach).unwrap_err();
        assert_eq!(err.code(), ErrorCode::TryAgainLater as u32);
        assert_eq!(err.message(), "the datapath is not ready");
        // STATUS reports an agent that is not ready as unavailable, code 50.
        let err = status(&conf).unwrap_err();
        assert_eq!(err.code(), ErrorCode::PluginNotAvailable as u32);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn add_result_matches_the_cni_format() {
        let conf = NetConf::parse(br#"{"cniVersion":"1.0.0"}"#).unwrap();
        let names = Names {
            host: "plx000000000001".into(),
            temp: "plt000000000001".into(),
        };
        let setup = Setup {
            netns: Path::new("/var/run/netns/cni-1"),
            ifname: "eth0",
            names: &names,
            ip: std::net::Ipv4Addr::new(10, 244, 1, 5),
            gateway: plexus_api::GATEWAY,
            ip6: None,
            mtu: None,
        };
        let wired = Wired {
            host_mac: "02:00:00:00:00:01".into(),
            pod_mac: "02:00:00:00:00:02".into(),
        };
        let json: serde_json::Value =
            serde_json::to_value(AddResult::new(&conf, &setup, &wired)).unwrap();
        assert_eq!(
            json,
            serde_json::json!({
                "cniVersion": "1.0.0",
                "interfaces": [
                    {"name": "plx000000000001", "mac": "02:00:00:00:00:01"},
                    {"name": "eth0", "mac": "02:00:00:00:00:02", "sandbox": "/var/run/netns/cni-1"}
                ],
                "ips": [{"address": "10.244.1.5/32", "gateway": "169.254.1.1", "interface": 1}],
                "routes": [{"dst": "0.0.0.0/0", "gw": "169.254.1.1"}],
                "dns": {}
            })
        );
        // In a dual-stack cluster the IPv6 address follows the IPv4 one.
        let dual = Setup {
            ip6: Some(("fd00:10:244:1::5".parse().unwrap(), plexus_api::GATEWAY6)),
            ..setup
        };
        let json = serde_json::to_value(AddResult::new(&conf, &dual, &wired)).unwrap();
        assert_eq!(
            json["ips"],
            serde_json::json!([
                {"address": "10.244.1.5/32", "gateway": "169.254.1.1", "interface": 1},
                {"address": "fd00:10:244:1::5/128", "gateway": "fe80::1", "interface": 1}
            ])
        );
        assert_eq!(
            json["routes"],
            serde_json::json!([
                {"dst": "0.0.0.0/0", "gw": "169.254.1.1"},
                {"dst": "::/0", "gw": "fe80::1"}
            ])
        );
    }
}
