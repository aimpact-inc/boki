//! Opt-in `LAN / Tailnet Direct` route types, safe IP classification, and `/remote/v1/ws`-only
//! desktop listener (default **OFF**).
//!
//! Direct connections reuse the exact same `byok_wire::direct_channel::HostSession` mutual P-256
//! handshake, `PhoneCommitCoordinator`, `sanitize_call_result`, and `8 KiB` dual-priority
//! scheduler as the loopback and Relay transports. Pairing (`/remote/v1/pair`) is strictly
//! rejected with `404` on the Direct listener.

use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

/// Category of an advertised direct-connect address.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum RouteKind {
    Lan,
    Tailnet,
    Ipv6,
}

impl RouteKind {
    pub const fn priority_rank(self) -> u8 {
        match self {
            Self::Tailnet => 0,
            Self::Lan => 1,
            Self::Ipv6 => 2,
        }
    }
}

/// One advertised direct WebSocket candidate (`ws://<addr>/remote/v1/ws`).
#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct DirectRoute {
    pub addr: String,
    pub kind: RouteKind,
}

/// Opt-in configuration for the desktop `LAN / Tailnet Direct` listener (default **OFF**).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct LanDirectConfig {
    pub enabled: bool,
    pub preferred_port: u16,
    /// Optional explicit Tailnet address (`ip:port` or bare `ip`) for userspace Tailscale modes
    /// such as Surge or Loon where no OS utun interface appears in `if-addrs`.
    pub manual_tailnet_addr: Option<String>,
}

/// Classifies an interface IP into `Lan` (RFC1918), `Tailnet` (CGNAT `100.64.0.0/10`), or
/// global unicast `Ipv6`. Loopback, link-local, unspecified, multicast, ULA, and public IPv4
/// return `None`.
pub fn classify_direct_ip(ip: IpAddr) -> Option<RouteKind> {
    match ip {
        IpAddr::V4(v4) => classify_ipv4(v4),
        IpAddr::V6(v6) => classify_ipv6(v6),
    }
}

fn classify_ipv4(v4: Ipv4Addr) -> Option<RouteKind> {
    let [a, b, _, _] = v4.octets();
    if a == 100 && (64..=127).contains(&b) {
        return Some(RouteKind::Tailnet);
    }
    if a == 10 || (a == 172 && (16..=31).contains(&b)) || (a == 192 && b == 168) {
        return Some(RouteKind::Lan);
    }
    None
}

fn classify_ipv6(v6: Ipv6Addr) -> Option<RouteKind> {
    let segs = v6.segments();
    // Global unicast `2000::/3`, excluding documentation range `2001:db8::/32`.
    if (segs[0] & 0xe000) == 0x2000 && !(segs[0] == 0x2001 && segs[1] == 0x0db8) {
        Some(RouteKind::Ipv6)
    } else {
        None
    }
}

/// Parses a `manual_tailnet_addr` (`"ip:port"` or bare `"ip"` combined with `fallback_port`).
pub fn parse_manual_tailnet_addr(raw: &str, fallback_port: u16) -> Option<SocketAddr> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    if let Ok(sock) = trimmed.parse::<SocketAddr>() {
        if sock.port() == 0 || sock.ip().is_unspecified() || sock.ip().is_multicast() {
            return None;
        }
        return Some(sock);
    }
    if fallback_port == 0 {
        return None;
    }
    let ip: IpAddr = trimmed.parse().ok()?;
    if ip.is_unspecified() || ip.is_multicast() {
        return None;
    }
    Some(SocketAddr::new(ip, fallback_port))
}

/// Builds the high-priority `{"__bokiRoutes":[...]}` control frame.
pub fn make_routes_frame(routes: &[DirectRoute]) -> Value {
    json!({ "__bokiRoutes": routes })
}

/// Extracts candidate routes if `value` is a `{"__bokiRoutes":[...]}` control frame.
pub fn parse_routes_frame(value: &Value) -> Option<Vec<DirectRoute>> {
    let obj = value.as_object()?;
    if obj.len() != 1 {
        return None;
    }
    let arr = obj.get("__bokiRoutes")?.as_array()?;
    let mut out = Vec::with_capacity(arr.len());
    for item in arr {
        if let Ok(route) = serde_json::from_value::<DirectRoute>(item.clone())
            && route.addr.parse::<SocketAddr>().is_ok_and(|s| s.port() > 0)
        {
            out.push(route);
        }
    }
    out.sort_by_key(|r| r.kind.priority_rank());
    Some(out)
}

/// Discovers local RFC1918 LAN, Tailscale CGNAT `100.64.0.0/10`, global unicast IPv6, and optional
/// manual Tailnet addresses using safe Rust (`if-addrs`), sorted with `Tailnet` first.
#[cfg(not(any(target_os = "ios", target_os = "android")))]
pub fn discover_direct_routes(port: u16, manual_tailnet_addr: Option<&str>) -> Vec<DirectRoute> {
    let mut seen = std::collections::HashSet::new();
    let mut routes = Vec::new();

    if let Some(raw) = manual_tailnet_addr
        && let Some(sock) = parse_manual_tailnet_addr(raw, port)
        && seen.insert(sock)
    {
        routes.push(DirectRoute {
            addr: sock.to_string(),
            kind: RouteKind::Tailnet,
        });
    }

    if port > 0
        && let Ok(ifaces) = if_addrs::get_if_addrs()
    {
        for iface in ifaces {
            if iface.is_loopback() {
                continue;
            }
            let ip = iface.ip();
            if let Some(kind) = classify_direct_ip(ip) {
                let sock = SocketAddr::new(ip, port);
                if seen.insert(sock) {
                    routes.push(DirectRoute {
                        addr: sock.to_string(),
                        kind,
                    });
                }
            }
        }
    }

    routes.sort_by_key(|r| r.kind.priority_rank());
    routes
}

