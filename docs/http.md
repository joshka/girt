# Smart HTTP Fetch and Push

Enable `girt`'s `http` feature for smart HTTP/HTTPS. Fetch and discovery speak upload-pack protocol
v0, v1 or v2, as requested with `HttpRemote::with_protocol` (v0 by default; `workflow` follows
`protocol.version`, v2 when unset) and as answered by the server. Push speaks receive-pack v0. The
adapter does not model HTTP as a duplex stream. With v0 or v1, it performs a service advertisement
GET and, when needed, one upload-pack or receive-pack POST; each upload-pack request contains the
complete wants, bounded have batch and `done`. With v2, the GET returns the server's capabilities,
an `ls-refs` POST lists references, including for discovery alone, and a `fetch` POST follows when
objects are needed. Known-only fetches and empty pushes stop after listing references.

## Runtime and Processing

Create a caller-owned Tokio runtime with I/O and time enabled. The library creates no runtime and no
CPU worker pool. Existing stream and local-process APIs remain synchronous. Core-only builds have no
Tokio, HTTP or TLS dependency.

`fetch::receive_http` takes `Option<Arc<KnownHistory>>` and returns an owned `DownloadedFetch`. Pass
`None` for a full transfer without preparing or allocating history. With `Some`, the result
privately retains the exact history used during negotiation, without copying its objects. Call its
synchronous `validate` method to decode/index the pack, check identities and prove selected-tip
connectivity, then explicitly install the validated result. Validation consumes the download and
releases its Arc on success or failure; dropping the download releases it too. Other Arc owners may
retain history. Installation still rechecks local dependencies; retained history does not coordinate
with GC.

Responses are spooled to owned files in the system temporary directory. Validation streams pack
entries, retaining entry metadata and a 96 MiB delta-base cache, then checks connectivity through
the indexed pack. Thin packs retain their deltas and append verified external bases. Temporary files
are removed on ordinary errors or drop; crashes can leave them behind. Bound temporary disk use when
queuing downloads. Repository files change only during explicit installation.

For explicit depth requests, validation includes reachable local dependencies in a nonempty received
pack so retention protects the resulting shallow history. The combined pack obeys object,
decoded-input and pack-byte limits. A response containing no objects instead verifies existing local
dependencies during coordinated shallow publication; the caller still excludes concurrent GC.

Use `fetch::receive_http_with_progress` or `FetchRequest::receive_http_with_progress` for live
receiver notices. The `FnMut(&[u8]) + Send` callback receives complete channel-2 byte payloads after
the shallow/ACK prefix is checked, as the bounded HTTP response arrives. Notices are advisory and
may precede a later failure; downloading spools bytes to a temporary file without changing
repository files. Final `validate` still checks the protocol, pack and connectivity and replays
notices through its own callback. Pass a no-op validation callback when live notices have already
been displayed. Neither callback supplies download byte counts or local object-resolution counts.
Cancellation remains controlled by `TransportControl`, and callbacks should return promptly.

Use `DownloadedFetch::validate_with_progress` or `FetchDownload::validate_with_progress` to observe
local validation work on that worker. The additional callback receives typed `ValidationProgress`
snapshots: successfully inflated pack entries, successfully reconstructed deltas, and a completion
flag. The pack header supplies the entry total; the delta total remains `None` until all entries
have been decoded. Thin-pack external bases do not inflate the received object or delta counts.
Phase counts can finish before later index, thin-pack rewrite or connectivity checks fail;
`complete` becomes true only after all validation and its final cancellation check succeed. Counts
do not describe network bytes or installed references. The observer is advisory, and the existing
cancellation flag and sideband callback retain control.

Move the downloaded result into a caller-managed bounded blocking worker for large operations.
Validation can outlive the initiating scope, remote, control and caller's Arc. Even a bounded 512
MiB decode budget can take substantial time. Bound waiting downloads and temporary disk use and
retained history bytes as well as running workers. Installation and local history preparation are
also synchronous. The [runnable example](../examples/http_local.rs) shows full and known-only
downloads, bounded worker admission, explicit completion handling and installation outside the
executor. It submits only one worker request; it does not provide a service queue or reusable pool.

