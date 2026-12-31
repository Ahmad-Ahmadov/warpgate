//! Why a connection to an upstream server failed, worked out from the error
//! chain, so the log can name the stage and the user can be told something they
//! can act on without learning the server's address.

use std::error::Error;
use std::io;

use poem::http::StatusCode;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum UpstreamFailure {
    /// The target's settings can't be turned into a request
    Configuration,
    Dns,
    Refused,
    Unreachable,
    Connect,
    ConnectTimeout,
    Certificate,
    Tls,
    /// The connection ended before there was an answer
    Closed,
    ResponseTimeout,
    Request,
}

impl UpstreamFailure {
    /// The step that failed, for the log
    pub const fn stage(self) -> &'static str {
        match self {
            Self::Configuration => "configuration",
            Self::Dns => "resolve",
            Self::Refused | Self::Unreachable | Self::Connect | Self::ConnectTimeout => "connect",
            Self::Certificate | Self::Tls => "tls",
            Self::Closed | Self::ResponseTimeout => "response",
            Self::Request => "request",
        }
    }

    /// Safe to show to the user: it names no host, address or error text
    pub const fn reason(self) -> &'static str {
        match self {
            Self::Configuration => "The target's settings in Warpgate can't be used",
            Self::Dns => "The target's address could not be resolved",
            Self::Refused => "The target refused the connection",
            Self::Unreachable => "The target's network could not be reached",
            Self::Connect => "Could not connect to the target",
            Self::ConnectTimeout => "The connection to the target timed out",
            Self::Certificate => "The target's TLS certificate was not accepted",
            Self::Tls => "A secure connection to the target could not be set up",
            Self::Closed => "The target closed the connection without answering",
            Self::ResponseTimeout => "The target did not answer in time",
            Self::Request => "The request to the target failed",
        }
    }

    pub const fn status(self) -> StatusCode {
        match self {
            Self::ConnectTimeout | Self::ResponseTimeout => StatusCode::GATEWAY_TIMEOUT,
            _ => StatusCode::BAD_GATEWAY,
        }
    }
}

