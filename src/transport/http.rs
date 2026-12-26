//! Explicit smart-HTTP discovery and RPC exchanges.
//!
//! Resolve [`HttpSettings`] from a selected [`crate::remote::Destination`], [`crate::Config`], and
//! explicit [`HttpEnvironment`], then construct [`HttpRemote::configured`] for fetch or push
//! adapters. [`HttpRemote::with_credentials`] attaches an application-approved credential session.
//! [`TransportControl`] supplies cancellation and a deadline for owned
//! waits; the application owns the Tokio runtime and synchronous fetch validation worker.
//!
//! [`HttpRemote`] binds credentials to one repository URL. Over HTTP/1.1, upload-pack (fetch and
//! discovery) speaks v0, v1 or v2 as selected by [`HttpRemote::with_protocol`]; receive-pack (push)
//! speaks v0/v1. [`HttpSettings`] resolves a [`crate::remote::Destination`], HTTP configuration
//! and explicit application environment. The legacy [`HttpRemote::new`] remains an explicit,
//! redirect-free constructor. Cookies, automatic mutating retries and HTTP content compression are
//! disabled.
//!
//! # Example
//!
//! List the references of a named remote without transferring objects. Its URL, `http.*` policy and
//! proxy settings come from configuration; the application supplies the environment it approves
//! (none here). The caller's Tokio runtime drives the future; the example compiles but does not
//! connect:
//!
//! ```no_run
//! use std::sync::atomic::AtomicBool;
//!
//! use girt::Config;
//! use girt::fetch::{FetchLimits, discover_http};
//! use girt::remote::{ProtocolEnvironment, Remote};
//! use girt::transport::TransportControl;
//! use girt::transport::http::{HttpEnvironment, HttpRemote, HttpSettings};
//!
//! async fn list(config: &Config) -> Result<(), Box<dyn std::error::Error>> {
//!     let origin = Remote::find(config, b"origin")?.ok_or("no origin remote")?;
//!     let destination = origin.fetch_destination(config, &ProtocolEnvironment::default())?;
//!
//!     let environment = HttpEnvironment::default();
//!     let settings =
//!         HttpSettings::resolve_for_remote(config, b"origin", &destination, &environment)?;
//!     let remote = HttpRemote::configured(settings)?;
//!
//!     let cancel = AtomicBool::new(false);
//!     let control = TransportControl::new(&cancel);
//!     let discovery = discover_http(&remote, FetchLimits::default(), control).await?;
//!
//!     for reference in &discovery.advertisement.refs {
//!         let name = String::from_utf8_lossy(reference.name.as_bytes());
//!         println!("{} {name}", reference.id);
//!     }
//!     Ok(())
//! }
//! ```

use std::future::Future;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use reqwest::header::{HeaderMap, HeaderName, HeaderValue};
use reqwest::{Client, Url};

use super::TransportControl;
use crate::remote::CredentialSession;

mod certificate;
mod configuration;
pub use certificate::{CertificateCheck, CertificateDecision, CertificateError, ServerCertificate};
pub use configuration::{HttpEnvironment, HttpSettings, TlsPaths};

/// One repository endpoint and explicit headers, usable with [`crate::fetch::receive_http`] and
/// [`crate::push::send_http`]. No URL or headers are included in Debug output or transport errors.
///
/// Construct it with [`Self::configured`] to follow the repository's `http.*` configuration, or
/// with [`Self::new`] to supply headers yourself. Construction performs no network I/O, so an
/// endpoint can be built and checked before any runtime is involved.
///
/// # Examples
///
/// ```
/// use girt::Config;
/// use girt::remote::{ProtocolEnvironment, Remote};
/// use girt::transport::RequestedProtocol;
/// use girt::transport::http::{HttpEnvironment, HttpRemote, HttpSettings};
///
/// let config = Config::parse(b"[remote \"origin\"]\nurl = https://example.com/project.git\n")?;
/// let origin = Remote::find(&config, b"origin")?.expect("configured");
/// let destination = origin.fetch_destination(&config, &ProtocolEnvironment::default())?;
///
/// let settings = HttpSettings::resolve_for_remote(
///     &config,
///     b"origin",
///     &destination,
///     &HttpEnvironment::default(),
/// )?;
/// let remote = HttpRemote::configured(settings)?.with_protocol(RequestedProtocol::V2);
/// assert_eq!(remote.protocol(), RequestedProtocol::V2);
/// # Ok::<(), Box<dyn std::error::Error>>(())
/// ```
///
/// Network methods require a Tokio runtime with I/O and time enabled. Cancellation is polled every
/// 20 ms during network waits; absolute deadlines cover discovery and RPC waits without being reset
/// by traffic. Scheduling and synchronous callbacks/pack validation can delay observation. Dropping
/// a push future after polling may abandon an in-flight mutation without producing a report: prefer
/// setting [`TransportControl::cancel`] and awaiting its uncertain result. Only a challenged
/// discovery GET can retry, once, with a bound credential session.
/// OS DNS resolution may finish in Tokio's resolver pool after the network future is cancelled;
/// girt does not wait for it. Already-buffered writes and server processing cannot be recalled.
///
/// Plain HTTP sends supplied credentials without encryption; use HTTPS on untrusted networks.
/// Helper approval/rejection is synchronous and may block the calling executor thread, including
/// process startup and application callbacks. Run configured operations on an application worker
/// when this latency matters; the session's deadline and cancellation apply to helper processes.
/// Server-controlled Git progress and rejection messages remain untrusted bytes, and should not be
/// logged as trusted diagnostics. This type emits no logs of its own.
///
/// Response headers are limited to 64 fields and 16 KiB of names/values. Hyper also bounds its
/// HTTP/1 parser buffer (currently about 400 KiB); that allocation precedes the stricter byte
/// check. Request URL length is limited to 8192 bytes and supplied headers to 16 KiB. Body limits
/// come from fetch/push options. Library/TLS/socket buffers and allocator overhead are separate
/// from retained body budgets. Concurrent calls have independent budgets: callers bound
/// concurrency. Futures are `Send` when the fetch selection callback is `Send`; all borrowed inputs
/// must live until completion. No hidden Tokio runtime or detached CPU validation task is created.
pub struct HttpRemote {
    client: Client,
    base: Url,
    headers: HeaderMap,
    credential: Option<Arc<CredentialSession>>,
    credential_approved: Mutex<bool>,
    follow_initial_redirect: bool,
    redirected_base: Mutex<Option<Url>>,
    protocol: super::RequestedProtocol,
}