#[cfg(not(any(target_os = "ios", target_os = "android")))]
mod server {
    use std::io;
    use std::net::{IpAddr, Ipv4Addr, SocketAddr};
    use std::sync::Arc;

    use tokio::io::BufReader;
    use tokio::net::{TcpListener, TcpStream};
    use tokio::sync::watch;

    use super::{DirectRoute, LanDirectConfig, discover_direct_routes};
    use crate::contract::MOBILE_REMOTE_WS_PATH;
    use crate::framing::{check_http_framing, is_upgrade_request, read_http_head};
    use crate::listener::{SharedState, handle_ws_upgrade, write_empty};

    pub(crate) struct LanDirectHandle {
        pub(crate) local_addr: SocketAddr,
        pub(crate) shutdown_tx: watch::Sender<bool>,
        pub(crate) tasks: Vec<tokio::task::JoinHandle<()>>,
    }

    pub(crate) async fn start_lan_direct_listener(
        shared: Arc<SharedState>,
        config: &LanDirectConfig,
    ) -> io::Result<(LanDirectHandle, Vec<DirectRoute>)> {
        let bind_v4 = SocketAddr::new(IpAddr::V4(Ipv4Addr::UNSPECIFIED), config.preferred_port);
        let listener_v4 = TcpListener::bind(bind_v4).await?;
        let local_addr = listener_v4.local_addr()?;
        let routes =
            discover_direct_routes(local_addr.port(), config.manual_tailnet_addr.as_deref());

        let (shutdown_tx, shutdown_rx) = watch::channel(false);
        let mut tasks = Vec::new();
        tasks.push(tokio::spawn(accept_direct_loop(
            listener_v4,
            Arc::clone(&shared),
            shutdown_rx.clone(),
        )));

        // Bind any discovered global unicast IPv6 addresses separately so IPv4 remains unaffected
        // when dual-stack behavior differs across OSes.
        for route in &routes {
            if let Ok(sock) = route.addr.parse::<SocketAddr>()
                && sock.is_ipv6()
                && let Ok(listener_v6) = TcpListener::bind(sock).await
            {
                tasks.push(tokio::spawn(accept_direct_loop(
                    listener_v6,
                    Arc::clone(&shared),
                    shutdown_rx.clone(),
                )));
            }
        }

        Ok((
            LanDirectHandle {
                local_addr,
                shutdown_tx,
                tasks,
            },
            routes,
        ))
    }

    async fn accept_direct_loop(
        listener: TcpListener,
        shared: Arc<SharedState>,
        mut shutdown_rx: watch::Receiver<bool>,
    ) {
        loop {
            tokio::select! {
                biased;
                _ = shutdown_rx.changed() => {
                    if *shutdown_rx.borrow() {
                        break;
                    }
                }
                accepted = listener.accept() => {
                    let Ok((stream, _peer)) = accepted else {
                        break;
                    };
                    let conn_shared = Arc::clone(&shared);
                    let conn_shutdown = shutdown_rx.clone();
                    tokio::spawn(async move {
                        let _ = handle_direct_connection(stream, conn_shared, conn_shutdown).await;
                    });
                }
            }
        }
    }

    /// Serves `/remote/v1/ws` ONLY; rejects `/remote/v1/pair` and every other path with `404`.
    async fn handle_direct_connection(
        stream: TcpStream,
        shared: Arc<SharedState>,
        shutdown_rx: watch::Receiver<bool>,
    ) -> io::Result<()> {
        let mut reader = BufReader::new(stream);
        let head = match tokio::time::timeout(
            shared.config.head_timeout,
            read_http_head(&mut reader, shared.config.max_head_bytes),
        )
        .await
        {
            Ok(Ok(Some(req))) => req,
            Ok(Ok(None)) => return Ok(()),
            Ok(Err(status)) => return write_empty(reader.get_mut(), status, &[]).await,
            Err(_) => return write_empty(reader.get_mut(), 408, &[]).await,
        };

        let upgrade = is_upgrade_request(&head.headers);
        let max_body = if upgrade {
            0
        } else {
            shared.config.max_pair_body_bytes
        };
        let pathname = match check_http_framing(&head, max_body, upgrade) {
            Ok(path) => path,
            Err(status) => return write_empty(reader.get_mut(), status, &[]).await,
        };

        if pathname != MOBILE_REMOTE_WS_PATH {
            return write_empty(reader.get_mut(), 404, &[]).await;
        }
        if head.method != "GET" {
            return write_empty(reader.get_mut(), 405, &[("Allow", "GET")]).await;
        }
        if !upgrade {
            return write_empty(reader.get_mut(), 426, &[("Upgrade", "websocket")]).await;
        }

        handle_ws_upgrade(reader, &head, shared, shutdown_rx).await
    }
}

#[cfg(not(any(target_os = "ios", target_os = "android")))]
pub(crate) use server::{LanDirectHandle, start_lan_direct_listener};
