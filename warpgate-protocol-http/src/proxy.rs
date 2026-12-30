use std::fmt::Write;
use std::str::FromStr;
use std::sync::Arc;
use std::time::Instant;

use anyhow::{Context, Result};
use cookie::Cookie;
use data_encoding::BASE64;
use delegate::delegate;
use futures::{StreamExt, TryStreamExt};
use http::header::HeaderName;
use http::uri::{Authority, PathAndQuery, Scheme};
use http::{HeaderValue, StatusCode, Uri};
use poem::session::Session;
use poem::web::Data;
use poem::web::websocket::WebSocket;
use poem::{Body, FromRequest, IntoResponse, Request, Response};
use tokio::sync::broadcast;
use tokio_tungstenite::{Connector, connect_async_tls_with_config, tungstenite};
use tracing::{Instrument, debug, info, warn};
use url::{Url, form_urlencoded};
use uuid::Uuid;
use warpgate_common::helpers::websocket::pump_websocket;
use warpgate_common::http_headers::{
    X_FORWARDED_FOR, X_FORWARDED_HOST, X_FORWARDED_PROTO, may_forward_header,
};
use warpgate_common::{TargetHTTPOptions, WarpgateError, try_block};
use warpgate_common_http::ext::is_navigation_request;
use warpgate_common_http::internal_page::internal_page;
use warpgate_common_http::upstream::{UpstreamFailure, cause_chain, classify, classify_reqwest};
use warpgate_common_http::{
    AuthenticatedRequestContext, SessionAuthorization, SessionKeepalive, SessionKeepaliveGuard,
    UpstreamBody, WARPGATE_AUTH_SCHEME, authorization_credential, buffer_response,
    insert_security_headers, passthrough_accept_encoding,
};
use warpgate_core::AdmittedTarget;
use warpgate_tls::TlsMode;
use warpgate_web::lookup_built_file;

use crate::activity::{ActivityLog, PendingLine};
use crate::client_cache::{HttpClientCache, TARGET_CONNECT_TIMEOUT, build_client};
use crate::common::{SESSION_COOKIE_NAME, SessionExt};
use crate::exchange_log::{ResponseLog, Tunnel, TunnelEnd, Waiting};

/// Injecting the embedded UI needs the whole page in memory. A larger page is
/// passed through unmodified.
const MAX_EMBED_PAGE_BYTES: usize = 2 * 1024 * 1024;

static X_WARPGATE_USERNAME: HeaderName = HeaderName::from_static("x-warpgate-username");
static X_WARPGATE_AUTHENTICATION_TYPE: HeaderName =
    HeaderName::from_static("x-warpgate-authentication-type");

trait SomeResponse {
    fn status(&self) -> http::StatusCode;
    fn headers(&self) -> &http::HeaderMap;
}

impl SomeResponse for reqwest::Response {
    delegate! {
        to self {
            fn status(&self) -> http::StatusCode;
            fn headers(&self) -> &http::HeaderMap;
        }
    }
}

impl<B> SomeResponse for http::Response<B> {
    delegate! {
        to self {
            fn status(&self) -> http::StatusCode;
            fn headers(&self) -> &http::HeaderMap;
        }
    }
}

trait SomeRequestBuilder {
    fn header<K: Into<HeaderName>, V>(self, k: K, v: V) -> Self
    where
        HeaderValue: TryFrom<V>,
        <HeaderValue as TryFrom<V>>::Error: Into<http::Error>;

    /// Set a target-configured header, replacing values copied or generated earlier.
    fn set_header(self, k: HeaderName, v: HeaderValue) -> Self;
}

impl SomeRequestBuilder for reqwest::RequestBuilder {
    fn header<K: Into<HeaderName>, V>(self, k: K, v: V) -> Self
    where
        HeaderValue: TryFrom<V>,
        <HeaderValue as TryFrom<V>>::Error: Into<http::Error>,
    {
        self.header(k, v)
    }

    fn set_header(self, k: HeaderName, v: HeaderValue) -> Self {
        let mut headers = http::HeaderMap::new();
        headers.insert(k, v);
        self.headers(headers)
    }
}

impl SomeRequestBuilder for http::request::Builder {
    fn header<K: Into<HeaderName>, V>(self, k: K, v: V) -> Self
    where
        HeaderValue: TryFrom<V>,
        <HeaderValue as TryFrom<V>>::Error: Into<http::Error>,
    {
        self.header(k, v)
    }

    fn set_header(mut self, k: HeaderName, v: HeaderValue) -> Self {
        if let Some(headers) = self.headers_mut() {
            headers.insert(k, v);
        }
        self
    }
}

fn strip_warpgate_internal_query_params(pq: &PathAndQuery) -> Result<PathAndQuery> {
    let Some(query) = pq.query() else {
        return Ok(pq.clone());
    };
    // Keep the other segments verbatim: the query isn't necessarily form-encoded and
    // re-serialising it would rewrite bytes the upstream expects (e.g. `==` -> `=%3D`)
    let query = query
        .split('&')
        .filter(|segment| {
            !matches!(
                form_urlencoded::parse(segment.as_bytes()).next(),
                Some((key, _)) if key == "warpgate-target" || key == "warpgate-ticket"
            )
        })
        .collect::<Vec<_>>()
        .join("&");
    let path = pq.path();
    let rebuilt = if query.is_empty() {
        path.to_string()
    } else {
        format!("{path}?{query}")
    };
    Ok(PathAndQuery::from_str(&rebuilt)?)
}

fn construct_uri(req: &Request, options: &TargetHTTPOptions, websocket: bool) -> Result<Uri> {
    let target_uri = Uri::try_from(options.url.clone())?;
    let source_uri = req.uri().clone();

    let authority = target_uri
        .authority()
        .context("No authority in the URL")?
        .to_string();

    let authority: Authority = authority.try_into()?;
    let path_and_query = strip_warpgate_internal_query_params(
        source_uri.path_and_query().context("No path in the URL")?,
    )?;
    let mut uri = http::uri::Builder::new()
        .authority(authority)
        .path_and_query(path_and_query);

    let scheme = match options.tls.mode {
        TlsMode::Disabled => &Scheme::HTTP,
        TlsMode::Preferred => target_uri.scheme().context("No scheme in the URL")?,
        TlsMode::Required => &Scheme::HTTPS,
    };
    uri = uri.scheme(scheme.clone());

    #[allow(clippy::unwrap_used)]
    if websocket {
        uri = uri.scheme(
            Scheme::from_str(if scheme == &Scheme::from_str("http").unwrap() {
                "ws"
            } else {
                "wss"
            })
            .unwrap(),
        );
    }

    Ok(uri.build()?)
}

fn copy_client_response<R: SomeResponse>(
    client_response: &R,
    server_response: &mut poem::Response,
) {
    let mut headers = client_response.headers().clone();
    for h in client_response.headers() {
        if !may_forward_header(h.0)
            && let http::header::Entry::Occupied(e) = headers.entry(h.0)
        {
            e.remove_entry();
        }
    }
    server_response.headers_mut().extend(headers);

    server_response.set_status(client_response.status());
}

fn rewrite_request<B: SomeRequestBuilder>(mut req: B, options: &TargetHTTPOptions) -> Result<B> {
    for (k, v) in &options.headers {
        req = req.set_header(HeaderName::try_from(k)?, HeaderValue::try_from(v)?);
    }
    Ok(req)
}