impl std::fmt::Debug for HttpRemote {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("HttpRemote").finish_non_exhaustive()
    }
}

/// Sanitized HTTP failures. Response bodies, URLs, header values and underlying client diagnostic
/// strings are deliberately excluded because they may contain credentials.
///
/// Constructing an endpoint fails with [`Configuration`](Self::Configuration) or
/// [`Limit`](Self::Limit), before any request; configuration and policy checks during discovery,
/// such as a refused redirect, can also report `Configuration`. For a push, the receive-pack POST
/// is the boundary: errors during discovery arrive
/// inside [`PushError::NotSent`](crate::push::PushError::NotSent), and errors once the POST has
/// started inside [`PushError::Uncertain`](crate::push::PushError::Uncertain), because the server
/// may have applied it.
///
/// - [`Configuration`](Self::Configuration): the endpoint, headers, TLS settings, proxy or a
///   redirect is unacceptable. Fix the configuration; retrying won't help.
/// - [`Status`](Self::Status): the server answered with something other than `200`. A `401` after
///   credentials were supplied means they were rejected; `404` usually means a wrong URL.
/// - [`Network`](Self::Network): DNS, connection, TLS or framing failed, including untrusted
///   certificates. Retrying may help for transient failures.
/// - [`Protocol`](Self::Protocol): the response is not a smart Git HTTP response, for example a
///   login page from a proxy or a dumb-HTTP server.
/// - [`Limit`](Self::Limit): either a response exceeded a budget the caller chose, such as
///   [`FetchLimits`](crate::fetch::FetchLimits), or an input exceeded one of girt's fixed caps: CA
///   bundles (1 MiB), supplied headers (16 KiB), proxy credentials, redirects or credential size.
///   For a fixed cap, shrink the input; raising a transfer budget won't help.
/// - [`Cancelled`](Self::Cancelled) and [`Deadline`](Self::Deadline): the caller's control stopped
///   the exchange.
/// - [`Credential`](Self::Credential): a credential helper failed, was cancelled or timed out while
///   the adapter reported the server's answer to it. That answer stands: after a successful
///   response the credential was accepted, so don't treat this as a rejected credential, and it
///   does not by itself justify retrying the transfer.
///
/// # Examples
///
/// ```
/// use girt::transport::http::{HttpError, HttpRemote};
///
/// // Credentials in the URL are refused; pass them as a header or credential session instead.
/// let result = HttpRemote::new("https://alice:secret@example.com/repo.git", &[], &[]);
/// assert!(matches!(result, Err(HttpError::Configuration(_))));
/// // The error never repeats the URL or the secret.
/// assert!(!result.unwrap_err().to_string().contains("secret"));
/// ```
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum HttpError {
    /// Invalid endpoint, header or trust configuration; no request was sent.
    #[error("invalid HTTP configuration: {0}")]
    Configuration(&'static str),
    /// A configured `http.*` setting that affects security or routing isn't supported; no request
    /// was sent. This names the setting without its value, which may be private.
    #[error("unsupported HTTP setting: http.{0}")]
    UnsupportedSetting(String),
    /// Credential helper lifecycle failed. Its configured values and process output are redacted.
    #[error("HTTP credential lifecycle failed")]
    Credential(#[from] crate::remote::CredentialError),
    /// Status other than 200, including refused redirects, authentication rejection and errors.
    #[error("HTTP status {0}")]
    Status(u16),
    /// Wrong/missing/duplicate media type, unsupported content encoding, or malformed service
    /// prelude.
    #[error("invalid smart HTTP response: {0}")]
    Protocol(&'static str),
    /// Bounded request, response or headers exceeded the caller's budget.
    #[error("HTTP limit exceeded: {0}")]
    Limit(&'static str),
    /// DNS, connection, TLS validation, HTTP framing or body transport failed. No raw cause is
    /// exposed.
    #[error("HTTP network or TLS failure")]
    Network,
    /// Caller cancellation observed during a network wait.
    #[error("HTTP cancelled")]
    Cancelled,
    /// Absolute transport deadline expired.
    #[error("HTTP deadline expired")]
    Deadline,
}

/// Configured CA bundles replace platform roots; the explicit legacy constructor adds roots.
struct Tls<'a> {
    roots: TrustRoots<'a>,
    // Client certificate and key PEM.
    identity: Option<&'a [u8]>,
    verify: bool,
    check: Option<Arc<dyn CertificateCheck>>,
}

enum TrustRoots<'a> {
    Configured(&'a [&'a [u8]]),
    Additional(&'a [&'a [u8]]),
}