/// `connecting` is whether the failure happened before a connection was open,
/// `timed_out` whether a time limit set by the caller is what ended it
pub fn classify(
    error: &(dyn Error + 'static),
    connecting: bool,
    timed_out: bool,
) -> UpstreamFailure {
    let timeout = if connecting {
        UpstreamFailure::ConnectTimeout
    } else {
        UpstreamFailure::ResponseTimeout
    };

    let mut current = Some(error);
    while let Some(error) = current {
        if let Some(error) = error.downcast_ref::<rustls::Error>() {
            return if matches!(
                error,
                rustls::Error::InvalidCertificate(_) | rustls::Error::NoCertificatesPresented
            ) {
                UpstreamFailure::Certificate
            } else {
                UpstreamFailure::Tls
            };
        }

        let io = error.downcast_ref::<io::Error>();
        match io.map(io::Error::kind) {
            Some(io::ErrorKind::ConnectionRefused) => return UpstreamFailure::Refused,
            Some(io::ErrorKind::NetworkUnreachable | io::ErrorKind::HostUnreachable) => {
                return UpstreamFailure::Unreachable;
            }
            Some(io::ErrorKind::TimedOut) => return timeout,
            Some(
                io::ErrorKind::ConnectionReset
                | io::ErrorKind::ConnectionAborted
                | io::ErrorKind::BrokenPipe
                | io::ErrorKind::UnexpectedEof,
            ) => return UpstreamFailure::Closed,
            _ => {}
        }

        // Neither has a type of its own to match on
        let message = error.to_string();
        if message.contains("dns error") || message.contains("failed to lookup address") {
            return UpstreamFailure::Dns;
        }
        if message.contains("connection closed before message completed") {
            return UpstreamFailure::Closed;
        }

        // An `io::Error` leaves the error it wraps out of `source()`
        current = match io.and_then(io::Error::get_ref) {
            Some(inner) => Some(inner),
            None => error.source(),
        };
    }

    if timed_out {
        timeout
    } else if connecting {
        UpstreamFailure::Connect
    } else {
        UpstreamFailure::Request
    }
}

pub fn classify_reqwest(error: &reqwest::Error) -> UpstreamFailure {
    classify(error, error.is_connect(), error.is_timeout())
}

/// The error and everything that caused it, on one line. A `reqwest::Error`
/// has to lose its URL (`without_url`) before it comes here.
pub fn cause_chain(error: &(dyn Error + 'static)) -> String {
    let mut chain = error.to_string();
    let mut current = error.source();
    while let Some(error) = current {
        let message = error.to_string();
        if !chain.ends_with(&message) {
            chain.push_str(": ");
            chain.push_str(&message);
        }
        current = error.source();
    }
    chain
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;
    use std::time::Duration;

    use rustls::pki_types::{CertificateDer, PrivateKeyDer};
    use tokio::net::TcpListener;
    use tokio_rustls::TlsAcceptor;
    use warpgate_tls::{ServerVerification, TlsCryptoLevel, UnencryptedHttp, http_client_builder};

    use super::*;

    fn client() -> reqwest::ClientBuilder {
        let _ = rustls::crypto::aws_lc_rs::default_provider().install_default();
        http_client_builder(
            ServerVerification::SYSTEM_ROOTS,
            TlsCryptoLevel::default(),
            UnencryptedHttp::Refuse,
        )
        .unwrap()
        // A proxy from the environment would answer in the target's place
        .no_proxy()
    }

    async fn failure_of(client: reqwest::ClientBuilder, url: &str) -> UpstreamFailure {
        let error = client.build().unwrap().get(url).send().await.unwrap_err();
        classify_reqwest(&error)
    }

    async fn listener() -> (TcpListener, String) {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap().to_string();
        (listener, address)
    }

    #[tokio::test]
    async fn an_unreachable_port_is_a_refused_connection() {
        let (listener, address) = listener().await;
        drop(listener);

        let failure = failure_of(client(), &format!("http://{address}/")).await;

        assert_eq!(failure, UpstreamFailure::Refused);
        assert_eq!(failure.stage(), "connect");
        assert_eq!(failure.status(), StatusCode::BAD_GATEWAY);
    }

    #[tokio::test]
    async fn an_unknown_name_is_a_resolution_failure() {
        let failure = failure_of(client(), "http://no-such-host.invalid/").await;
        assert_eq!(failure, UpstreamFailure::Dns);
    }

    #[tokio::test]
    async fn a_silent_target_is_a_response_timeout() {
        let (listener, address) = listener().await;
        let server = tokio::spawn(async move {
            let _connection = listener.accept().await.unwrap();
            std::future::pending::<()>().await;
        });

        let failure = failure_of(
            client().timeout(Duration::from_millis(500)),
            &format!("http://{address}/"),
        )
        .await;
        server.abort();

        assert_eq!(failure, UpstreamFailure::ResponseTimeout);
        assert_eq!(failure.status(), StatusCode::GATEWAY_TIMEOUT);
    }

    /// The handshake is part of connecting: a target that never answers it
    /// stands in for one that never answers at all
    #[tokio::test]
    async fn a_stalled_handshake_is_a_connect_timeout() {
        let (listener, address) = listener().await;
        let server = tokio::spawn(async move {
            let _connection = listener.accept().await.unwrap();
            std::future::pending::<()>().await;
        });

        let failure = failure_of(
            client().connect_timeout(Duration::from_millis(500)),
            &format!("https://{address}/"),
        )
        .await;
        server.abort();

        assert_eq!(failure, UpstreamFailure::ConnectTimeout);
    }

    #[tokio::test]
    async fn a_target_that_hangs_up_is_a_closed_connection() {
        let (listener, address) = listener().await;
        let server = tokio::spawn(async move {
            loop {
                let (connection, _) = listener.accept().await.unwrap();
                // Read before closing, so the close isn't a reset
                let mut buffer = [0; 4096];
                connection.readable().await.unwrap();
                let _ = connection.try_read(&mut buffer);
            }
        });

        let failure = failure_of(client(), &format!("http://{address}/")).await;
        server.abort();

        assert_eq!(failure, UpstreamFailure::Closed);
    }

    #[tokio::test]
    async fn an_untrusted_certificate_is_named_as_one() {
        let client = client();
        let certified = rcgen::generate_simple_self_signed(vec!["localhost".to_string()]).unwrap();
        let provider = Arc::new(rustls::crypto::aws_lc_rs::default_provider());
        let config = rustls::ServerConfig::builder_with_provider(provider)
            .with_safe_default_protocol_versions()
            .unwrap()
            .with_no_client_auth()
            .with_single_cert(
                vec![CertificateDer::from(certified.cert.der().to_vec())],
                PrivateKeyDer::try_from(certified.signing_key.serialize_der()).unwrap(),
            )
            .unwrap();
        let acceptor = TlsAcceptor::from(Arc::new(config));
        let (listener, address) = listener().await;
        let port = address.rsplit(':').next().unwrap().to_owned();
        let server = tokio::spawn(async move {
            loop {
                let (connection, _) = listener.accept().await.unwrap();
                let _ = acceptor.accept(connection).await;
            }
        });

        let failure = failure_of(client, &format!("https://localhost:{port}/")).await;
        server.abort();

        assert_eq!(failure, UpstreamFailure::Certificate);
        assert_eq!(failure.stage(), "tls");
    }

    #[tokio::test]
    async fn the_cause_chain_of_a_stripped_error_has_no_query_string() {
        let (listener, address) = listener().await;
        drop(listener);
        let error = client()
            .build()
            .unwrap()
            .get(format!("http://{address}/?token=s3cret"))
            .send()
            .await
            .unwrap_err()
            .without_url();

        let chain = cause_chain(&error);

        assert!(chain.contains("error sending request"), "{chain}");
        assert!(!chain.contains("s3cret"), "{chain}");
    }
}