/// The host and port alone decide. `port` is `None` for the scheme's own
/// default, so a redirect from HTTP to HTTPS on default ports still matches.
fn same_server(a: &Url, b: &Url) -> bool {
    a.host_str() == b.host_str() && a.port() == b.port()
}

/// Reads an address written as `host`, `host:port` or a URL
fn parse_address(address: &str) -> Option<Url> {
    let address = address.trim();
    if address.contains("://") {
        Url::parse(address).ok()
    } else {
        Url::parse(&format!("http://{address}")).ok()
    }
}

/// The addresses listed for the target, as `host` or `host:port`, separated by
/// commas. A page that goes to one of them by its own means (a script, a link, a
/// form) is not a redirect Warpgate sees, so the embedded script is told them.
/// Only listed ones: the target's URL and `Host` header say where it runs, which
/// its users are not to learn from a page.
fn listed_addresses(options: &TargetHTTPOptions) -> String {
    options
        .redirect_hosts
        .iter()
        .flatten()
        .filter_map(|address| {
            let url = parse_address(address)?;
            let host = url.host_str()?;
            // It goes into an attribute of the page
            if !host
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || ".-_:[]".contains(c))
            {
                return None;
            }
            Some(match url.port() {
                Some(port) => format!("{host}:{port}"),
                None => host.to_owned(),
            })
        })
        .collect::<Vec<_>>()
        .join(",")
}

/// Whether `location` is at `address`, written as `host`, `host:port` or a URL.
/// Without a port, only a default one matches
fn is_at_address(location: &Url, address: &str) -> bool {
    let Some(address) = parse_address(address) else {
        return false;
    };
    address.host_str() == location.host_str()
        && match address.port() {
            Some(port) => location.port_or_known_default() == Some(port),
            None => location.port().is_none(),
        }
}

/// Whether `location` is on the host the browser used to reach Warpgate. The
/// target is told that host (`X-Forwarded-Host`) and may build a redirect from
/// it, with its own scheme or port in place of Warpgate's. Another port is
/// another service on the same machine.
fn is_at_client_host(location: &Url, client_host: &str, upstream: &[&Url]) -> bool {
    let Ok(client) = Url::parse(&format!("https://{client_host}")) else {
        return false;
    };
    client.host_str() == location.host_str()
        && location.port().is_none_or(|port| {
            client.port() == Some(port) || upstream.iter().any(|url| url.port() == Some(port))
        })
}

/// Where a redirect leads
#[derive(Debug, PartialEq, Eq)]
pub enum Redirected {
    /// To this path of the target, so still through Warpgate. Without the query
    Within(String),
    /// To somewhere else: its scheme, host and port alone
    Away(String),
}

/// Works out where a redirect leads. One that points back at the application is
/// made relative, which is the header returned, so that the browser stays on
/// Warpgate. Any other is left as the target sent it, and so is one that can't
/// be understood (`None`).
fn follow_redirect(
    location: &HeaderValue,
    options: &TargetHTTPOptions,
    source_uri: &Uri,
    client_host: Option<&str>,
) -> Option<(Option<HeaderValue>, Redirected)> {
    let requested = Url::parse(&source_uri.to_string()).ok()?;
    let location = requested
        .join(std::str::from_utf8(location.as_bytes()).ok()?)
        .ok()?;
    // Parsed, so that a default port written out or a password in the configured
    // URL doesn't hide that it is the same server
    let configured = Url::parse(&options.url).ok();
    // The names the application knows itself by: the `Host` it is sent, and the
    // other addresses it was given
    let mut names = options
        .headers
        .iter()
        .filter(|(name, _)| name.eq_ignore_ascii_case("host"))
        .map(|(_, value)| value)
        .chain(options.redirect_hosts.iter().flatten());

    let own = matches!(location.scheme(), "http" | "https")
        && (same_server(&location, &requested)
            || configured
                .as_ref()
                .is_some_and(|configured| same_server(&location, configured))
            || names.any(|name| is_at_address(&location, name))
            || client_host.is_some_and(|host| {
                let upstream: Vec<&Url> = configured.iter().chain([&requested]).collect();
                is_at_client_host(&location, host, &upstream)
            }));
    if !own {
        let origin = location.origin();
        let origin = if origin.is_tuple() {
            origin.ascii_serialization()
        } else {
            format!("{}:", location.scheme())
        };
        return Some((None, Redirected::Away(origin)));
    }

    // Sent to the same page again, only over another scheme than Warpgate uses
    // for the target: the target will answer with the same redirect for ever
    let page = url::Position::BeforePath..url::Position::AfterQuery;
    if location.scheme() != requested.scheme() && location[page.clone()] == requested[page] {
        warn!(
            path = %location.path(),
            hint = "set the target's URL to the scheme it redirects to",
            "The HTTP target redirects a page to itself over another scheme, which loops"
        );
    }

    // With the fragment: a redirect to `/#/login` must keep it
    let mut relative = location[url::Position::BeforePath..].to_owned();
    // `//host/...` would be read as another server's address
    if relative.starts_with("//") {
        relative.insert_str(0, "/.");
    }
    debug!(
        path = %location.path(),
        "Rewrote a redirect to the target into a relative one"
    );
    Some((
        HeaderValue::try_from(relative).ok(),
        Redirected::Within(location.path().to_owned()),
    ))
}

/// Makes a target's response fit to be sent from Warpgate's address. Returns
/// where it redirects the browser, if it does.
fn rewrite_response(
    resp: &mut Response,
    options: &TargetHTTPOptions,
    source_uri: &Uri,
    client_host: Option<&str>,
) -> Result<Option<Redirected>> {
    // Only a redirect status sends the browser anywhere
    let redirects = resp.status().is_redirection();
    let headers = resp.headers_mut();

    let mut redirected = None;
    if let Some(value) = headers.get_mut(http::header::LOCATION)
        && let Some((relative, destination)) =
            follow_redirect(value, options, source_uri, client_host)
    {
        if let Some(relative) = relative {
            *value = relative;
        }
        if redirects {
            if let Redirected::Away(origin) = &destination {
                info!(
                    path = %source_uri.path(),
                    destination = %origin,
                    hint = "if this is another address of the same application, add it to the target's redirect addresses",
                    "The HTTP target redirected the browser away from Warpgate"
                );
            }
            redirected = Some(destination);
        }
    }

    // Targets must not set the session cookie. An unparseable header could be
    // one, so it is dropped too.
    let cookies: Vec<_> = headers
        .get_all(http::header::SET_COOKIE)
        .iter()
        .filter(|value| {
            let parsed = value
                .to_str()
                .ok()
                .and_then(|value| Cookie::parse(value).ok());
            // The header is a credential: what was wrong with it is logged,
            // never what was in it
            match parsed {
                Some(cookie) if cookie.name() != SESSION_COOKIE_NAME => true,
                Some(_) => {
                    warn!("Dropped a response cookie that used the Warpgate session cookie's name");
                    false
                }
                None => {
                    warn!("Dropped a response cookie that could not be parsed");
                    false
                }
            }
        })
        .cloned()
        .collect();
    headers.remove(http::header::SET_COOKIE);
    for value in cookies {
        headers.append(http::header::SET_COOKIE, value);
    }

    if let http::header::Entry::Occupied(mut entry) = headers.entry(http::header::SET_COOKIE) {
        for value in entry.iter_mut() {
            try_block!({
                let mut cookie = Cookie::parse(value.to_str()?)?;
                // Some apps clear a cookie by re-setting it with an expiration
                // in the past. We keep these as-is
                // https://github.com/warp-tech/warpgate/issues/2112
                if let Some(cookie::Expiration::DateTime(expires)) = cookie.expires()
                    && expires >= cookie::time::OffsetDateTime::now_utc()
                {
                    cookie.set_expires(cookie::Expiration::Session);
                }
                // the domain set by the target isn't going to match the actual host anyway
                // https://github.com/warp-tech/warpgate/issues/2048
                cookie.unset_domain();
                *value = cookie.to_string().parse()?;
            } catch (error: anyhow::Error) {
                warn!(%error, "Failed to rewrite a response cookie");
            });
        }
    }

    Ok(redirected)
}