impl TrustRoots<'_> {
    fn configure(
        self,
        builder: reqwest::ClientBuilder,
    ) -> Result<reqwest::ClientBuilder, HttpError> {
        let bundles = match self {
            Self::Configured(bundles) | Self::Additional(bundles) => bundles,
        };
        if bundles.is_empty() {
            return Ok(builder);
        }
        let mut certificates = Vec::new();
        let mut bytes = 0usize;
        for bundle in bundles {
            bytes = bytes.saturating_add(bundle.len());
            if bytes > 1024 * 1024 {
                return Err(HttpError::Limit("trust roots"));
            }
            let parsed = reqwest::Certificate::from_pem_bundle(bundle)
                .map_err(|_| HttpError::Configuration("trust roots"))?;
            if parsed.is_empty() {
                return Err(HttpError::Configuration("empty trust roots"));
            }
            certificates.extend(parsed);
        }
        Ok(match self {
            Self::Configured(_) => builder.tls_certs_only(certificates),
            Self::Additional(_) => builder.tls_certs_merge(certificates),
        })
    }
}

// PEM bundles as DER certificates, with the same limits as `TrustRoots::configure`.
fn pem_certificates(
    bundles: &[&[u8]],
) -> Result<Vec<rustls::pki_types::CertificateDer<'static>>, HttpError> {
    use rustls::pki_types::pem::PemObject;
    let mut certificates = Vec::new();
    let mut bytes = 0usize;
    for bundle in bundles {
        bytes = bytes.saturating_add(bundle.len());
        if bytes > 1024 * 1024 {
            return Err(HttpError::Limit("trust roots"));
        }
        let parsed = rustls::pki_types::CertificateDer::pem_slice_iter(bundle)
            .collect::<Result<Vec<_>, _>>()
            .map_err(|_| HttpError::Configuration("trust roots"))?;
        if parsed.is_empty() {
            return Err(HttpError::Configuration("empty trust roots"));
        }
        certificates.extend(parsed);
    }
    Ok(certificates)
}

// Git sends `http.userAgent` (or its default) first, then `http.extraHeader` fields in order; an
// extra `User-Agent` replaces the agent. Fields that frame or route the request are refused.
fn configured_headers(settings: &HttpSettings) -> Result<HeaderMap, HttpError> {
    let mut headers = HeaderMap::new();
    let agent = settings
        .user_agent
        .clone()
        .unwrap_or_else(|| format!("girt/{}", env!("CARGO_PKG_VERSION")));
    let mut bytes = "user-agent".len().saturating_add(agent.len());
    if bytes > 16 * 1024 {
        return Err(HttpError::Limit("request headers"));
    }
    headers.insert(
        reqwest::header::USER_AGENT,
        HeaderValue::from_str(&agent).map_err(|_| HttpError::Configuration("user agent"))?,
    );
    let mut replaced_agent = false;
    for (name, value) in &settings.extra_headers {
        bytes = bytes.saturating_add(name.len()).saturating_add(value.len());
        if bytes > 16 * 1024 {
            return Err(HttpError::Limit("request headers"));
        }
        let name = HeaderName::from_bytes(name.as_bytes())
            .map_err(|_| HttpError::Configuration("extra header name"))?;
        if RESERVED_HEADERS.contains(&name.as_str()) {
            return Err(HttpError::Configuration(
                "extra header overrides protocol header",
            ));
        }
        let mut value = HeaderValue::from_str(value)
            .map_err(|_| HttpError::Configuration("extra header value"))?;
        value.set_sensitive(true);
        if name == reqwest::header::USER_AGENT && !replaced_agent {
            replaced_agent = true;
            headers.insert(name, value);
        } else {
            headers.append(name, value);
        }
    }
    Ok(headers)
}

// Fields girt sets itself or that change how the request is framed or routed.
const RESERVED_HEADERS: &[&str] = &[
    "accept",
    "accept-encoding",
    "connection",
    "content-encoding",
    "content-length",
    "content-type",
    "expect",
    "git-protocol",
    "host",
    "keep-alive",
    "proxy-authorization",
    "proxy-connection",
    "te",
    "trailer",
    "transfer-encoding",
    "upgrade",
];

// Explicit `HttpRemote::new` headers are limited to fields with no protocol meaning.
fn explicit_headers(headers: &[(&str, &str)]) -> Result<HeaderMap, HttpError> {
    let mut supplied = HeaderMap::new();
    let mut bytes = 0usize;
    for &(name, value) in headers {
        bytes = bytes.saturating_add(name.len()).saturating_add(value.len());
        if bytes > 16 * 1024 {
            return Err(HttpError::Limit("request headers"));
        }
        let name = HeaderName::from_bytes(name.as_bytes())
            .map_err(|_| HttpError::Configuration("header name"))?;
        if name != "authorization" && name != "user-agent" && !name.as_str().starts_with("x-") {
            return Err(HttpError::Configuration(
                "header is not Authorization, User-Agent or X-*",
            ));
        }
        let mut value =
            HeaderValue::from_str(value).map_err(|_| HttpError::Configuration("header value"))?;
        value.set_sensitive(true);
        if supplied.insert(name, value).is_some() {
            return Err(HttpError::Configuration("duplicate header"));
        }
    }
    Ok(supplied)
}