`PreparedPush` validates structured objects, locates packed blobs, proves force policy, applies
receiver-history exclusion and spools a pack synchronously. It copies eligible stored compressed
entries; the receiver independently verifies their identities before publishing refs. Prepare it
before calling `push::send_http`; sending consumes it and streams the owned temporary pack into the
HTTP upload in 64-KiB chunks. There is no full-pack copy during the async call. Reprepare after
inspecting remote state when an attempt has an uncertain outcome.

Use `push::send_http_checked` when the application needs to compare its commands with the actual
receive-pack advertisement before sending. Its synchronous callback sees validated reference tips
after discovery. Returning `false` declines the whole batch before POST, so the caller can choose
another transport. `HttpPushOutcome::Declined` proves no command was sent; `Sent` contains the usual
per-reference report. Advertised absence can also mean a hidden ref, and tips may move after the
callback. The receiver still checks every command's expected old value. A failed POST remains
uncertain and must not trigger automatic fallback.

Use `push::send_http_checked_with_progress` with `PreparedPush::with_progress()` to receive live
receiver messages when sideband is negotiated. Its `FnMut(&[u8]) + Send` callback receives complete
channel-2 payloads in wire order as the HTTP body arrives, before response completion. Payloads
remain untrusted bytes and may contain invalid UTF-8 or terminal control characters. The callback
runs on the async task and should return promptly; cancellation still uses `TransportControl`.
Messages describe receiver work, with no local preparation or upload counters. They remain in the
final `PushReport::progress`, including uncertain reports; receipt of progress does not prove a ref
update succeeded. Malformed framing, channel 3 and the terminating flush stop live notification. The
final status parser still determines acknowledgement and uncertainty, and bytes beyond the status
budget are never delivered.

Advertisement parsing, knowledge-budget checks, request selection/encoding and bounded push status
parsing remain synchronous preflight/completion work. Their costs scale with configured ref, known
object, want and status limits; there is no executor latency guarantee for arbitrarily large limits
or slow callbacks. Pack import and filesystem operations are separate. This explicit processing
boundary avoids a hidden `spawn_blocking` job that would continue consuming resources after its
await was dropped.

`HttpRemote` and `DownloadedFetch` are `Send + Sync + 'static`; network futures are `Send` when the
fetch selection callback is `Send`. Inputs borrowed by a future must live until it finishes.
`DownloadedFetch` retains no borrows. Concurrent operations are allowed, with separate resource
budgets; the caller bounds concurrency and aggregate memory.

## Endpoint, Authentication and TLS

Resolve a `Destination` with `HttpSettings::resolve(config, destination, environment)`, then
construct `HttpRemote::configured(settings)`. For a named remote, use
`HttpSettings::resolve_for_remote(config, name, destination, environment)` so its proxy policy
participates. Resolution performs no file or network I/O.

Supported settings are `http.sslVerify`, `http.sslCAInfo`, `http.proxy`,
`http.proxyAuthMethod=basic`, `http.followRedirects`, `http.extraHeader`, `http.userAgent`,
`http.sslCert` and `http.sslKey`. URL scopes match scheme, host (including whole-label `*`),
effective port and component-bounded path. More specific hosts, then longer paths, then later
entries win; unreserved percent escapes are normalized. Unsupported HTTP settings that affect
security or routing fail explicitly, including password-protected client certificates, pins, CA
directories, cookies, `http.delegation`, `http.curloptResolve`, low-speed limits and proxy TLS
policy. Settings that only tune Git's libcurl backend are ignored, so a Git configuration that sets
them still works: `http.sslBackend`, `http.schannelCheckRevoke`, `http.schannelUseSSLCAInfo`,
`http.postBuffer`, `http.maxRequests`, `http.minSessions` and `http.version` (girt always uses
rustls and HTTP/1.1).

`http.extraHeader` is multi-valued, as in Git. Entries are taken in configuration order while their
URL scope matches at least as well as the best entry so far, so a global entry after a scoped one is
dropped. An empty value clears the fields collected before it, and a value without a colon is
ignored. Fields that girt sets itself or that frame or route the request (`Host`, `Git-Protocol`,
`Content-*`, `Transfer-Encoding`, `Connection`, `Proxy-Authorization` and similar) are refused when
the connection is built; Git sends them as given. The user agent is `GIT_HTTP_USER_AGENT` (passed as
`HttpEnvironment::user_agent`), then `http.userAgent`, then `girt/<version>`. An extra `User-Agent`
field replaces it.