fn cookie_header_for_target(req: &Request) -> Result<Option<String>> {
    let mut cookies = Vec::new();

    for value in req.headers().get_all(http::header::COOKIE) {
        // Split before decoding: a cookie that can't be read is left out on its
        // own, and the request and the other cookies still go through
        for segment in value.as_bytes().split(|byte| *byte == b';') {
            let Ok(segment) = std::str::from_utf8(segment) else {
                debug!("Left out a request cookie that is not valid UTF-8");
                continue;
            };
            for cookie in Cookie::split_parse(segment) {
                match cookie {
                    Ok(cookie) if cookie.name() != SESSION_COOKIE_NAME => {
                        cookies.push(cookie.stripped().to_string());
                    }
                    Ok(_) => {}
                    Err(_) => debug!("Left out a request cookie that could not be parsed"),
                }
            }
        }
    }

    Ok((!cookies.is_empty()).then(|| cookies.join("; ")))
}

/// The client's `Authorization` header without a ticket presented with the
/// Warpgate scheme, which would let the target replay it against Warpgate.
fn authorization_header_for_target(req: &Request) -> Option<String> {
    let values: Vec<_> = req
        .headers()
        .get_all(http::header::AUTHORIZATION)
        .iter()
        .filter_map(|value| value.to_str().ok())
        .filter(|value| authorization_credential(value, WARPGATE_AUTH_SCHEME).is_none())
        .collect();
    (!values.is_empty()).then(|| values.join("; "))
}

fn copy_server_request<B: SomeRequestBuilder>(req: &Request, mut target: B) -> Result<B> {
    for k in req.headers().keys() {
        if !may_forward_header(k) {
            continue;
        }
        if k == http::header::COOKIE {
            if let Some(value) = cookie_header_for_target(req)? {
                target = target.header(k.clone(), value);
            }
            continue;
        }
        if k == http::header::AUTHORIZATION {
            if let Some(value) = authorization_header_for_target(req) {
                target = target.header(k.clone(), value);
            }
            continue;
        }
        target = target.header(
            k.clone(),
            req.headers()
                .get_all(k)
                .iter()
                .map(|v| v.to_str().map(|x| x.to_string()))
                .filter_map(|x| x.ok())
                .collect::<Vec<_>>()
                .join("; "),
        );
    }
    Ok(target)
}

fn target_accept_encoding(req: &Request) -> HeaderValue {
    let wants_html = req
        .headers()
        .get_all(http::header::ACCEPT)
        .iter()
        .any(|v| v.to_str().is_ok_and(|v| v.contains("text/html")));
    if wants_html {
        // we need a parseable body for manipulation
        return HeaderValue::from_static("identity");
    }
    passthrough_accept_encoding(req.headers())
}

fn inject_forwarding_headers<B: SomeRequestBuilder>(
    req: &Request,
    ctx: &AuthenticatedRequestContext,
    mut target: B,
) -> B {
    if let Some(host) = ctx.trusted_host_header(req) {
        target = target.header(X_FORWARDED_HOST.clone(), host);
    }
    target = target.header(X_FORWARDED_PROTO.clone(), ctx.trusted_proto(req).as_str());
    if let Some(ip) = ctx.trusted_client_ip(req) {
        target = target.header(X_FORWARDED_FOR.clone(), ip);
    }
    target
}

async fn inject_own_headers<B: SomeRequestBuilder>(req: &Request, mut target: B) -> Result<B> {
    let session = <&Session>::from_request_without_body(req).await?;
    if let Some(auth) = session.get_auth() {
        target = target.header(&X_WARPGATE_USERNAME, auth.username()).header(
            &X_WARPGATE_AUTHENTICATION_TYPE,
            match auth {
                SessionAuthorization::Ticket { .. } => "ticket",
                SessionAuthorization::User { .. } => "user",
            },
        );
    }
    target = target.header(http::header::ACCEPT_ENCODING, target_accept_encoding(req));
    Ok(target)
}

/// Whether to send the target a body. HTTP/2 has no `Transfer-Encoding` and may
/// carry one with no `Content-Length`, so the body is asked too. A request that
/// has none is passed on without one, as some targets require (#2322).
fn has_body(req: &Request, body: &Body) -> bool {
    req.headers().contains_key(http::header::CONTENT_LENGTH)
        || req.headers().contains_key(http::header::TRANSFER_ENCODING)
        || !body.is_empty()
}

#[allow(clippy::too_many_arguments)]
pub async fn proxy_normal_request(
    req: &Request,
    ctx: &AuthenticatedRequestContext,
    body: Body,
    client_cache: &HttpClientCache,
    admitted: AdmittedTarget<TargetHTTPOptions>,
    mut close_rx: broadcast::Receiver<()>,
    keepalive_guard: Option<SessionKeepaliveGuard>,
    activity: ActivityLog,
) -> poem::Result<Response> {
    let started = Instant::now();
    let options = admitted.specific_target().options().clone();
    let mut line = PendingLine::new(&activity, req, started);

    let prepared: Result<_> = async {
        let uri = construct_uri(req, &options, false)?;

        let client = client_cache
            .get_or_build(&admitted.target().name, &options, || async {
                build_client(&options)
            })
            .await?;

        let (authorization_header, uri) = extract_basic_auth(uri)?;

        // After `extract_basic_auth`, so the target URL's password isn't in it
        tracing::debug!(upstream = ?uri.authority(), path = %uri.path(), "Proxying a request");

        let mut client_request = client.request(req.method().into(), uri.to_string());

        client_request = copy_server_request(req, client_request)?;
        client_request = inject_forwarding_headers(req, ctx, client_request);
        client_request = inject_own_headers(req, client_request).await?;
        client_request = rewrite_request(client_request, &options)?;
        if let Some(authorization_header) = authorization_header {
            client_request =
                client_request.header(http::header::AUTHORIZATION, authorization_header);
        }

        if has_body(req, &body) {
            client_request =
                client_request.body(reqwest::Body::wrap_stream(body.into_bytes_stream()));
        }

        let client_request = client_request
            .build()
            .map_err(reqwest::Error::without_url)
            .context("Could not build request")?;
        anyhow::Ok((client, client_request, uri))
    }
    .await;
    let (client, client_request, uri) = match prepared {
        Ok(prepared) => prepared,
        Err(error) => {
            let failure = UpstreamFailure::Configuration;
            line.failed(failure.status(), failure.reason());
            return Ok(target_failure(req, failure, &format!("{error:#}"), started));
        }
    };

    let waiting = Waiting::new(req, started);
    let client_response = tokio::select! {
        result = client.execute(client_request) => result,
        _ = close_rx.recv() => {
            waiting.over();
            info!(
                method = %req.method(),
                path = %req.original_uri().path(),
                reason = "the session was closed",
                "HTTP request cut off"
            );
            line.failed(StatusCode::GONE, "the session was closed");
            return Err(poem::Error::from_status(StatusCode::GONE));
        }
    };
    waiting.over();
    let client_response = match client_response {
        Ok(response) => response,
        Err(error) => {
            // The error names the URL it was for, query string included
            let error = error.without_url();
            let failure = classify_reqwest(&error);
            line.failed(failure.status(), failure.reason());
            return Ok(target_failure(req, failure, &cause_chain(&error), started));
        }
    };
    let mut log = ResponseLog::new(req, client_response.status(), started);

    let mut response: Response = "".into();

    copy_client_response(&client_response, &mut response);
    line.answered(client_response.status());
    if let Some(redirected) = rewrite_response(
        &mut response,
        &options,
        &uri,
        ctx.trusted_host_header(req).as_deref(),
    )? {
        line.redirected(redirected);
    }
    log.record_into(line);

    // The embedded script goes in if the response is a usable HTML page - we for
    // example don't want to embed into a 404 page or a JS file - and it has
    // something to do there: the session menu, the login banner, or keeping the
    // page from taking the browser to an address listed for the target. An
    // encoded body can't be edited.
    let addresses = listed_addresses(&options);
    let embed_ui = response.status() == StatusCode::OK
        && !response
            .headers()
            .contains_key(http::header::CONTENT_ENCODING)
        && response
            .content_type()
            .is_some_and(|content_type| content_type.starts_with("text/html"))
        && (!addresses.is_empty()
            || ctx
                .parameters()
                .await
                .map_or(true, |p| p.show_session_menu || p.banner_text().is_some()));
    if let Err(error) = copy_client_body(
        client_response,
        &mut response,
        embed_ui.then_some(addresses.as_str()),
        close_rx,
        keepalive_guard,
        log,
    )
    .await
    {
        // Only a page being buffered for the embedded UI is read this early
        let Some(error) = error.downcast_ref::<reqwest::Error>() else {
            return Err(error.into());
        };
        return Ok(target_failure(
            req,
            classify_reqwest(error),
            &cause_chain(error),
            started,
        ));
    }

    Ok(response)
}