impl HttpRemote {
    /// Builds an HTTP connection from a resolved destination and explicit policy inputs.
    ///
    /// [`HttpSettings::resolve`] validates policy before a request can begin. Supplied CA bundles
    /// replace platform roots; absent bundles use the rustls platform verifier.
    ///
    /// # Errors
    ///
    /// Rejects invalid endpoints, empty/malformed CA bundles and client configuration failures.
    /// Errors omit supplied URLs, certificates and credentials.
    pub fn configured(settings: HttpSettings) -> Result<Self, HttpError> {
        let roots: Vec<_> = settings.roots.iter().map(Vec::as_slice).collect();
        let mut remote = Self::build(
            &settings.url,
            configured_headers(&settings)?,
            Tls {
                roots: TrustRoots::Configured(&roots),
                identity: settings.client_identity.as_deref(),
                verify: settings.verify_tls,
                check: settings.certificate_check.clone(),
            },
            settings.proxy.as_deref(),
            settings.no_proxy.as_deref(),
            settings.proxy_credentials.as_ref(),
        )?;
        remote.follow_initial_redirect = settings.follow_initial_redirect;
        Ok(remote)
    }

    /// Binds one filled helper session to exactly this repository origin and path.
    ///
    /// The session must be obtained through application-approved helpers or prompting before
    /// entering the async transport. A mismatched scope is refused before any request. Discovery
    /// first tries anonymously, then uses Basic authentication only when a 401 challenge advertises
    /// Basic. Subsequent requests send that credential only to the same origin; credential-bearing
    /// redirects remain disabled.
    ///
    /// # Errors
    ///
    /// Returns [`HttpError::Configuration`] for mismatched credential scope, incomplete
    /// credentials, an existing Authorization header, a previously recorded redirect, or
    /// poisoned internal state. This method sends no request and consumes both the remote and
    /// session on failure.
    pub fn with_credentials(mut self, session: CredentialSession) -> Result<Self, HttpError> {
        if self
            .redirected_base
            .lock()
            .map_err(|_| HttpError::Configuration("redirect state"))?
            .is_some()
        {
            return Err(HttpError::Configuration("credential scope after redirect"));
        }
        let context = session.context();
        let authority = match self.base.port() {
            Some(port) => format!("{}:{port}", self.base.host_str().unwrap_or_default()),
            None => self.base.host_str().unwrap_or_default().to_owned(),
        };
        if context.protocol != self.base.scheme().as_bytes()
            || context.host != authority.as_bytes()
            || context.path.as_deref() != Some(self.base.path().trim_matches('/').as_bytes())
            || !session.credential().complete()
            || self.headers.contains_key("authorization")
        {
            return Err(HttpError::Configuration("credential scope"));
        }
        self.credential = Some(Arc::new(session));
        *self
            .credential_approved
            .lock()
            .map_err(|_| HttpError::Configuration("credential state"))? = false;
        Ok(self)
    }

    /// Selects the upload-pack protocol version requested with a `Git-Protocol` header.
    ///
    /// The default is v0, which sends no header. The header accompanies every upload-pack request,
    /// including redirect and authentication retries, and never a receive-pack request. The server
    /// decides: a v0/v1 response to a v2 request is accepted, so v2 is safe to request from servers
    /// or proxies that ignore the header.
    #[must_use]
    pub fn with_protocol(mut self, protocol: super::RequestedProtocol) -> Self {
        self.protocol = protocol;
        self
    }

    /// The upload-pack protocol version this endpoint requests.
    pub fn protocol(&self) -> super::RequestedProtocol {
        self.protocol
    }

    /// Creates an endpoint with explicit headers and optional additional PEM trust roots.
    ///
    /// Use this when the application manages authentication itself, for example with an OAuth
    /// token. It ignores Git configuration: no proxies, no redirects, and no credential helpers.
    ///
    /// # Examples
    ///
    /// ```
    /// use girt::transport::http::HttpRemote;
    ///
    /// let remote = HttpRemote::new(
    ///     "https://example.com/project.git",
    ///     &[
    ///         ("Authorization", "Bearer example-token"),
    ///         ("User-Agent", "my-app/1.0"),
    ///     ],
    ///     &[],
    /// )?;
    /// // Debug output never shows the URL or headers.
    /// assert!(!format!("{remote:?}").contains("example-token"));
    /// # Ok::<(), girt::transport::http::HttpError>(())
    /// ```
    ///
    /// Headers may be `Authorization`, `User-Agent`, or application-specific `X-*` fields. Values
    /// must be valid single-line HTTP values; all are marked sensitive. No challenge retry occurs:
    /// supply the complete authorization value before calling. Headers apply to both service paths
    /// at this URL. Empty headers and roots use anonymous access and platform trust. Supplied PEM
    /// bundles must contain certificates and total at most 1 MiB.
    ///
    /// # Errors
    ///
    /// Rejects non-HTTP(S) URLs, embedded userinfo (including empty userinfo), queries, fragments,
    /// malformed headers, protocol/routing header overrides and invalid certificates. Errors never
    /// include supplied values. Redirects are rejected even within the same origin.
    pub fn new(url: &str, headers: &[(&str, &str)], roots: &[&[u8]]) -> Result<Self, HttpError> {
        Self::build(
            url,
            explicit_headers(headers)?,
            Tls {
                roots: TrustRoots::Additional(roots),
                identity: None,
                verify: true,
                check: None,
            },
            None,
            None,
            None,
        )
    }