Certificate-chain and hostname verification are enabled by default. With no CA bytes, reqwest's
rustls platform verifier uses native trust. Native trust can depend on OS configuration and
certificate environment variables; girt does not select Git's libcurl backend. Roots, revocation and
distrust behavior can differ from the installed Git. Default-trust Git parity is not claimed. An
explicitly supplied CA bundle replaces platform roots for that connection. Bundles are limited to 1
MiB, may contain multiple certificates, and must contain at least one valid certificate.
`HttpRemote::new` retains its separate contract of adding supplied roots to platform trust.

The application selects `GIT_SSL_CAINFO` first; otherwise
`HttpSettings::configured_ca_info(config, destination)` returns the selected configured path bytes.
The application expands Git path syntax, resolves relative paths against its working directory, and
loads bounded PEM bytes into `HttpEnvironment::ssl_ca_info`. Girt never opens these paths.
Configured paths without supplied bytes fail before network I/O. `ssl_no_verify` overrides
configured verification in both directions. Disabling checks still requires `allow_insecure_tls`
approval.

`HttpSettings::configured_tls_paths(config, destination)` returns the configured `sslCAInfo`,
`sslCert` and `sslKey` paths without checking them. `GIT_SSL_CAINFO`, `GIT_SSL_CERT` and
`GIT_SSL_KEY` take precedence over their settings, as observed with Git, so an empty setting is an
error only when no variable replaces it. Each file is limited to 1 MiB. Without a key, the
certificate file must hold the private key too. `http.sslCertPasswordProtected=true` is refused; Git
prompts for the password through its credential machinery. `http.sslCAPath` is refused until girt
matches OpenSSL's subject-hash lookup ([issue 705](https://github.com/joshka/girt/issues/705)).
`workflow` refuses `GIT_SSL_CAPATH` for the same reason when it would check a certificate. Git
2.56.1 trusts that directory's certificates in addition to those from `GIT_SSL_CAINFO`, and fails
when the variable is empty. Use one bundle in `GIT_SSL_CAINFO` instead. `workflow` performs this
selection and these reads from its `Environment`.

An application decides about server certificates with a `CertificateCheck` in
`HttpEnvironment::certificate_check`, or through `TransferCallbacks::certificate_check` in
`workflow`. The check sees the host, the end-entity and intermediate certificates (DER) and girt's
own verdict, then returns `Accept`, `Reject` or `UseDefault`. `Accept` skips chain and hostname
verification for that handshake; the server must still prove it holds the certificate's key. TLS
session resumption is off while a check is installed, so every connection reaches it, and an
installed rustls `CryptoProvider` is used as reqwest would. With a check installed girt builds the
rustls configuration itself from the same trust sources (configured roots, platform trust plus
additional roots, or disabled verification) and client certificate. Git has no equivalent hook; its
nearest settings are `http.sslVerify` and `http.pinnedPubkey`, which girt does not support.

Proxy precedence is `remote.<name>.proxy`, URL-scoped/global `http.proxy`, then the proxy selected
from environment by the caller. An empty configured proxy disables proxying. HTTP proxies support
HTTPS CONNECT; HTTPS proxies and SOCKS are rejected. The caller supplies approved Basic credentials
for the effective proxy and optional `no_proxy` exclusions (reqwest host/domain, IP/CIDR and `*`
syntax). A proxy URL may name a user, `http://alice[:secret]@proxy:3128`, as in Git: resolution
removes the user and password from the URL, and `HttpSettings::proxy_credential_context` and
`proxy_password` return them so the caller can fill credentials and pass them back with
`HttpSettings::with_proxy_credentials`. `workflow` does this like Git: it asks the credential
helpers (`protocol=http`, `host=<proxy>:<port>`, the username in the URL), then the askpass program,
before the first request, and stores the credentials with the helpers once the proxy accepts them.
Git asks for proxy credentials only when the URL names a user, does not erase them after a 407, and
so neither does girt. Unlike Git, girt does not pass a password from the URL to the helpers for
storage, and `TransferCallbacks::credential` is not asked for proxies. Empty exclusions mean no
bypass. Girt disables automatic proxy discovery.