async fn copy_client_body(
    client_response: reqwest::Response,
    response: &mut Response,
    // For a page that is to get the embedded script: the addresses to tell it
    embed: Option<&str>,
    close_rx: broadcast::Receiver<()>,
    keepalive_guard: Option<SessionKeepaliveGuard>,
    mut log: ResponseLog,
) -> Result<()> {
    let body = if embed.is_some() {
        match buffer_response(client_response, MAX_EMBED_PAGE_BYTES).await {
            Ok(body) => body,
            Err(error) => {
                // The caller answers with a failure of its own, and logs it
                log.replaced();
                return Err(error.without_url().into());
            }
        }
    } else {
        UpstreamBody::Streamed(client_response.bytes_stream().boxed())
    };
    let body = match body {
        UpstreamBody::Buffered(page) => {
            log.add(page.len());
            return embed_ui_into_page(&page, embed.unwrap_or_default(), response);
        }
        UpstreamBody::Streamed(body) => {
            body.map_err(|error| std::io::Error::other(error.without_url()))
        }
    };
    let guarded = futures::stream::unfold(
        (body, close_rx, keepalive_guard, log),
        |(mut body, mut close_rx, keepalive_guard, mut log)| async move {
            tokio::select! {
                item = body.next() => item.map(|item| {
                    match &item {
                        Ok(chunk) => log.add(chunk.len()),
                        Err(error) => log.target_failed(error),
                    }
                    (item, (body, close_rx, keepalive_guard, log))
                }),
                _ = close_rx.recv() => {
                    log.session_closed();
                    None
                }
            }
        },
    );
    response.set_body(Body::from_bytes_stream(guarded));
    Ok(())
}

fn embed_ui_into_page(page: &[u8], addresses: &str, response: &mut Response) -> Result<()> {
    let content = String::from_utf8_lossy(page);

    let script_manifest = lookup_built_file("src/embed/index.ts")?;

    let mut inject = format!(
        r#"<meta name="warpgate-own-addresses" content="{addresses}"><script type="module" src="/@warpgate/{}"></script>"#,
        script_manifest.file
    );
    for css_file in script_manifest.css.unwrap_or_default() {
        let _ = write!(
            &mut inject,
            r#"<link rel="stylesheet" href="/@warpgate/{css_file}" />"#
        );
    }

    let before = "</head>";
    let content = content.replacen(before, &format!("{inject}{before}"), 1);

    response.headers_mut().remove(http::header::CONTENT_LENGTH);
    response
        .headers_mut()
        .remove(http::header::CONTENT_ENCODING);
    response.headers_mut().remove(http::header::CONTENT_TYPE);
    response
        .headers_mut()
        .remove(http::header::TRANSFER_ENCODING);
    response.headers_mut().insert(
        http::header::CONTENT_TYPE,
        "text/html; charset=utf-8".parse()?,
    );
    response.set_body(content);
    Ok(())
}

pub async fn proxy_websocket_request(
    req: &Request,
    ws: WebSocket,
    ctx: &AuthenticatedRequestContext,
    admitted: AdmittedTarget<TargetHTTPOptions>,
    close_rx: broadcast::Receiver<()>,
    activity: ActivityLog,
) -> poem::Result<Response> {
    let options = admitted.specific_target().options().clone();
    let uri = match construct_uri(req, &options, true) {
        Ok(uri) => uri,
        Err(error) => {
            let started = Instant::now();
            let failure = UpstreamFailure::Configuration;
            PendingLine::websocket(&activity, req, started)
                .failed(failure.status(), failure.reason());
            return Ok(target_failure(req, failure, &format!("{error:#}"), started));
        }
    };
    proxy_ws_inner(req, ws, uri, ctx, options, close_rx, activity).await
}

/// A target that could not be used: logged here, once, with what an
/// administrator needs, and answered with a reason that names nothing internal.
/// The session, user and target are on the surrounding spans.
fn target_failure(
    req: &Request,
    failure: UpstreamFailure,
    error: &str,
    started: Instant,
) -> Response {
    let reference = Uuid::new_v4();
    warn!(
        method = %req.method(),
        path = %req.original_uri().path(),
        status = failure.status().as_u16(),
        stage = failure.stage(),
        reason = failure.reason(),
        duration_ms = started.elapsed().as_millis(),
        %reference,
        %error,
        "HTTP target request failed"
    );
    failure_page(req, failure.status(), failure.reason(), reference)
}

/// The target answered a WebSocket upgrade with an ordinary response. Turning
/// the client away is a refusal; failing with a server error is a fault.
fn upgrade_refused(req: &Request, target_status: StatusCode, started: Instant) -> Response {
    const REASON: &str = "The target did not accept the WebSocket connection";
    let reference = Uuid::new_v4();
    macro_rules! log {
        ($level:ident) => {
            $level!(
                method = %req.method(),
                path = %req.original_uri().path(),
                status = StatusCode::BAD_GATEWAY.as_u16(),
                target_status = target_status.as_u16(),
                stage = "upgrade",
                reason = REASON,
                duration_ms = started.elapsed().as_millis(),
                %reference,
                "HTTP target request failed"
            )
        };
    }
    if target_status.is_client_error() {
        log!(info);
    } else {
        log!(warn);
    }
    failure_page(req, StatusCode::BAD_GATEWAY, REASON, reference)
}

fn failure_page(req: &Request, status: StatusCode, reason: &str, reference: Uuid) -> Response {
    let message = format!("{reason} (reference: {reference})");
    let mut response = if is_navigation_request(req) {
        internal_page("Could not open the target", &message, None, None)
            .with_status(status)
            .into_response()
    } else {
        message.with_status(status).into_response()
    };
    // The proxy route is outside the security-header middleware
    insert_security_headers(response.headers_mut());
    response
}