    fn build(
        url: &str,
        supplied: HeaderMap,
        tls: Tls<'_>,
        proxy: Option<&str>,
        no_proxy: Option<&str>,
        proxy_credentials: Option<&(String, String)>,
    ) -> Result<Self, HttpError> {
        if url.len() > 8192
            || url
                .bytes()
                .any(|b| b.is_ascii_control() || b.is_ascii_whitespace())
        {
            return Err(HttpError::Configuration(
                "repository URL length or whitespace",
            ));
        }
        let mut base = Url::parse(url).map_err(|_| HttpError::Configuration("repository URL"))?;
        let authority = url
            .split_once("://")
            .map(|(_, rest)| rest.split('/').next().unwrap_or(rest));
        if !matches!(base.scheme(), "http" | "https")
            || base.host_str().is_none()
            || !base.username().is_empty()
            || base.password().is_some()
            || authority.is_some_and(|a| a.contains('@'))
            || base.query().is_some()
            || base.fragment().is_some()
        {
            return Err(HttpError::Configuration(
                "repository URL must omit credentials, query and fragment",
            ));
        }
        if !base.path().ends_with('/') {
            base.set_path(&format!("{}/", base.path()));
        }
        let mut builder = Client::builder()
            .tls_backend_rustls()
            .http1_only()
            .http1_max_headers(64)
            .no_proxy()
            .redirect(reqwest::redirect::Policy::none())
            .retry(reqwest::retry::never())
            .no_gzip()
            .no_brotli()
            .no_deflate()
            .no_zstd()
            .pool_max_idle_per_host(0);
        if proxy_credentials.is_some() && proxy.is_none() {
            return Err(HttpError::Configuration("proxy credentials without proxy"));
        }
        if proxy_credentials
            .is_some_and(|(user, password)| user.len().saturating_add(password.len()) > 12 * 1024)
        {
            return Err(HttpError::Limit("proxy credentials"));
        }
        if let Some(proxy) = proxy {
            let mut configured =
                reqwest::Proxy::all(proxy).map_err(|_| HttpError::Configuration("proxy URL"))?;
            if let Some((username, password)) = proxy_credentials {
                configured = configured.basic_auth(username, password);
            }
            if let Some(exclusions) = no_proxy {
                configured = configured.no_proxy(reqwest::NoProxy::from_string(exclusions));
            }
            builder = builder.proxy(configured);
        }
        if let Some(check) = tls.check {
            builder = builder.tls_backend_preconfigured(certificate::client_config(
                &tls.roots,
                tls.identity,
                tls.verify,
                check,
            )?);
        } else {
            builder = Self::configure_tls(builder, tls)?;
        }
        let client = builder
            .build()
            .map_err(|_| HttpError::Configuration("TLS client"))?;
        Ok(Self {
            client,
            base,
            headers: supplied,
            credential: None,
            credential_approved: Mutex::new(false),
            follow_initial_redirect: false,
            redirected_base: Mutex::new(None),
            protocol: super::RequestedProtocol::V0,
        })
    }

    // reqwest's own TLS setup, used when no certificate check is installed.
    fn configure_tls(
        mut builder: reqwest::ClientBuilder,
        tls: Tls<'_>,
    ) -> Result<reqwest::ClientBuilder, HttpError> {
        if !tls.verify {
            builder = builder
                .danger_accept_invalid_certs(true)
                .danger_accept_invalid_hostnames(true);
        }
        builder = tls.roots.configure(builder)?;
        if let Some(identity) = tls.identity {
            let identity = reqwest::Identity::from_pem(identity)
                .map_err(|_| HttpError::Configuration("TLS client certificate"))?;
            builder = builder.identity(identity);
        }
        Ok(builder)
    }

    pub(crate) async fn discover(
        &self,
        service: &str,
        limit: usize,
        control: TransportControl<'_>,
    ) -> Result<(Vec<u8>, usize), HttpError> {
        let mut response = self.exchange(service, None, limit, control).await;
        response.result?;
        let prelude = format!("# service={service}\n");
        let expected = format!("{:04x}{prelude}0000", prelude.len() + 4);
        let wire_bytes = response.body.len();
        if response.body.starts_with(expected.as_bytes()) {
            response.body.drain(..expected.len());
        } else if !(self.protocol == super::RequestedProtocol::V2
            && service == "git-upload-pack"
            && response.body.starts_with(b"000eversion 2\n"))
        {
            // Observed: `git http-backend` omits the service prelude from v2 advertisements.
            return Err(HttpError::Protocol(
                "missing service advertisement (dumb HTTP unsupported)",
            ));
        }
        Ok((response.body, wire_bytes))
    }

    // Keep the valid body prefix on interrupted/truncated RPCs so push can retain acknowledgements.
    pub(crate) async fn exchange(
        &self,
        service: &str,
        body: Option<RequestBody>,
        limit: usize,
        control: TransportControl<'_>,
    ) -> HttpResponse {
        self.exchange_observed(service, body, limit, control, |_| {})
            .await
    }

    // Observers see only the retained, bounded prefix, including on a body-limit failure.
    pub(crate) async fn exchange_observed(
        &self,
        service: &str,
        body: Option<RequestBody>,
        limit: usize,
        control: TransportControl<'_>,
        mut observe: impl FnMut(&[u8]),
    ) -> HttpResponse {
        let mut output = HttpResponse {
            body: Vec::new(),
            result: Ok(()),
        };
        let receive = |chunk: &[u8]| {
            let accepted = chunk.len().min(limit.saturating_sub(output.body.len()));
            output.body.extend_from_slice(&chunk[..accepted]);
            observe(&output.body);
            if accepted < chunk.len() {
                return Err(HttpError::Limit("response body"));
            }
            Ok(())
        };
        output.result = self.transfer(service, body, control, receive).await;
        output
    }