For origin authentication, fill a `remote::CredentialSession` using application-approved helper
programs, the native `remote::CredentialStore` or prompting, then call
`HttpRemote::with_credentials`. The session must match the exact scheme, authority and repository
path. Discovery first tries without the credential; a 401 response advertising Basic retries that
GET once at the same origin. Other challenges receive no credential. An authenticated 200 approves
the session; a 401 rejects it. Subsequent RPCs send the credential to the bound origin. Helper
notification is synchronous, including process startup and callbacks; place configured network
operations on an application worker when executor responsiveness matters. The operation's deadline
and cancellation bounds apply, but synchronous callback and process-start phases cannot be
interrupted. Passwords are never displayed or traced. Plain HTTP transmits credentials without
encryption; use HTTPS across untrusted networks. A push POST is never retried after an
authentication challenge or transport failure because remote application may already have occurred.
Inspect the remote before another push attempt.

Configured connections accept one same-origin initial discovery redirect, retaining its repository
base for the RPC. Cross-origin redirects and redirects with a credential session are refused before
forwarding secrets. `http.followRedirects=false` disables this path; `true` and other values are
refused because their wider semantics are not implemented. Redirect locations and response bodies
are omitted from errors. The explicit `HttpRemote::new` constructor retains its earlier behavior:
caller-supplied `Authorization`, `User-Agent` and `X-*` headers, optional PEM roots, and no proxies
or redirects. Both constructors reject URL userinfo, query and fragment, use HTTP/1.1, refuse
protocol/routing/framing header overrides, and accept only status 200 and exact Git media types.
Cookies and content compression remain disabled. Girt emits no HTTP logs; Git progress and rejection
text remain server-controlled bytes for callers to handle.

## Limits and Interruption

A v0/v1 discovery response requires the exact service prelude and flush followed by a valid
advertisement; a requested v2 response may instead begin directly with `version 2` and its
capability list. Media types must match the requested smart Git service without parameters or
duplicates. HTTP content encoding is rejected, avoiding a second decompression budget. Dumb HTTP is
explicitly unsupported; existing object-format and push preparation constraints apply;
advertised-history deltas may produce thin packs.

Fetch advertisement and aggregate wire budgets include the smart service prelude. A fetch request
uses at most 96 bytes per want plus 2048 bytes of have/framing overhead. The bounded response is
retained on disk until validation finishes, adding at most `max_wire_bytes` of temporary disk use.
Push owns bounded command bytes and a temporary pack file; status retention uses `max_status_bytes`.
Request/response memory is proportional to configured bounds, not a fixed heap cap. Response headers
are capped at 64 fields and 16 KiB of names/values after parsing. Hyper's independent parser buffer
is currently bounded at approximately 400 KiB before that stricter byte check. TLS/socket buffers,
allocator overhead and server memory are separate.

`TransportControl` polls cancellation at 20 ms intervals during DNS, connect, TLS, upload and
response waits, subject to runtime/OS scheduling. Its absolute deadline spans discovery and RPC and
is never extended by traffic. No deadline means a stalled peer can wait indefinitely until
cancelled. OS DNS resolution can finish in Tokio's resolver pool after cancellation; the adapter
does not wait for it. Already-buffered writes and remote processing cannot be recalled.

Fetch validation uses a separate cancellation flag, checked between packets, objects and graph
steps. It does not inherit the completed network deadline or interrupt a single inflate/hash/parse.
Dropping a download discards it without publication. Installation remains explicit and rechecks
local dependencies.

A push failure before the POST is `NotSent`. Once an RPC is attempted, HTTP errors and interruption
are conservatively `Uncertain`, even when the status suggests rejection. Valid status packets
received before truncation/cancellation are retained, including a complete report if HTTP framing
subsequently fails. Unknown results require remote inspection before retry. Complete Git rejection
or mixed-status reports return `Ok`; inspect each ref. Dropping a polled push future can abandon an
in-flight mutation without a report. Prefer setting cancellation and awaiting the classified result.