/// Remove the username/password from the URL before using it for the Host header
fn extract_basic_auth(uri: Uri) -> anyhow::Result<(Option<HeaderValue>, Uri)> {
    let uri_authority = uri
        .authority()
        .ok_or(WarpgateError::NoHostInUrl)?
        .to_string();
    let parts = uri_authority.split('@').collect::<Vec<_>>();

    let host = parts.last().context("URL authority is empty")?;

    let uri = {
        let mut parts = uri.into_parts();
        parts.authority = Some(Authority::from_str(host)?);
        Uri::from_parts(parts)?
    };

    if parts.len() == 1 {
        return Ok((None, uri));
    }

    #[allow(clippy::indexing_slicing)] // checked
    let creds = parts[0];

    let auth_header = format!("Basic {}", BASE64.encode(creds.as_bytes()));

    let auth_value = HeaderValue::from_str(&auth_header)?;

    Ok((Some(auth_value), uri))
}

async fn proxy_ws_inner(
    req: &Request,
    ws: WebSocket,
    uri: Uri,
    ctx: &AuthenticatedRequestContext,
    options: TargetHTTPOptions,
    mut close_rx: broadcast::Receiver<()>,
    activity: ActivityLog,
) -> poem::Result<Response> {
    let started = Instant::now();
    let mut line = PendingLine::websocket(&activity, req, started);
    let keepalive_guard = Data::<&SessionKeepalive>::from_request_without_body(req)
        .await
        .ok()
        .map(|x| x.guard());

    let misconfigured = |line: &mut PendingLine, error: &str| {
        let failure = UpstreamFailure::Configuration;
        line.failed(failure.status(), failure.reason());
        target_failure(req, failure, error, started)
    };

    let (authorization_header, uri) = match extract_basic_auth(uri) {
        Ok(parts) => parts,
        Err(error) => return Ok(misconfigured(&mut line, &format!("{error:#}"))),
    };
    let mut client_request = http::request::Builder::new()
        .uri(uri.clone())
        .header(http::header::CONNECTION, "Upgrade")
        .header(http::header::UPGRADE, "websocket")
        .header(http::header::SEC_WEBSOCKET_VERSION, "13")
        .header(
            http::header::SEC_WEBSOCKET_KEY,
            tungstenite::handshake::client::generate_key(),
        )
        // tungstenite requires an explicit Host header
        .header(
            http::header::HOST,
            uri.authority()
                .ok_or(WarpgateError::NoHostInUrl)
                .context("no authority in the URL")?
                .to_string(),
        );

    if let Some(authorization_header) = authorization_header {
        client_request = client_request.header(http::header::AUTHORIZATION, authorization_header);
    }

    client_request = copy_server_request(req, client_request)?;
    client_request = inject_forwarding_headers(req, ctx, client_request);
    client_request = inject_own_headers(req, client_request).await?;
    client_request = match rewrite_request(client_request, &options) {
        Ok(request) => request,
        Err(error) => return Ok(misconfigured(&mut line, &format!("{error:#}"))),
    };

    let tls_config = match options.tls.client_config() {
        Ok(config) => config,
        Err(error) => return Ok(misconfigured(&mut line, &cause_chain(&error))),
    };
    let connector = Connector::Rustls(Arc::new(tls_config));
    let client_request = match client_request.body(()) {
        Ok(request) => request,
        Err(error) => return Ok(misconfigured(&mut line, &cause_chain(&error))),
    };

    let connect = connect_async_tls_with_config(client_request, None, true, Some(connector));
    let connected = tokio::select! {
        result = tokio::time::timeout(TARGET_CONNECT_TIMEOUT, connect) => result,
        _ = close_rx.recv() => {
            line.failed(StatusCode::GONE, "the session was closed");
            return Err(poem::Error::from_status(StatusCode::GONE));
        }
    };
    let (client, client_response) = match connected {
        Ok(Ok(connected)) => connected,
        Ok(Err(tungstenite::Error::Http(response))) => {
            line.failed(
                StatusCode::BAD_GATEWAY,
                "The target did not accept the WebSocket connection",
            );
            return Ok(upgrade_refused(req, response.status(), started));
        }
        Ok(Err(error)) => {
            let failure = classify(&error, true, false);
            line.failed(failure.status(), failure.reason());
            return Ok(target_failure(req, failure, &cause_chain(&error), started));
        }
        Err(elapsed) => {
            let failure = UpstreamFailure::ConnectTimeout;
            line.failed(failure.status(), failure.reason());
            return Ok(target_failure(req, failure, &elapsed.to_string(), started));
        }
    };

    let path = req.original_uri().path().to_owned();
    info!(status = client_response.status().as_u16(), %path, "WebSocket opened");
    // One line now, so that an open connection is seen, and one when it closes
    line.answered(StatusCode::SWITCHING_PROTOCOLS);
    line.ended("opened");
    drop(line);
    let mut closing = PendingLine::websocket(&activity, req, started);

    // poem drives the upgraded stream after this handler has returned, so the
    // request span is carried over explicitly; the database log layer keeps
    // only events that fall under a session span.
    let span = tracing::Span::current();
    let mut response = ws
        .on_upgrade(move |socket| {
            async move {
                let (client_sink, client_source) = client.split();
                let (server_sink, server_source) = socket.split();

                let tunnel = Arc::new(Tunnel::default());
                let mut upstream = tokio::spawn(pump_websocket(server_source, client_sink, {
                    let tunnel = tunnel.clone();
                    move |msg: tungstenite::Message| {
                        tunnel.client_sent(&msg);
                        Box::pin(async { anyhow::Ok(msg) })
                    }
                }));
                let mut downstream = tokio::spawn(pump_websocket(client_source, server_sink, {
                    let tunnel = tunnel.clone();
                    move |msg: tungstenite::Message| {
                        tunnel.target_sent(&msg);
                        Box::pin(async { anyhow::Ok(msg) })
                    }
                }));

                let (upstream_done, downstream_done, finished) = tokio::select! {
                    result = &mut upstream => (true, false, Some(result)),
                    result = &mut downstream => (false, true, Some(result)),
                    _ = close_rx.recv() => (false, false, None),
                };
                if !upstream_done {
                    upstream.abort();
                    let _ = upstream.await;
                }
                if !downstream_done {
                    downstream.abort();
                    let _ = downstream.await;
                }

                let end = match finished {
                    None => TunnelEnd::SessionClosed,
                    Some(Ok(Ok(()))) => TunnelEnd::Finished,
                    Some(Ok(Err(error))) => TunnelEnd::Failed(error),
                    Some(Err(error)) => TunnelEnd::Failed(error.into()),
                };
                let reason = tunnel.log_closed(&path, started, end);
                closing.closed(
                    reason,
                    tunnel.bytes_from_client(),
                    tunnel.bytes_from_target(),
                );

                drop(keepalive_guard);

                Ok::<_, anyhow::Error>(())
            }
            .instrument(span)
        })
        .into_response();

    copy_client_response(&client_response, &mut response);
    rewrite_response(&mut response, &options, &uri, None)?;
    Ok(response)
}

#[cfg(test)]
mod tests {
    use serde_json::json;
    use warpgate_common::http_headers::X_WARPGATE_TICKET;
    use warpgate_common::{PostQuantumPolicy, Protocol, TargetOptions};

    use super::*;
    use crate::test_log::Log;