    fn protocol_header(&self, service: &str) -> HeaderMap {
        let mut headers = HeaderMap::new();
        if service == "git-upload-pack"
            && let Some(value) = self.protocol.parameter()
        {
            headers.insert(
                "Git-Protocol",
                reqwest::header::HeaderValue::from_static(value),
            );
        }
        headers
    }

    pub(crate) async fn transfer(
        &self,
        service: &str,
        body: Option<RequestBody>,
        control: TransportControl<'_>,
        mut receive: impl FnMut(&[u8]) -> Result<(), HttpError>,
    ) -> Result<(), HttpError> {
        check(control)?;
        let rpc = body.is_some();
        let effective_base = self
            .redirected_base
            .lock()
            .map_err(|_| HttpError::Configuration("redirect state"))?
            .clone()
            .unwrap_or_else(|| self.base.clone());
        let mut url = effective_base
            .join(if rpc { service } else { "info/refs" })
            .map_err(|_| HttpError::Configuration("service URL"))?;
        if !rpc {
            url.set_query(Some(&format!("service={service}")));
        }
        let media = format!(
            "application/x-{service}-{}",
            if rpc { "result" } else { "advertisement" }
        );
        let mut request = if let Some(body) = body {
            self.client
                .post(url.clone())
                .header("Content-Type", format!("application/x-{service}-request"))
                .header("Content-Length", body.length)
                .body(body.body)
        } else {
            self.client.get(url.clone())
        };
        request = request
            .headers(self.headers.clone())
            .header("Accept", &media)
            .header("Accept-Encoding", "identity")
            .headers(self.protocol_header(service));
        if rpc && let Some(session) = &self.credential {
            request = request.header("Authorization", basic_authorization(session)?);
        }
        let mut response = controlled(request.send(), control)
            .await?
            .map_err(|_| HttpError::Network)?;
        check_header_budget(response.headers())?;
        let mut new_base = None;
        if !rpc
            && self.follow_initial_redirect
            && matches!(response.status().as_u16(), 301 | 302 | 307 | 308)
        {
            let location = response
                .headers()
                .get("location")
                .ok_or(HttpError::Configuration("redirect location"))?
                .to_str()
                .map_err(|_| HttpError::Configuration("redirect location"))?;
            if location.len() > 8192 {
                return Err(HttpError::Limit("redirect location"));
            }
            let redirected = url
                .join(location)
                .map_err(|_| HttpError::Configuration("redirect location"))?;
            let expected_query = format!("service={service}");
            let path = redirected
                .path()
                .strip_suffix("info/refs")
                .ok_or(HttpError::Configuration("redirect service path"))?;
            if redirected.scheme() != url.scheme()
                || redirected.host_str() != url.host_str()
                || redirected.port_or_known_default() != url.port_or_known_default()
                || !redirected.username().is_empty()
                || redirected.password().is_some()
                || redirected.fragment().is_some()
                || redirected.query() != Some(expected_query.as_str())
                || self.credential.is_some()
            {
                return Err(HttpError::Configuration("redirect destination"));
            }
            let mut base = redirected.clone();
            base.set_path(path);
            base.set_query(None);
            let request = self
                .client
                .get(redirected.clone())
                .headers(self.headers.clone())
                .header("Accept", &media)
                .header("Accept-Encoding", "identity")
                .headers(self.protocol_header(service));
            response = controlled(request.send(), control)
                .await?
                .map_err(|_| HttpError::Network)?;
            check_header_budget(response.headers())?;
            url = redirected;
            new_base = Some(base);
        }
        if !rpc
            && response.status().as_u16() == 401
            && let Some(session) = &self.credential
            && offers_basic(response.headers())
        {
            check(control)?;
            let request = self
                .client
                .get(url)
                .headers(self.headers.clone())
                .header("Accept", &media)
                .header("Accept-Encoding", "identity")
                .headers(self.protocol_header(service))
                .header("Authorization", basic_authorization(session)?);
            response = controlled(request.send(), control)
                .await?
                .map_err(|_| HttpError::Network)?;
            check_header_budget(response.headers())?;
            if response.status().as_u16() == 401 {
                self.authentication_result(session, false, control)?;
            } else if response.status().as_u16() == 200 {
                self.authentication_result(session, true, control)?;
            }
        } else if rpc && let Some(session) = &self.credential {
            if response.status().as_u16() == 401 {
                self.authentication_result(session, false, control)?;
            } else if response.status().as_u16() == 200 {
                self.authentication_result(session, true, control)?;
            }
        }
        if response.status().as_u16() != 200 {
            return Err(HttpError::Status(response.status().as_u16()));
        }
        if let Some(base) = new_base {
            *self
                .redirected_base
                .lock()
                .map_err(|_| HttpError::Configuration("redirect state"))? = Some(base);
        }
        // Hyper bounds its HTTP/1 parser buffer independently (currently ~400 KiB). This tighter
        // application limit applies once headers are parsed, before accepting any Git body bytes.
        let mut types = response.headers().get_all("content-type").iter();
        if types
            .next()
            .is_none_or(|v| !v.as_bytes().eq_ignore_ascii_case(media.as_bytes()))
            || types.next().is_some()
        {
            return Err(HttpError::Protocol("media type (dumb HTTP unsupported)"));
        }
        if response.headers().contains_key("content-encoding") {
            return Err(HttpError::Protocol("content encoding"));
        }
        while let Some(chunk) = controlled(response.chunk(), control)
            .await?
            .map_err(|_| HttpError::Network)?
        {
            receive(&chunk)?;
        }
        Ok(())
    }