## Disposable Example and Fixtures

On macOS/Linux with Git and Python 3 on PATH:

```sh
cargo run --features http --example http_local
```

This creates two private repositories, starts a loopback Python bridge to actual `git http-backend`,
pushes a tag and fetches its object, then removes the fixtures. It never contacts a real remote. The
bridge in `tests/fixtures/http/server.py` is an original test fixture, not a production server. It
can also serve an explicitly disposable bare repository when invoked directly; it prints its
loopback port. Pass `--owner` with the ID of the process whose exit should stop the server, such as
`--owner $$` for the invoking shell. Enable that repository's `http.receivepack` setting for pushes.

Run the HTTP suite with Git, Python 3 and OpenSSL installed:

```sh
cargo test --features http --test http
cargo bench --features http --bench http
```

TLS tests generate private one-day CAs and localhost certificates in temporary directories. They
exercise configured HTTPS fetch/push, multi-certificate bundles, untrusted chains, hostname
mismatch, malformed/empty bundles, authenticated CONNECT and proxy bypass without changing platform
trust. An original fixed-loopback CONNECT relay supports the proxy tests. Git executable
observations compare URL-scoped selection and an explicit-CA HTTPS discovery through a per-remote
proxy. Existing fixtures additionally inject HTTP errors, malformed media types, redirects,
truncated and stalled bodies. These cases establish the stated policy on the tested host, not
equivalence across TLS backends or platforms.

## Consumer Eligibility

An HTTPS consumer can use the configured API for anonymous or explicitly approved Basic credentials
with platform trust or a caller-loaded exclusive CA bundle, and optionally an HTTP CONNECT proxy.
Pass the complete effective config snapshot and the selected remote name; do not strip trust
settings to make resolution succeed. Capture proxy and Git TLS environment inputs explicitly. In
particular, keep `SSL_CERT_FILE`, `SSL_CERT_DIR`, `CURL_SSL_BACKEND`,
CA-directory/client-certificate environment, unsupported authentication and other transport
overrides outside the admitted contract until their semantics are mapped and tested. An unsupported
configuration is a preflight decision for the caller; a TLS failure must never trigger disabled
verification or an automatic retry of a push.

For jj integration, first admit the supported policy before network I/O, construct one configured
remote for discovery and RPC, retain existing credential/progress/protocol guards, and test fetch
and push against the same original TLS fixtures. Keep Git fallback for unmapped settings and
required Git-backend trust behavior. Native default verification alone does not justify removing Git
fallback.

Configuration rules are based on [Git's HTTP configuration documentation][git-http]. Explicit trust
replacement uses reqwest's [certificate-root policy][reqwest-trust]. Tests and fixtures are
original; no upstream Git, gix or libgit2 implementation or test source was used.

[git-http]: https://git-scm.com/docs/git-config#Documentation/git-config.txt-httplturlgt
[reqwest-trust]: https://docs.rs/reqwest/0.13.5/reqwest/struct.ClientBuilder.html#method.tls_certs_only

## Dependencies and Scope

Direct optional dependencies are reqwest 0.13.5 (MIT OR Apache-2.0), Tokio 1.4 (MIT), and
futures-util 0.3 (MIT OR Apache-2.0). Reqwest 0.13.5 is needed for its configurable HTTP/1
header-count limit; Tokio 1.4 provides biased selection for interruption polling. The selected TLS
stack uses rustls and AWS-LC. Resolved transitive metadata includes MIT, Apache-2.0, ISC,
BSD-3-Clause, Unicode-3.0 and CDLA-Permissive-2.0 licenses, plus permissive alternatives. AWS-LC
includes combined permissive component notices; distributors must retain applicable dependency
notices. The dependency graph contains no mandatory copyleft license; licenses offering a permissive
alternative are evaluated under that alternative.

SSH is provided by a separate optional [adapter](ssh.md). Credential discovery, remote/refspec
policy, partial clone filters, and automatic tags/pruning remain outside this adapter; the
`workflow` module and `FetchRequest` provide remote policy, depth-limited fetches and pruning. See
[Git compatibility evidence](compatibility.md#smart-http-and-https) and
[loopback benchmarks](benchmarks.md#smart-http-loopback-baseline).