    #[test]
    fn a_post_quantum_only_target_is_never_reached_over_plain_ws() {
        let request = Request::builder().uri(Uri::from_static("/socket")).finish();
        let websocket_uri = |tls: serde_json::Value, policy: &PostQuantumPolicy| {
            let options = serde_json::from_value(json!({"url": "http://app", "tls": tls})).unwrap();
            let TargetOptions::Http(options) = TargetOptions::Http(options).for_connection(policy)
            else {
                panic!("not an HTTP target")
            };
            construct_uri(&request, &options, true).unwrap().to_string()
        };
        let no_policy = PostQuantumPolicy::default();
        let http_targets = PostQuantumPolicy {
            targets: [Protocol::Http].into_iter().collect(),
            ..Default::default()
        };

        assert_eq!(
            websocket_uri(json!({"mode": "disabled"}), &no_policy),
            "ws://app/socket"
        );
        assert_eq!(
            websocket_uri(
                json!({"mode": "disabled", "crypto_level": "post_quantum_only"}),
                &no_policy
            ),
            "wss://app/socket"
        );
        assert_eq!(
            websocket_uri(json!({"mode": "disabled"}), &http_targets),
            "wss://app/socket"
        );
    }

    fn forwarded_cookie_header(values: &[&str]) -> Option<String> {
        let mut request = Request::builder();
        for value in values {
            request = request.header(http::header::COOKIE, *value);
        }
        cookie_header_for_target(&request.finish()).unwrap()
    }

    #[test]
    fn accept_encoding_passes_through_except_for_pages() {
        let req = |accept: &str| {
            Request::builder()
                .header(http::header::ACCEPT, accept)
                .header(http::header::ACCEPT_ENCODING, "br, gzip")
                .finish()
        };
        assert_eq!(target_accept_encoding(&req("*/*")), "br, gzip");
        assert_eq!(
            target_accept_encoding(&req("text/html,application/xhtml+xml,*/*;q=0.8")),
            "identity"
        );
        assert_eq!(
            target_accept_encoding(&Request::builder().finish()),
            "identity"
        );
    }

    #[test]
    fn client_forwarding_headers_are_not_copied() {
        let req = Request::builder()
            .header(&X_FORWARDED_FOR, "203.0.113.10")
            .header(&X_FORWARDED_HOST, "evil.example")
            .header(&X_FORWARDED_PROTO, "https")
            .header(http::header::FORWARDED, "for=203.0.113.10")
            .header("x-real-ip", "203.0.113.10")
            .header("x-custom", "kept")
            .finish();
        let copied = copy_server_request(&req, http::Request::builder())
            .unwrap()
            .body(())
            .unwrap();
        let names: Vec<_> = copied.headers().keys().map(HeaderName::as_str).collect();
        assert_eq!(names, ["x-custom"]);
    }

    #[test]
    fn warpgate_ticket_is_not_copied_to_the_target() {
        let copied_authorization = |values: &[&str]| {
            let mut req = Request::builder().header(&X_WARPGATE_TICKET, "secret");
            for value in values {
                req = req.header(http::header::AUTHORIZATION, *value);
            }
            let copied = copy_server_request(&req.finish(), http::Request::builder())
                .unwrap()
                .body(())
                .unwrap();
            assert!(!copied.headers().contains_key(&X_WARPGATE_TICKET));
            copied
                .headers()
                .get(http::header::AUTHORIZATION)
                .map(|v| v.to_str().unwrap().to_owned())
        };
        assert_eq!(copied_authorization(&["Warpgate secret"]), None);
        assert_eq!(copied_authorization(&["warpgate secret"]), None);
        assert_eq!(
            copied_authorization(&["Warpgate secret", "Basic dXNlcjpwYXNz"]),
            Some("Basic dXNlcjpwYXNz".to_owned())
        );
        assert_eq!(
            copied_authorization(&["Bearer target-token"]),
            Some("Bearer target-token".to_owned())
        );
    }

    #[test]
    fn request_cookie_header_omits_only_warpgate_session() {
        assert_eq!(
            forwarded_cookie_header(&[
                "target-session=one; warpgate-http-session=secret",
                "warpgate-http-session-extra=two; Warpgate-Http-Session=three",
            ]),
            Some(
                "target-session=one; warpgate-http-session-extra=two; Warpgate-Http-Session=three"
                    .to_string()
            )
        );
    }

    #[test]
    fn request_cookie_header_is_reserialized() {
        assert_eq!(
            forwarded_cookie_header(&[
                " first = value ; warpgate-http-session=secret; token=abc== "
            ]),
            Some("first=value; token=abc==".to_string())
        );
    }

    #[test]
    fn request_cookie_header_is_omitted_without_target_cookies() {
        assert_eq!(
            forwarded_cookie_header(&["warpgate-http-session=secret"]),
            None
        );
    }

    /// Cookies a browser may hold, but that are no name and value pair
    #[test]
    fn a_cookie_that_cannot_be_read_does_not_fail_the_request() {
        assert_eq!(
            forwarded_cookie_header(&["first=1; nameless; =empty; second=2"]),
            Some("first=1; second=2".to_string())
        );

        let req = Request::builder()
            .header(
                http::header::COOKIE,
                HeaderValue::from_bytes(b"first=1; bad=\xff; second=2").unwrap(),
            )
            .finish();
        assert_eq!(
            cookie_header_for_target(&req).unwrap(),
            Some("first=1; second=2".to_string())
        );
    }

    fn redirected(target: &str, requested: &'static str, location: &str) -> String {
        let mut resp = poem::Response::builder()
            .header(http::header::LOCATION, location)
            .body(());
        let options = make_options(target);
        rewrite_response(&mut resp, &options, &Uri::from_static(requested), None).unwrap();
        String::from_utf8(
            resp.headers()
                .get(http::header::LOCATION)
                .unwrap()
                .as_bytes()
                .to_vec(),
        )
        .unwrap()
    }

    #[test]
    fn a_redirect_to_the_target_stays_on_warpgate_however_it_is_written() {
        for (target, requested, location) in [
            (
                "http://App.internal",
                "http://App.internal/a",
                "http://app.internal/x",
            ),
            ("https://app:443", "https://app:443/a", "https://app/x"),
            ("http://user:s3cret@app", "http://app/a", "http://app/x"),
            ("http://app", "http://app/a", "https://app/x"),
            ("http://app:8080", "http://app:8080/a", "http://app:8080/x"),
            ("http://app:8080", "http://app:8080/a", "x"),
        ] {
            assert_eq!(
                redirected(target, requested, location),
                "/x",
                "{target} {location}"
            );
        }
    }

    #[test]
    fn a_redirect_elsewhere_is_left_as_it_is() {
        for location in [
            "http://other/x",
            "http://app:9000/x",
            // Not a URL at all
            "http://[oops",
        ] {
            assert_eq!(redirected("http://app", "http://app/a", location), location);
        }
    }

    #[test]
    fn a_rewritten_redirect_keeps_its_fragment_and_its_server() {
        assert_eq!(
            redirected("http://app", "http://app/a", "/#/login?x=1"),
            "/#/login?x=1"
        );
        // A path starting `//` must not turn into another server's address
        assert_eq!(
            redirected("http://app", "http://app/a", "http://app//evil.example/x"),
            "/.//evil.example/x"
        );
    }

