//! How a phone reaches this machine (spec 2-web § 1): Tailscale Serve over HTTPS, or an SSH
//! tunnel. tmrw only reads: it asks the `tailscale` CLI for the name of the machine and for what it
//! serves, and tells the user the command to run. The public Funnel is accepted only for a `/share`
//! link, which `/share` publishes on its own port.

use serde_json::Value;
use tmrw_web_types::{Access, AccessState};
use tokio::process::Command;

use crate::devices::qr_svg;

const INSTALL_URL: &str = "https://tailscale.com/download";

/// Header that Tailscale adds to a request coming through its public Funnel.
pub(crate) const FUNNEL_HEADER: &str = "tailscale-funnel-request";

/// The MagicDNS name of this machine, when Tailscale is running and online.
pub(crate) async fn dns_name() -> Option<String> {
    let status = tailscale(&["status", "--json"]).await?;
    parse_dns_name(&status)
}

/// The HTTPS address Tailscale Serve gives this port, when it serves it: the one a phone reaches.
pub async fn served_url(port: u16) -> Option<String> {
    let name = dns_name().await?;
    let serve = tailscale(&["serve", "status", "--json"]).await?;
    parse_serve(&serve, &name, port)
        .0
        .then(|| format!("https://{name}"))
}

/// What the phone can use right now, for the port the server listens on.
pub(crate) async fn detect(port: u16) -> Access {
    let ssh_command = format!("ssh -L {port}:127.0.0.1:{port} <host>");
    let serve_command = format!("tailscale serve --bg http://127.0.0.1:{port}");
    let Some(name) = dns_name().await else {
        return Access {
            state: AccessState::Absent,
            url: None,
            qr_svg: None,
            serve_command,
            ssh_command,
            install_url: INSTALL_URL.to_owned(),
            funnel: false,
        };
    };
    let serve = tailscale(&["serve", "status", "--json"]).await;
    let (served, funnel) = serve
        .as_ref()
        .map_or((false, false), |serve| parse_serve(serve, &name, port));
    let url = served.then(|| format!("https://{name}"));
    Access {
        state: if served {
            AccessState::Served
        } else {
            AccessState::NotServed
        },
        qr_svg: url.as_deref().map(qr_svg),
        url,
        serve_command,
        ssh_command,
        install_url: INSTALL_URL.to_owned(),
        funnel,
    }
}

async fn tailscale(args: &[&str]) -> Option<Value> {
    let output = Command::new("tailscale")
        .args(args)
        .stdin(std::process::Stdio::null())
        .kill_on_drop(true)
        .output()
        .await
        .ok()?;
    if !output.status.success() {
        return None;
    }
    serde_json::from_slice(&output.stdout).ok()
}

/// `Self.DNSName` without its trailing dot, when the backend runs and the machine is online.
fn parse_dns_name(status: &Value) -> Option<String> {
    if status["BackendState"].as_str() != Some("Running") || status["Self"]["Online"] != true {
        return None;
    }
    let name = status["Self"]["DNSName"].as_str()?.trim_end_matches('.');
    (!name.is_empty()).then(|| name.to_ascii_lowercase())
}

/// Whether `serve status` gives this port to the web client on the machine's name, and whether
/// the Funnel opens it there to the Internet. A `/share/<token>` mount is not the client: `/share`
/// publishes its links through a Funnel of its own port, to this same port.
fn parse_serve(serve: &Value, name: &str, port: u16) -> (bool, bool) {
    let target = format!("127.0.0.1:{port}");
    let ours = |host: &str| host.to_ascii_lowercase().starts_with(name);
    let exposes = |host: &str| {
        ours(host)
            && serve["Web"][host]["Handlers"]
                .as_object()
                .is_some_and(|handlers| {
                    handlers.iter().any(|(mount, handler)| {
                        !mount.starts_with("/share/")
                            && handler["Proxy"]
                                .as_str()
                                .is_some_and(|proxy| proxy.contains(&target))
                    })
                })
    };
    let served = serve["Web"]
        .as_object()
        .is_some_and(|hosts| hosts.keys().any(|host| exposes(host)));
    let funnel = serve["AllowFunnel"].as_object().is_some_and(|hosts| {
        hosts
            .iter()
            .any(|(host, on)| on.as_bool() == Some(true) && exposes(host))
    });
    (served, funnel)
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn serve_status_tells_served_and_funnel() {
        let serve = json!({
            "Web": {"box.tail1.ts.net:443": {"Handlers": {"/": {"Proxy": "http://127.0.0.1:7777"}}}},
            "AllowFunnel": {"box.tail1.ts.net:443": true}
        });
        assert_eq!(parse_serve(&serve, "box.tail1.ts.net", 7777), (true, true));
        assert_eq!(
            parse_serve(&serve, "box.tail1.ts.net", 8000),
            (false, false)
        );
        assert_eq!(
            parse_serve(&json!({}), "box.tail1.ts.net", 7777),
            (false, false)
        );
    }

    #[test]
    fn a_share_funnel_on_its_own_port_is_not_the_client_funnel() {
        let serve = json!({
            "Web": {
                "box.tail1.ts.net:443": {"Handlers": {"/": {"Proxy": "http://127.0.0.1:7777"}}},
                "box.tail1.ts.net:8443": {"Handlers": {
                    "/share/abc": {"Proxy": "http://127.0.0.1:7777/share/abc"}
                }}
            },
            "AllowFunnel": {"box.tail1.ts.net:8443": true}
        });
        assert_eq!(parse_serve(&serve, "box.tail1.ts.net", 7777), (true, false));
        let only_share = json!({
            "Web": {"box.tail1.ts.net:8443": {"Handlers": {
                "/share/abc": {"Proxy": "http://127.0.0.1:7777/share/abc"}
            }}},
            "AllowFunnel": {"box.tail1.ts.net:8443": true}
        });
        assert_eq!(
            parse_serve(&only_share, "box.tail1.ts.net", 7777),
            (false, false)
        );
    }

    #[test]
    fn dns_name_needs_a_running_online_backend() {
        let up = json!({"BackendState": "Running", "Self": {"Online": true, "DNSName": "Box.tail1.ts.net."}});
        assert_eq!(parse_dns_name(&up).as_deref(), Some("box.tail1.ts.net"));
        let down = json!({"BackendState": "Stopped", "Self": {"Online": false, "DNSName": "x."}});
        assert_eq!(parse_dns_name(&down), None);
    }
}