    fn authentication_result(
        &self,
        session: &CredentialSession,
        accepted: bool,
        control: TransportControl<'_>,
    ) -> Result<(), HttpError> {
        let mut approved = self
            .credential_approved
            .lock()
            .map_err(|_| HttpError::Configuration("credential state"))?;
        if accepted {
            if !*approved {
                session.approve(control.cancel, control.deadline)?;
                *approved = true;
            }
        } else {
            session.reject(control.cancel, control.deadline)?;
            *approved = false;
        }
        Ok(())
    }
}

fn check_header_budget(headers: &HeaderMap) -> Result<(), HttpError> {
    let bytes: usize = headers
        .iter()
        .map(|(name, value)| name.as_str().len().saturating_add(value.len()))
        .sum();
    if bytes > 16 * 1024 {
        return Err(HttpError::Limit("response headers"));
    }
    Ok(())
}

fn offers_basic(headers: &HeaderMap) -> bool {
    headers.get_all("www-authenticate").iter().any(|value| {
        let bytes = value.as_bytes();
        bytes
            .get(..5)
            .is_some_and(|scheme| scheme.eq_ignore_ascii_case(b"Basic"))
            && bytes.get(5).is_none_or(u8::is_ascii_whitespace)
    })
}

fn basic_authorization(session: &CredentialSession) -> Result<HeaderValue, HttpError> {
    let credential = session.credential();
    let username = credential
        .username
        .as_deref()
        .ok_or(HttpError::Configuration("incomplete credential"))?;
    let password = credential
        .password
        .as_deref()
        .ok_or(HttpError::Configuration("incomplete credential"))?;
    if username.contains(&b':') || username.contains(&0) || password.contains(&0) {
        return Err(HttpError::Configuration("Basic credential syntax"));
    }
    if username.len().saturating_add(password.len()) > 12 * 1024 {
        return Err(HttpError::Limit("Basic credential"));
    }
    let mut raw = Vec::with_capacity(username.len() + password.len() + 1);
    raw.extend_from_slice(username);
    raw.push(b':');
    raw.extend_from_slice(password);
    let alphabet = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut value = String::with_capacity(6 + raw.len().div_ceil(3) * 4);
    value.push_str("Basic ");
    for chunk in raw.chunks(3) {
        let n = u32::from(chunk[0]) << 16
            | u32::from(*chunk.get(1).unwrap_or(&0)) << 8
            | u32::from(*chunk.get(2).unwrap_or(&0));
        value.push(alphabet[((n >> 18) & 63) as usize] as char);
        value.push(alphabet[((n >> 12) & 63) as usize] as char);
        value.push(if chunk.len() > 1 {
            alphabet[((n >> 6) & 63) as usize] as char
        } else {
            '='
        });
        value.push(if chunk.len() > 2 {
            alphabet[(n & 63) as usize] as char
        } else {
            '='
        });
    }
    let mut header = HeaderValue::from_str(&value)
        .map_err(|_| HttpError::Configuration("Basic credential syntax"))?;
    header.set_sensitive(true);
    Ok(header)
}

// Own both existing buffers so HTTP upload can yield without copying a large prepared pack.
pub(crate) struct RequestBody {
    body: reqwest::Body,
    length: u64,
}
impl RequestBody {
    pub(crate) fn new(
        request: Vec<u8>,
        pack: impl Into<crate::fetch::Bytes>,
    ) -> std::io::Result<Self> {
        use tokio::io::AsyncReadExt as _;
        let pack = pack.into();
        let length = request.len() as u64 + pack.len() as u64;
        let body = match pack {
            crate::fetch::Bytes::Memory(pack) => {
                let chunks = [Ok::<_, std::io::Error>(request), Ok(pack)];
                reqwest::Body::wrap_stream(futures_util::stream::iter(chunks))
            }
            crate::fetch::Bytes::File(temporary, _) => {
                let file = tokio::fs::File::from_std(temporary.reopen()?);
                let stream = futures_util::stream::try_unfold(
                    (Some(request), temporary, file),
                    |(request, temporary, mut file)| async move {
                        if let Some(request) = request {
                            return Ok::<_, std::io::Error>(Some((
                                request,
                                (None, temporary, file),
                            )));
                        }
                        let mut bytes = vec![0; 64 * 1024];
                        let n = file.read(&mut bytes).await?;
                        if n == 0 {
                            return Ok(None);
                        }
                        bytes.truncate(n);
                        Ok(Some((bytes, (None, temporary, file))))
                    },
                );
                reqwest::Body::wrap_stream(stream)
            }
        };
        Ok(Self { body, length })
    }
}

pub(crate) struct HttpResponse {
    pub(crate) body: Vec<u8>,
    pub(crate) result: Result<(), HttpError>,
}

fn check(control: TransportControl<'_>) -> Result<(), HttpError> {
    control.check().map_err(|e| match super::interruption(&e) {
        Some(super::Interruption::Cancelled) => HttpError::Cancelled,
        _ => HttpError::Deadline,
    })
}