    /// The `Location` the browser gets and where it is told it leads
    fn redirect(
        options: &TargetHTTPOptions,
        location: &str,
        client_host: Option<&str>,
    ) -> (String, Option<Redirected>) {
        let mut resp = poem::Response::builder()
            .status(StatusCode::FOUND)
            .header(http::header::LOCATION, location)
            .body(());
        let requested = Uri::from_static("http://10.0.0.5:8080/a");
        let redirected = rewrite_response(&mut resp, options, &requested, client_host).unwrap();
        let header = resp.headers().get(http::header::LOCATION).unwrap();
        (header.to_str().unwrap().to_owned(), redirected)
    }

    #[test]
    fn a_redirect_to_another_address_of_the_target_stays_on_warpgate() {
        let mut options = make_options("http://10.0.0.5:8080");
        options.redirect_hosts = Some(vec![
            " App.Corp.Local ".into(),
            "https://sso.corp.local:8443".into(),
            String::new(),
        ]);
        options.headers = std::collections::HashMap::from([(
            "host".to_string(),
            "intranet.corp.local".to_string(),
        )]);

        for location in [
            "https://app.corp.local/x?y=1",
            "http://app.corp.local/x?y=1",
            "https://sso.corp.local:8443/x?y=1",
            "http://intranet.corp.local/x?y=1",
        ] {
            assert_eq!(
                redirect(&options, location, None),
                ("/x?y=1".into(), Some(Redirected::Within("/x".into()))),
                "{location}"
            );
        }

        for (location, origin) in [
            // Another service on a listed machine
            (
                "https://app.corp.local:9000/x",
                "https://app.corp.local:9000",
            ),
            ("https://sso.corp.local/x", "https://sso.corp.local"),
            (
                "https://login.example.com/x?code=1",
                "https://login.example.com",
            ),
            ("myapp://app.corp.local/x", "myapp:"),
        ] {
            assert_eq!(
                redirect(&options, location, None),
                (location.into(), Some(Redirected::Away(origin.into()))),
                "{location}"
            );
        }
    }

    #[test]
    fn a_redirect_built_from_the_browsers_host_stays_on_warpgate() {
        let options = make_options("http://10.0.0.5:8080");
        for location in [
            // The port dropped, the scheme lowered, the target's own port added
            "https://gw.example/x",
            "http://gw.example/x",
            "https://gw.example:8888/x",
            "https://gw.example:8080/x",
        ] {
            assert_eq!(
                redirect(&options, location, Some("gw.example:8888")).0,
                "/x",
                "{location}"
            );
        }
        let elsewhere = "https://gw.example:9000/x";
        assert_eq!(
            redirect(&options, elsewhere, Some("gw.example:8888")).0,
            elsewhere
        );
    }

    #[test]
    fn leaving_warpgate_is_logged_with_the_server_alone() {
        let (log, _guard) = Log::capture();
        let options = make_options("http://10.0.0.5:8080");

        redirect(
            &options,
            "https://login.example.com/authorize?code=s3cret",
            None,
        );

        let logged = log.text();
        assert!(logged.starts_with("INFO"), "{logged}");
        assert!(logged.contains("https://login.example.com"), "{logged}");
        assert!(!logged.contains("authorize"), "{logged}");
        assert!(!logged.contains("s3cret"), "{logged}");
    }

    #[test]
    fn a_body_without_a_content_length_is_still_sent() {
        let bare = Request::builder().finish();
        assert!(has_body(&bare, &Body::from_string("data".into())));
        assert!(!has_body(&bare, &Body::empty()));
        let announced = Request::builder()
            .header(http::header::CONTENT_LENGTH, "0")
            .finish();
        assert!(has_body(&announced, &Body::empty()));
    }

    #[tokio::test]
    async fn page_over_the_embed_limit_passes_through_unmodified() {
        let mut page = b"<html><head></head><body>".to_vec();
        page.resize(MAX_EMBED_PAGE_BYTES + 1, b'x');
        let chunks: Vec<_> = page
            .chunks(64 * 1024)
            .map(|chunk| Ok::<_, std::io::Error>(chunk.to_vec()))
            .collect();
        let upstream: reqwest::Response = http::Response::builder()
            .header(http::header::CONTENT_TYPE, "text/html")
            .body(reqwest::Body::wrap_stream(futures::stream::iter(chunks)))
            .unwrap()
            .into();

        let mut response: Response = "".into();
        copy_client_response(&upstream, &mut response);
        let (_close_tx, close_rx) = broadcast::channel(1);
        let log = ResponseLog::new(&Request::default(), StatusCode::OK, Instant::now());
        copy_client_body(
            upstream,
            &mut response,
            Some("app.example.com"),
            close_rx,
            None,
            log,
        )
        .await
        .unwrap();

        assert_eq!(response.content_type(), Some("text/html"));
        assert_eq!(response.into_body().into_bytes().await.unwrap(), page);
    }

    #[test]
    fn a_page_is_told_only_the_addresses_listed_for_its_target() {
        let mut options = make_options("https://user:secret@app.corp.local:8443/base");
        options.headers = std::collections::HashMap::from([(
            "Host".to_string(),
            "intranet.corp.local".to_string(),
        )]);
        assert_eq!(listed_addresses(&options), "");

        options.redirect_hosts = Some(
            [
                "https://public.example.com:8443/path",
                "10.0.0.5:80",
                "not a host",
                "x\"y",
            ]
            .map(String::from)
            .to_vec(),
        );
        assert_eq!(
            listed_addresses(&options),
            "public.example.com:8443,10.0.0.5"
        );
    }

    fn make_options(url: &str) -> TargetHTTPOptions {
        TargetHTTPOptions {
            url: url.to_string(),
            tls: Default::default(),
            headers: Default::default(),
            external_host: None,
            redirect_hosts: None,
        }
    }

    #[test]
    fn rewrite_request_replaces_websocket_host() {
        let mut options = make_options("http://ingress.internal");
        options.headers = std::collections::HashMap::from([(
            "Host".to_string(),
            "backend.example.com".to_string(),
        )]);

        let request = rewrite_request(
            http::Request::builder().header(http::header::HOST, "ingress.internal"),
            &options,
        )
        .unwrap()
        .body(())
        .unwrap();

        let hosts = request
            .headers()
            .get_all(http::header::HOST)
            .iter()
            .map(|value| value.to_str().unwrap())
            .collect::<Vec<_>>();
        assert_eq!(hosts, ["backend.example.com"]);
    }

    #[test]
    fn rewrite_response_strips_cookie_domain() {
        let mut resp = poem::Response::builder()
            .header(
                http::header::SET_COOKIE,
                "lsws_uid=abc; HttpOnly; Secure; Path=/; Domain=100.0.0.1",
            )
            .body(());

        let options = make_options("https://100.0.0.1:7080");
        let source_uri = Uri::try_from("https://100.0.0.1:7080/login.php").unwrap();

        rewrite_response(&mut resp, &options, &source_uri, None).unwrap();

        let cookie_headers: Vec<_> = resp
            .headers()
            .get_all(http::header::SET_COOKIE)
            .iter()
            .map(|v| v.to_str().unwrap().to_string())
            .collect();

        assert_eq!(cookie_headers.len(), 1);
        let cookie = Cookie::parse(cookie_headers[0].as_str()).unwrap();
        assert_eq!(cookie.name(), "lsws_uid");
        assert_eq!(cookie.value(), "abc");
        assert_eq!(cookie.domain(), None);
        assert_eq!(cookie.path(), Some("/"));
        assert_eq!(cookie.http_only(), Some(true));
        assert_eq!(cookie.secure(), Some(true));
    }

