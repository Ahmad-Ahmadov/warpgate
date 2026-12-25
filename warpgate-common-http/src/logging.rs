use std::net::{IpAddr, SocketAddr, ToSocketAddrs};

use poem::http::{Method, StatusCode, Uri};
use poem::web::RemoteAddr;
use poem::{Addr, Request};
use tracing::*;
use warpgate_common::UserSessionId;
use warpgate_core::Services;

use crate::request::trusted_client_ip;

pub(crate) fn remote_socket_addr(remote_addr: &RemoteAddr) -> Option<SocketAddr> {
    match remote_addr {
        // An acceptor that learned something during the TLS handshake carries
        // it after the socket address (see `mtls_acceptor::annotate_remote_addr`)
        RemoteAddr(Addr::Custom(_, value)) => value
            .split('|')
            .next()
            .and_then(|addr| addr.to_socket_addrs().ok())
            .and_then(|mut addrs| addrs.next()),
        other => other.as_socket_addr().copied(),
    }
}

/// The peer IP of the connection itself, ignoring any forwarding headers.
pub fn raw_remote_ip(req: &Request) -> Option<String> {
    remote_socket_addr(req.remote_addr()).map(|x| x.ip().to_string())
}

pub async fn get_client_ip(req: &Request, services: &Services) -> Option<String> {
    let trust_x_forwarded_headers = {
        let config = services.config.lock().await;
        config.store.http.trust_x_forwarded_headers
    };

    trusted_client_ip(req, raw_remote_ip(req), trust_x_forwarded_headers)
}

pub async fn get_client_ip_addr(req: &Request, services: &Services) -> Option<IpAddr> {
    get_client_ip(req, services)
        .await
        .and_then(|ip| ip.parse().ok())
}

/// The port of a client behind a proxy or a forwarding node is unknown and
/// recorded as 0
fn client_socket_addr(ip: IpAddr, peer: Option<SocketAddr>) -> SocketAddr {
    peer.filter(|peer| peer.ip() == ip)
        .unwrap_or_else(|| SocketAddr::new(ip, 0))
}

/// The client's address, honoring forwarding headers
pub async fn get_client_socket_addr(req: &Request, services: &Services) -> Option<SocketAddr> {
    let ip = get_client_ip_addr(req, services).await?;
    Some(client_socket_addr(
        ip,
        remote_socket_addr(req.remote_addr()),
    ))
}

/// A `None` session or username is left out of the span
pub async fn span_for_request(
    req: &Request,
    services: &Services,
    session: Option<UserSessionId>,
    username: Option<&str>,
) -> Span {
    let client_ip = get_client_ip(req, services)
        .await
        .unwrap_or_else(|| "<unknown>".into());

    info_span!(
        "HTTP",
        session = session.map(field::display),
        session_username = username.map(field::display),
        %client_ip
    )
}

/// What a log line shows of a request URI: the path alone. A query string
/// carries credentials (`warpgate-ticket`, the SSO `code` and `state`, an
/// application's own tokens), and so can a URL's authority.
pub fn log_path(uri: &Uri) -> &str {
    uri.path()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_logged_path_has_no_query_string_or_authority() {
        for uri in [
            "/app/x?code=s3cret&state=s3cret&warpgate-ticket=s3cret",
            "https://admin:s3cret@host/app/x?token=s3cret",
        ] {
            let uri: Uri = uri.parse().unwrap();
            assert_eq!(log_path(&uri), "/app/x");
        }
    }

    #[test]
    fn extracts_socket_addr_from_plain_and_annotated_remote_addr() {
        let socket: SocketAddr = "203.0.113.10:54321".parse().unwrap();
        assert_eq!(
            remote_socket_addr(&RemoteAddr(Addr::SocketAddr(socket))),
            Some(socket)
        );
        assert_eq!(
            remote_socket_addr(&RemoteAddr(Addr::Custom(
                "tls",
                "203.0.113.10:54321|foo".into(),
            ))),
            Some(socket)
        );
    }

    #[test]
    fn client_socket_addr_keeps_the_port_only_of_a_direct_client() {
        let peer: SocketAddr = "10.0.0.1:54321".parse().unwrap();
        let forwarded: IpAddr = "203.0.113.10".parse().unwrap();

        assert_eq!(client_socket_addr(peer.ip(), Some(peer)), peer);
        assert_eq!(
            client_socket_addr(forwarded, Some(peer)),
            SocketAddr::new(forwarded, 0)
        );
        assert_eq!(
            client_socket_addr(forwarded, None),
            SocketAddr::new(forwarded, 0)
        );
    }
}

pub fn log_request_result(method: &Method, url: &Uri, client_ip: Option<&str>, status: StatusCode) {
    let path = log_path(url);
    let client_ip = client_ip.unwrap_or("<unknown>");
    if status.is_server_error() {
        warn!(%method, %path, %status, %client_ip, "Request failed");
    } else if status.is_client_error() {
        // Refused or not found is an answer, not a fault of the gateway's
        info!(%method, %path, %status, %client_ip, "Request failed");
    } else {
        info!(%method, %path, %status, %client_ip, "Request");
    }
}

pub fn log_request_error(method: &Method, url: &Uri, client_ip: Option<&str>, error: &poem::Error) {
    let status = error.status();
    if !status.is_client_error() && !status.is_server_error() {
        log_request_result(method, url, client_ip, status);
        return;
    }
    let path = log_path(url);
    let client_ip = client_ip.unwrap_or("<unknown>");
    if status.is_client_error() {
        info!(%method, %path, ?error, %client_ip, "Request failed");
    } else {
        error!(%method, %path, ?error, %client_ip, "Request failed");
    }
}