async fn controlled<T>(
    future: impl Future<Output = T>,
    control: TransportControl<'_>,
) -> Result<T, HttpError> {
    tokio::pin!(future);
    loop {
        check(control)?;
        let interval = control
            .deadline
            .map(|d| {
                d.saturating_duration_since(std::time::Instant::now())
                    .min(Duration::from_millis(20))
            })
            .unwrap_or(Duration::from_millis(20));
        tokio::select! {
            biased;
            _ = tokio::time::sleep(interval) => {},
            value = &mut future => return Ok(value),
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::AtomicBool;

    use rstest::rstest;

    use super::*;
    use crate::Config;
    use crate::remote::{CredentialContext, Destination, Prompt, ProtocolEnvironment, Remote};

    fn destination(config: &Config) -> Destination {
        Remote::find(config, b"r")
            .unwrap()
            .unwrap()
            .fetch_destination(config, &ProtocolEnvironment::default())
            .unwrap()
    }

    #[rstest]
    #[case::userinfo("https://name:secret@example.com/repo")]
    #[case::empty_user("https://@example.com/repo")]
    #[case::query("https://example.com/repo?token=secret")]
    #[case::fragment("https://example.com/repo#secret")]
    #[case::scheme("file:///secret")]
    #[case::invalid("secret")]
    fn rejects_credential_bearing_or_unsupported_urls(#[case] url: &str) {
        let error = HttpRemote::new(url, &[], &[]).unwrap_err();
        assert!(matches!(error, HttpError::Configuration(_)));
        assert!(!format!("{error:?} {error}").contains("secret"));
    }

    #[rstest]
    #[case::host("Host", "secret")]
    #[case::proxy("Proxy-Authorization", "secret")]
    #[case::protocol("Git-Protocol", "version=2")]
    #[case::length("Content-Length", "0")]
    #[case::connection("Connection", "keep-alive")]
    #[case::injection("Authorization", "secret\r\nHost: other")]
    fn rejects_reserved_headers_and_injection(#[case] name: &str, #[case] value: &str) {
        let error = HttpRemote::new("https://example.com/repo", &[(name, value)], &[]).unwrap_err();
        assert!(!format!("{error:?} {error}").contains("secret"));
    }

    #[test]
    fn endpoint_debug_redacts_headers_and_path() {
        let remote = HttpRemote::new(
            "https://example.com/secret",
            &[("Authorization", "Bearer secret")],
            &[],
        )
        .unwrap();
        assert!(!format!("{remote:?}").contains("secret"));
    }

    #[test]
    fn oversized_user_agent_exceeds_header_budget() {
        let config = Config::parse(b"[remote \"r\"]\nurl = https://example.test/repo\n").unwrap();
        let environment = HttpEnvironment::default().with_user_agent(Some("a".repeat(16 * 1024)));
        let settings = HttpSettings::resolve(&config, &destination(&config), &environment).unwrap();
        assert!(matches!(
            configured_headers(&settings),
            Err(HttpError::Limit("request headers"))
        ));
    }

    #[test]
    fn configured_user_agent_defaults_to_girt_version() {
        let config = Config::parse(b"[remote \"r\"]\nurl = https://example.test/repo\n").unwrap();
        let settings =
            HttpSettings::resolve(&config, &destination(&config), &HttpEnvironment::default())
                .unwrap();
        let headers = configured_headers(&settings).unwrap();
        assert_eq!(
            headers[reqwest::header::USER_AGENT],
            concat!("girt/", env!("CARGO_PKG_VERSION"))
        );
    }

    #[test]
    fn transport_types_can_move_between_workers() {
        fn send_sync<T: Send + Sync>() {}
        send_sync::<HttpRemote>();
        send_sync::<crate::fetch::DownloadedFetch>();
    }

    #[test]
    fn scoped_http_policy_uses_longest_component_path_and_configured_proxy_override() {
        let config = Config::parse(b"[remote \"r\"]\nurl = https://example.test/repo/sub\n[http]\nproxy = http://global.test\n[http \"https://example.test/repo\"]\nproxy = http://scoped.test\n[http \"https://example.test/repository\"]\nproxy = http://wrong.test\n").unwrap();
        let resolved =
            HttpSettings::resolve(&config, &destination(&config), &HttpEnvironment::default())
                .unwrap();
        assert_eq!(resolved.proxy.as_deref(), Some("http://scoped.test"));
        let environment = HttpEnvironment {
            proxy: Some("http://environment.test".to_owned()),
            ..HttpEnvironment::default()
        };
        let resolved = HttpSettings::resolve(&config, &destination(&config), &environment).unwrap();
        assert_eq!(resolved.proxy.as_deref(), Some("http://scoped.test"));
        assert!(!format!("{environment:?} {resolved:?}").contains("environment.test"));
    }

    #[test]
    fn credential_scope_mismatch_is_refused_before_network() {
        let config = Config::parse(b"[credential]\nusername = user\n").unwrap();
        let context = CredentialContext {
            protocol: b"https".to_vec(),
            host: b"example.test".to_vec(),
            path: Some(b"other".to_vec()),
            use_http_path: false,
            username: None,
        };
        let cancel = AtomicBool::new(false);
        let mut prompt = |field| (field == Prompt::Password).then(|| b"secret".to_vec());
        let session =
            CredentialSession::fill(&config, context, &[], Some(&mut prompt), &cancel, None)
                .unwrap();
        let error = HttpRemote::new("https://example.test/repo", &[], &[])
            .unwrap()
            .with_credentials(session)
            .unwrap_err();
        assert!(matches!(
            error,
            HttpError::Configuration("credential scope")
        ));
        assert!(!format!("{error:?}").contains("secret"));
    }
}