    fn rewrite_cookie(set_cookie: &str) -> Cookie<'static> {
        let mut resp = poem::Response::builder()
            .header(http::header::SET_COOKIE, set_cookie)
            .body(());
        let options = make_options("https://100.0.0.1:7080");
        let source_uri = Uri::try_from("https://100.0.0.1:7080/index.php").unwrap();
        rewrite_response(&mut resp, &options, &source_uri, None).unwrap();
        let cookie_headers: Vec<_> = resp
            .headers()
            .get_all(http::header::SET_COOKIE)
            .iter()
            .map(|v| v.to_str().unwrap().to_string())
            .collect();
        assert_eq!(cookie_headers.len(), 1);
        Cookie::parse(cookie_headers[0].clone()).unwrap()
    }

    #[test]
    fn rewrite_response_drops_session_and_unparseable_cookies() {
        let mut resp = poem::Response::builder()
            .header(
                http::header::SET_COOKIE,
                format!("{SESSION_COOKIE_NAME}=planted; Path=/"),
            )
            .header(http::header::SET_COOKIE, "no-equals-sign")
            .header(http::header::SET_COOKIE, "app=1; Path=/")
            .body(());
        let options = make_options("https://100.0.0.1:7080");
        let source_uri = Uri::try_from("https://100.0.0.1:7080/").unwrap();
        rewrite_response(&mut resp, &options, &source_uri, None).unwrap();
        let cookies: Vec<_> = resp
            .headers()
            .get_all(http::header::SET_COOKIE)
            .iter()
            .collect();
        assert_eq!(cookies, ["app=1; Path=/"]);
    }

    #[test]
    fn a_dropped_response_cookie_is_never_logged() {
        let (log, _guard) = Log::capture();
        let mut resp = poem::Response::builder()
            .header(
                http::header::SET_COOKIE,
                format!("{SESSION_COOKIE_NAME}=s3cret-planted; Path=/"),
            )
            .header(http::header::SET_COOKIE, "s3cret-without-equals-sign")
            .body(());
        let options = make_options("https://app");
        rewrite_response(&mut resp, &options, &Uri::from_static("https://app/"), None).unwrap();

        let logged = log.text();
        assert!(logged.contains("Dropped a response cookie"), "{logged}");
        assert!(!logged.contains("s3cret"), "{logged}");
    }

    #[test]
    fn a_rewritten_redirect_logs_no_query_string() {
        let (log, _guard) = Log::capture();
        let mut resp = poem::Response::builder()
            .header(http::header::LOCATION, "http://app/callback?code=s3cret")
            .body(());
        let options = make_options("http://app");
        rewrite_response(
            &mut resp,
            &options,
            &Uri::from_static("http://app/login?state=s3cret"),
            None,
        )
        .unwrap();

        assert_eq!(
            resp.headers().get(http::header::LOCATION).unwrap(),
            "/callback?code=s3cret"
        );
        let logged = log.text();
        assert!(logged.contains("/callback"), "{logged}");
        assert!(!logged.contains("s3cret"), "{logged}");
    }

    #[test]
    fn a_logged_request_carries_no_query_string() {
        let (log, _guard) = Log::capture();
        warpgate_common_http::logging::log_request_result(
            &http::Method::GET,
            &Uri::from_static("/@warpgate/api/sso/return?code=s3cret&state=s3cret"),
            None,
            StatusCode::OK,
        );

        let logged = log.text();
        assert!(logged.contains("/@warpgate/api/sso/return"), "{logged}");
        assert!(!logged.contains("s3cret"), "{logged}");
    }

    #[tokio::test]
    async fn a_target_failure_is_logged_once_with_its_stage_and_answered_safely() {
        let (log, _guard) = Log::capture();
        let req = Request::builder()
            .uri(Uri::from_static("/app?token=s3cret"))
            .header(http::header::ACCEPT, "text/html")
            .finish();

        let response = target_failure(
            &req,
            UpstreamFailure::Refused,
            "tcp connect error: 10.1.2.3 refused",
            Instant::now(),
        );

        assert_eq!(response.status(), StatusCode::BAD_GATEWAY);
        let page = response.into_body().into_string().await.unwrap();
        assert!(page.contains("The target refused the connection"), "{page}");
        assert!(!page.contains("10.1.2.3"), "{page}");

        let logged = log.text();
        assert_eq!(
            logged.matches("HTTP target request failed").count(),
            1,
            "{logged}"
        );
        for field in [r#"stage="connect""#, "path=/app", "10.1.2.3 refused"] {
            assert!(logged.contains(field), "{field} missing: {logged}");
        }
        assert!(!logged.contains("s3cret"), "{logged}");
    }

    #[test]
    fn a_refused_upgrade_is_a_refusal_and_a_failed_one_a_fault() {
        for (target_status, level) in [
            (StatusCode::FORBIDDEN, "INFO"),
            (StatusCode::INTERNAL_SERVER_ERROR, "WARN"),
        ] {
            let (log, _guard) = Log::capture();
            let req = Request::builder().uri(Uri::from_static("/socket")).finish();

            let response = upgrade_refused(&req, target_status, Instant::now());

            assert_eq!(response.status(), StatusCode::BAD_GATEWAY);
            let logged = log.text();
            assert!(logged.starts_with(level), "{logged}");
            assert!(logged.contains(r#"stage="upgrade""#), "{logged}");
        }
    }

    #[test]
    fn rewrite_response_keeps_past_expiration() {
        // A past-dated deletion cookie would otherwise drop the live session
        // cookie and cause a login loop. https://github.com/warp-tech/warpgate/issues/2112
        let cookie =
            rewrite_cookie("lsws_uid=deleted; Path=/; Expires=Thu, 01 Jan 1970 00:00:00 GMT");
        assert_eq!(cookie.value(), "deleted");
        assert!(matches!(
            cookie.expires(),
            Some(cookie::Expiration::DateTime(_))
        ));
    }

    #[test]
    fn rewrite_response_removes_future_expiration() {
        // A future expiry is dropped, so the cookie only lives for the browser session.
        let cookie = rewrite_cookie("lsws_uid=abc; Path=/; Expires=Tue, 01 Jan 2999 00:00:00 GMT");
        assert_eq!(cookie.expires(), None);
    }

    fn strip(pq: &str) -> String {
        strip_warpgate_internal_query_params(&PathAndQuery::from_str(pq).unwrap())
            .unwrap()
            .to_string()
    }

    #[test]
    fn strip_reserved_query_params() {
        assert_eq!(strip("/"), "/");
        assert_eq!(strip("/?a=1&b=2"), "/?a=1&b=2");
        assert_eq!(strip("/?warpgate-target=es"), "/");
        assert_eq!(strip("/search?warpgate-target=es&q=x"), "/search?q=x");
        assert_eq!(strip("/?q=x&warpgate-ticket=abc"), "/?q=x");
        assert_eq!(strip("/?warpgate-target=a&warpgate-ticket=b"), "/");
        assert_eq!(strip("/?warpgate%2Dtarget=a&q=x"), "/?q=x");
    }

    #[test]
    fn strip_keeps_other_query_bytes() {
        assert_eq!(strip("/?eyJhIjoxfQ=="), "/?eyJhIjoxfQ==");
        assert_eq!(strip("/c?eyJ+/w==&warpgate-ticket=t"), "/c?eyJ+/w==");
        assert_eq!(strip("/?a=%20b&c=d+e"), "/?a=%20b&c=d+e");
        assert_eq!(strip("/?flag&x=1"), "/?flag&x=1");
        assert_eq!(strip("/?a=1&&b=2"), "/?a=1&&b=2");
    }
}
