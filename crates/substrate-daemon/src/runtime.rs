#![forbid(unsafe_code)]

use std::collections::{BTreeMap, BTreeSet};
use std::io::{self, Read as _};
use std::net::{IpAddr, SocketAddr};
use std::os::unix::fs::{FileTypeExt as _, MetadataExt as _, PermissionsExt as _};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use crate::app::{
    ConnectionGauge, Listener, MaintenanceTask, Operations, RequestMetrics, StartupFacts,
    development_router, hosted_router, is_capability_fact_name, record_request,
};
use crate::delegation::{DelegatedContextPolicy, TrustedKey};
use crate::hosted::{HostedAdmission, HostedIdentityConfig, require_hosted_authority};
use crate::tls::{TlsDaemonConfig, load_server_config};
use crate::{App, Identity, PrivateHostPaths, SystemAuthority, router};
use anyhow::{Context as _, anyhow, bail};
use axum::extract::{Request, State};
use axum::http::{StatusCode, header};
use axum::middleware::{self, Next};
use axum::response::{IntoResponse, Response};
use axum::{Extension, Router};
use ed25519_dalek::VerifyingKey;
use hyper::server::conn::http1;
use hyper_util::rt::{TokioIo, TokioTimer};
use hyper_util::service::TowerToHyperService;
use parking_lot::Mutex;
use substrate_host::{HostConfig, HostDriver};
use substrate_store::Store;
use subtle::ConstantTimeEq as _;
use tokio::net::{TcpListener, UnixListener, UnixStream};
use tokio::sync::{OwnedSemaphorePermit, Semaphore};
use tokio_rustls::TlsAcceptor;
use tower::Layer as _;
use tracing::{info, warn};
use zeroize::Zeroizing;

use sha2::{Digest as _, Sha256};

#[derive(Debug, Clone, Copy)]
struct UnixTransportPolicy {
    global_connections: usize,
    connections_per_uid: usize,
    header_read_timeout: std::time::Duration,
    connection_lifetime: std::time::Duration,
    accept_retry_delay: std::time::Duration,
    max_buffer_bytes: usize,
    max_headers: usize,
    keep_alive: bool,
}

impl UnixTransportPolicy {
    const fn production() -> Self {
        Self {
            global_connections: 128,
            connections_per_uid: 32,
            header_read_timeout: std::time::Duration::from_secs(5),
            connection_lifetime: std::time::Duration::from_mins(5),
            accept_retry_delay: std::time::Duration::from_millis(25),
            max_buffer_bytes: 64 * 1024,
            max_headers: 64,
            // WebSocket session attachment requires HTTP/1.1 upgrade/keep-alive semantics.
            //
            // This lifetime is the finite bound for a peer that stays un-upgraded, idle or not.
            // It is not the bound on an upgraded one: hyper resolves the connection future when it
            // hands the socket to the upgrade, so the timeout around that future is already over
            // before the upgraded socket serves a byte. An upgraded peer is bounded by its own
            // stream's lifetime instead — one hour for an event stream, a metrics stream and a
            // pipe attachment — and by its stream's caps: the upgraded task hands this
            // connection's transport slot over to the stream permit it holds
            // (`hand_over_transport`, ADR 0042), so the transport budget counts connections that
            // have not upgraded and the published stream caps count the ones that have.
            // `app::tests::upgraded_transport_slot` measures both halves.
            keep_alive: true,
        }
    }
}

/// The transport admission one connection was accepted under, shared with everything that
/// connection is still serving until an upgrade hands it over (ADR 0042).
///
/// Every listener publishes a clone of this handle in the request extensions
/// (`admitted_service`), and `enforce_connection_lifetime` holds one for the connection future.
/// For a connection that never upgrades, the slot returns when the connection and every clone are
/// gone. For one that upgrades, the upgraded task calls [`hand_over_transport`] with the stream
/// permit it holds, and the slot returns then, whatever clones remain: from that point the socket
/// is counted by its stream's per-subject and deployment caps, not by the transport's.
/// `app::metrics::tests::every_websocket_upgrade_hands_its_transport_admission_to_its_stream` is
/// the check that a route added later cannot skip the hand-over.
#[derive(Clone)]
pub(crate) struct TransportPermit {
    slot: Arc<Mutex<Option<TransportSlot>>>,
}

/// The two admissions one connection holds together: the listener's global bound, and its scope's
/// — per uid on unix, per source address over TCP and TLS.
struct TransportSlot {
    _global: OwnedSemaphorePermit,
    _scope: OwnedSemaphorePermit,
}

impl TransportPermit {
    fn new(global: OwnedSemaphorePermit, scope: OwnedSemaphorePermit) -> Self {
        Self {
            slot: Arc::new(Mutex::new(Some(TransportSlot {
                _global: global,
                _scope: scope,
            }))),
        }
    }
}

/// A stream family's own admission, held for as long as an upgraded socket serves: an event or
/// metrics stream permit, or a session attachment permit. Each is counted by a per-subject (or
/// per-session) cap and a deployment-wide cap, which the capability snapshot publishes
/// (`events.stream-bounds`, `metrics.stream-bounds`, `sessions.attachment-bounds`).
pub(crate) trait StreamSlot {}

/// Hands an upgraded connection's transport admission over to the stream it became (ADR 0042).
///
/// Releases the transport slot now, even while clones of the admission remain in request
/// extensions or in `enforce_connection_lifetime`. It borrows the stream permit the caller holds,
/// so it cannot be called before a stream slot is taken: the socket is counted by the stream's
/// caps before the transport stops counting it, and at no instant by neither. Called first in
/// every upgraded task, which runs only after the `101`; a request that fails to upgrade never
/// reaches it, and its connection keeps the transport slot until it ends. `None` — a route driven
/// without a transport, as the crate's own tests do — hands over nothing.
pub(crate) fn hand_over_transport<S: StreamSlot>(
    transport_admission: Option<TransportPermit>,
    _stream: &S,
) {
    if let Some(admission) = transport_admission {
        drop(admission.slot.lock().take());
    }
}

struct ConnectionLimits {
    global: Arc<Semaphore>,
    global_limit: usize,
    by_uid: BTreeMap<u32, Arc<Semaphore>>,
    /// Admissions refused at capacity, global or per uid (ADR 0045); an unmapped uid is not one.
    rejected: Arc<AtomicU64>,
}

impl ConnectionLimits {
    fn new(allowed_uids: &BTreeSet<u32>, policy: UnixTransportPolicy) -> Self {
        assert!(
            policy.global_connections > 0,
            "global connection limit must be nonzero"
        );
        assert!(
            policy.connections_per_uid > 0,
            "per-UID connection limit must be nonzero"
        );
        let by_uid = allowed_uids
            .iter()
            .copied()
            .map(|uid| (uid, Arc::new(Semaphore::new(policy.connections_per_uid))))
            .collect();
        Self {
            global: Arc::new(Semaphore::new(policy.global_connections)),
            global_limit: policy.global_connections,
            by_uid,
            rejected: Arc::new(AtomicU64::new(0)),
        }
    }

    fn acquire(&self, uid: u32) -> Option<TransportPermit> {
        let subject_limit = Arc::clone(self.by_uid.get(&uid)?);
        let permit = Arc::clone(&self.global)
            .try_acquire_owned()
            .ok()
            .and_then(|global| {
                let subject = subject_limit.try_acquire_owned().ok()?;
                Some(TransportPermit::new(global, subject))
            });
        if permit.is_none() {
            self.rejected.fetch_add(1, Ordering::Relaxed);
        }
        permit
    }

    fn gauge(&self) -> ConnectionGauge {
        ConnectionGauge {
            global: Arc::clone(&self.global),
            limit: self.global_limit,
            rejected: Arc::clone(&self.rejected),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct PeerIdentity {
    uid: u32,
    pid: Option<u32>,
}

impl PeerIdentity {
    /// The identity a Unix peer's kernel credentials give. Its actor and principal are what a
    /// lease records as `lease.actor` and `lease.principal`; made of a `u32` each, they are at
    /// most 20 and 14 characters, within `MAX_LEASE_ACTOR_CHARS` and
    /// `MAX_LEASE_PRINCIPAL_CHARS` (ADR 0053 decision 7).
    fn identity(self) -> Identity {
        let uid = self.uid;
        Identity {
            subject: format!("local:{uid}"),
            actor: format!("unix-peer:{uid}"),
            principal: self.pid.map(|pid| format!("pid:{pid}")),
        }
    }
}

trait PeerCredentialSource {
    fn peer_identity(&self) -> io::Result<PeerIdentity>;
}

impl PeerCredentialSource for UnixStream {
    fn peer_identity(&self) -> io::Result<PeerIdentity> {
        let credentials = self.peer_cred()?;
        Ok(PeerIdentity {
            uid: credentials.uid(),
            pid: credentials.pid().and_then(|pid| u32::try_from(pid).ok()),
        })
    }
}

#[async_trait::async_trait]
trait ConnectionSource {
    type Stream: PeerCredentialSource + Send + 'static;

    async fn accept_stream(&self) -> io::Result<Self::Stream>;
}

#[async_trait::async_trait]
impl ConnectionSource for UnixListener {
    type Stream = UnixStream;

    async fn accept_stream(&self) -> io::Result<Self::Stream> {
        self.accept().await.map(|(stream, _address)| stream)
    }
}

struct AcceptedConnection<S> {
    stream: S,
    peer: PeerIdentity,
    permit: TransportPermit,
}

async fn accept_authorized<S: ConnectionSource>(
    source: &S,
    allowed: &BTreeSet<u32>,
    limits: &ConnectionLimits,
    retry_delay: std::time::Duration,
) -> AcceptedConnection<S::Stream> {
    loop {
        let stream = match source.accept_stream().await {
            Ok(stream) => stream,
            Err(error) => {
                warn!(%error, "transient unix accept failure");
                tokio::time::sleep(retry_delay).await;
                continue;
            }
        };
        let peer = match stream.peer_identity() {
            Ok(peer) => peer,
            Err(error) => {
                warn!(%error, "refused unix peer without credentials");
                continue;
            }
        };
        if !allowed.contains(&peer.uid) {
            warn!(uid = peer.uid, "refused unmapped unix peer");
            continue;
        }
        let Some(permit) = limits.acquire(peer.uid) else {
            warn!(uid = peer.uid, "refused unix peer at connection capacity");
            continue;
        };
        return AcceptedConnection {
            stream,
            peer,
            permit,
        };
    }
}

fn http1_builder(policy: UnixTransportPolicy) -> http1::Builder {
    let mut builder = http1::Builder::new();
    builder
        .timer(TokioTimer::new())
        .header_read_timeout(policy.header_read_timeout)
        .keep_alive(policy.keep_alive)
        .max_buf_size(policy.max_buffer_bytes)
        .max_headers(policy.max_headers);
    builder
}

/// One connection's service, carrying the transport admission that connection was accepted under.
///
/// Every request the connection makes arrives with a clone of the admission, which is how the task
/// an upgrade hands the socket to gets one to hand over. hyper resolves an upgradeable connection
/// future when it hands that socket over, so the upgraded task, not the connection, decides when
/// the slot returns: at the hand-over to its stream permit (`hand_over_transport`, ADR 0042). The
/// transport budget — 128 global and 32 per uid on unix, 128 and 16 per source address over TCP
/// and TLS — therefore counts every connection that has not upgraded.
///
/// Every `.serve_connection(` under `src/` that goes on to `.with_upgrades()` is served through
/// here — the three production listeners, and the three in-crate fixtures that stand in for one:
/// the unix fixture in this file's tests, the metrics stream harness, and the admitted TCP
/// listener in `app::tests::upgraded_transport_slot` — and
/// `app::metrics::tests::every_upgradeable_connection_publishes_its_transport_admission` reads
/// exactly that set. It is not every listener in the crate's test suite: three under `tests/`
/// serve the same production router with no transport budget at all, which that check names and
/// does not cover.
pub(crate) fn admitted_service<S>(
    permit: &TransportPermit,
    service: S,
) -> middleware::AddExtension<S, TransportPermit> {
    Extension(permit.clone()).layer(service)
}

/// Holds one connection's admission and bounds the connection future, and neither outlives it.
///
/// `pub(crate)` so the fixtures that stand in for a listener drive this rather than a copy of it:
/// a change to how the deadline and the admission meet must reach
/// `app::tests::upgraded_transport_slot`, which measures the production composition.
///
/// The deadline is on the future passed in. hyper resolves an upgradeable connection future when
/// it hands the socket to the upgrade, so a connection that upgrades leaves this bound behind at
/// the handshake and is bounded by its stream's own lifetime from there. Its transport admission
/// is released by the upgraded task's `hand_over_transport` once the stream permit holds the
/// socket (ADR 0042, `story:transport-admission-and-stream-lifetime-disagree`), which is what
/// `UnixTransportPolicy::production` records.
pub(crate) async fn enforce_connection_lifetime<P, F, T, E>(
    permit: P,
    lifetime: std::time::Duration,
    connection: F,
) -> Result<Result<T, E>, tokio::time::error::Elapsed>
where
    F: std::future::Future<Output = Result<T, E>>,
{
    let _permit = permit;
    tokio::time::timeout(lifetime, connection).await
}

pub(crate) struct TcpConnectionLimits {
    global: Arc<Semaphore>,
    global_limit: usize,
    by_source: Mutex<BTreeMap<IpAddr, TcpSourceLimit>>,
    per_source: usize,
    max_sources: usize,
    sequence: AtomicU64,
    /// Admissions refused at capacity: global, per source, or a full source table (ADR 0045).
    rejected: Arc<AtomicU64>,
}

struct TcpSourceLimit {
    semaphore: Arc<Semaphore>,
    last_used: u64,
}

impl TcpConnectionLimits {
    pub(crate) fn production() -> Self {
        Self {
            global: Arc::new(Semaphore::new(128)),
            global_limit: 128,
            by_source: Mutex::new(BTreeMap::new()),
            per_source: 16,
            max_sources: 1_024,
            sequence: AtomicU64::new(1),
            rejected: Arc::new(AtomicU64::new(0)),
        }
    }

    /// The operational listener's bound (ADR 0045 decision 1): eight connections at once, at most
    /// four of them from one source address, so one source cannot hold every slot.
    fn operational() -> Self {
        Self {
            global: Arc::new(Semaphore::new(OPS_MAX_CONNECTIONS)),
            global_limit: OPS_MAX_CONNECTIONS,
            by_source: Mutex::new(BTreeMap::new()),
            per_source: OPS_MAX_CONNECTIONS_PER_SOURCE,
            max_sources: OPS_MAX_CONNECTIONS,
            sequence: AtomicU64::new(1),
            rejected: Arc::new(AtomicU64::new(0)),
        }
    }

    pub(crate) fn gauge(&self) -> ConnectionGauge {
        ConnectionGauge {
            global: Arc::clone(&self.global),
            limit: self.global_limit,
            rejected: Arc::clone(&self.rejected),
        }
    }

    pub(crate) fn acquire(&self, source: IpAddr) -> Option<TransportPermit> {
        let permit = self.admit(source);
        if permit.is_none() {
            self.rejected.fetch_add(1, Ordering::Relaxed);
        }
        permit
    }

    fn admit(&self, source: IpAddr) -> Option<TransportPermit> {
        let source_limit = {
            let mut sources = self.by_source.lock();
            let sequence = self.sequence.fetch_add(1, Ordering::Relaxed);
            if let Some(limit) = sources.get_mut(&source) {
                limit.last_used = sequence;
                Arc::clone(&limit.semaphore)
            } else {
                if sources.len() >= self.max_sources {
                    let idle = sources
                        .iter()
                        .filter(|(_, entry)| {
                            entry.semaphore.available_permits() == self.per_source
                                && Arc::strong_count(&entry.semaphore) == 1
                        })
                        .min_by_key(|(_, entry)| entry.last_used)
                        .map(|(address, _)| *address);
                    sources.remove(&idle?);
                }
                let limit = Arc::new(Semaphore::new(self.per_source));
                sources.insert(
                    source,
                    TcpSourceLimit {
                        semaphore: Arc::clone(&limit),
                        last_used: sequence,
                    },
                );
                limit
            }
        };
        let global = Arc::clone(&self.global).try_acquire_owned().ok()?;
        let source = source_limit.try_acquire_owned().ok()?;
        Some(TransportPermit::new(global, source))
    }
}

struct InstanceLock {
    path: PathBuf,
    _file: nix::fcntl::Flock<std::fs::File>,
}

impl Drop for InstanceLock {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.path);
    }
}

struct SocketCleanup(PathBuf);

impl Drop for SocketCleanup {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}

/// Complete local composition for one standalone Substrate daemon process.
///
/// Callers may construct this value and start a daemon, but all execution still crosses the
/// daemon's authenticated Unix-socket wire boundary. This API does not expose the host driver.
#[derive(Debug, Clone)]
pub struct DaemonConfig {
    pub socket: PathBuf,
    pub state: PathBuf,
    /// The driver this daemon opens. [`DriverSelection::Host`] unless configured otherwise.
    pub driver: DriverSelection,
    /// The host driver's workspace root. Empty, and never read, with [`DriverSelection::Kubernetes`].
    pub workspaces: PathBuf,
    pub deployment: String,
    pub allow_uids: Vec<u32>,
    pub allow_unrecorded_sessions: bool,
    pub cgroup_root: Option<PathBuf>,
    pub project_quota_ids: Option<(u32, u32)>,
    /// The ceiling on one exec's CPU bandwidth, in whole cores (`HostConfig::exec_cpu_cores`).
    ///
    /// Default 1. Opening the daemon refuses 0 or more cores than this process may use.
    pub exec_cpu_cores: u32,
    /// The size of every confined run's `/tmp`, in bytes (`HostConfig::tmp_bytes`, ADR 0049).
    ///
    /// `None` keeps the kernel default. Opening the daemon refuses a size under one MiB, and any
    /// size when its bubblewrap does not take `--size`.
    pub tmp_bytes: Option<u64>,
    /// Operator-declared Git source URL prefixes. Credentials are never configuration.
    pub git_sources: Vec<GitSourceConfig>,
    pub bubblewrap: PathBuf,
    pub event_retention: u64,
    /// Operator-declared secret slots (ADR 0012), each a name and a bounded owner-private file.
    ///
    /// Never request data. An empty list means the `secrets.slots` capability is absent and a start
    /// naming a slot is `unserved` — there is no weaker delivery to fall back to.
    pub secret_slots: Vec<SecretSlot>,
    /// Operator-declared egress apertures (ADR 0013), each one destination tuple.
    ///
    /// Never request data. An empty list means the `exec.egress-apertures` capability is absent and
    /// a start naming an aperture is `unserved`; the sandbox keeps `--unshare-net` and there is no
    /// weaker reach to fall back to.
    pub egress_apertures: Vec<EgressAperture>,
    /// Operator-declared local endpoints (ADR 0054), each an aperture name, the port its
    /// listener takes inside a run, and a directory of Unix sockets.
    ///
    /// Never request data. They share the apertures' name space and deployment bound; `serve`
    /// opens each directory once and refuses one not owned by this daemon's user or writable by
    /// its group or by others.
    pub local_endpoints: Vec<LocalEndpointConfig>,
    /// Operator-declared writable host roots (ADR 0038 kind 1), each a name and a host directory.
    ///
    /// Never request data: a start names a root and a mount, never a path. `serve` refuses, naming
    /// the root, any declaration that is not an existing owned directory clear of the workspace
    /// and state roots. An empty list means `exec.writable-roots.host` is absent and a start naming
    /// a host root is `unserved`.
    pub writable_roots: Vec<WritableRootConfig>,
    /// The certificate bundle a run with an aperture gets a private read-only snapshot of.
    ///
    /// `None` gives a sandbox no trust anchor. TLS still crosses the aperture byte for byte, and a
    /// child that verifies will refuse rather than trust something it cannot check.
    pub ca_bundle: Option<PathBuf>,
    /// The executable allow-list's helper (`HostConfig::exec_gate`, design 35, design 37 § 7).
    ///
    /// `None` proves neither list's fact, and a start naming a list is refused. A helper the host
    /// driver's open refuses stops `serve` before it listens; an open that withholds the facts
    /// lets it serve without them.
    pub exec_gate: Option<PathBuf>,
    /// The image store's directory (`HostConfig::image_store`, ADR 0055 decision 6).
    ///
    /// `None` proves no `image.archive` fact: every image create and every start that names an
    /// image is refused. A directory the open refuses leaves the fact absent; the daemon serves.
    pub image_store: Option<PathBuf>,
    /// The bytes of unpacked data the image store holds, every record charged its own unpacked
    /// bytes (ADR 0055 decision 6, amendment of 2026-11-28); a subject's share is a quarter.
    pub image_store_bytes: u64,
    /// Operator-declared trusted keys for delegated context (ADR 0011).
    ///
    /// Verifying material only, resolved once at startup. An empty list is a real posture, not a
    /// gap: no context can be verified, so presenting one is a named refusal and omitting one is
    /// the operation 0.6.0 already served.
    pub delegated_context_keys: Vec<DelegatedContextKey>,
    /// Whether an effectful operation must present a verified delegated context.
    ///
    /// Startup refuses `true` with no key: a deployment that requires what it can never verify
    /// refuses every mutation, and that is a configuration mistake, not a runtime one.
    pub require_delegated_context: bool,
    pub tcp: Option<TcpDaemonConfig>,
    /// Production HTTPS/WSS listener. It is distinct from development static-bearer TCP.
    pub tls: Option<TlsDaemonConfig>,
    /// Identity authority resolved for every production TLS request (ADR 0026).
    pub hosted_identity: Option<HostedIdentityConfig>,
    /// The operational listener (ADR 0045): liveness, readiness and metrics, off when `None`.
    pub ops: Option<OpsListenerConfig>,
}

/// Which driver one daemon opens (design 34 § 3): configuration, never a request.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub enum DriverSelection {
    /// The host driver over `workspaces`, as every daemon before design 34.
    #[default]
    Host,
    /// The namespace driver, read from design 28's self-contained JSON kubeconfig and its
    /// `b10x-substrate/namespace-driver` extension at `config`. Nothing else is read: no ambient
    /// kubeconfig, no environment and no in-cluster account.
    Kubernetes { config: PathBuf },
}

/// The operational listener: plaintext, unauthenticated, `GET /livez`, `/readyz` and `/metrics`
/// only, on an address of its own (ADR 0045).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OpsListenerConfig {
    pub listen: SocketAddr,
    /// Capability facts readiness requires the startup snapshot to publish (decision 5).
    pub require_facts: Vec<String>,
}

/// One operator-declared trusted key for delegated context: a `kid`, its issuer, public material.
///
/// The daemon's own configuration vocabulary. Which service signs is exactly this declaration and
/// nothing else in the codebase (ADR 0011), so identity-signed and connectors-signed differ here
/// and nowhere else.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DelegatedContextKey {
    pub kid: String,
    pub issuer: String,
    /// A 32-byte Ed25519 verifying key. Never a seed and never a signing key: substrate mints no
    /// delegated context and holds nothing that could.
    pub public_key: [u8; 32],
}

/// One operator-declared egress aperture: a name and one destination tuple (ADR 0013).
///
/// The daemon's own configuration vocabulary, not the driver's — invariant 4 is why it is declared
/// here rather than re-exported from `substrate_host`. `serve` resolves the host once and converts
/// it at the composition root, and nowhere else.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EgressAperture {
    pub name: String,
    pub host: String,
    pub port: u16,
    /// The declared byte ceiling over both directions summed, per run (ADR 0014).
    ///
    /// The daemon's vocabulary again, and again not the driver's: `serve` carries it across at the
    /// composition root with the rest of the declaration. `None` is what every aperture declared
    /// before ADR 0014 is, and installs exactly what it installed then.
    pub max_bytes: Option<u64>,
}

/// One operator-declared local endpoint: an aperture name, the port its listener takes inside a
/// run, and the host directory of Unix sockets its relays connect into (ADR 0054 decision 1).
///
/// The daemon's own configuration vocabulary, converted at the composition root (invariant 4).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LocalEndpointConfig {
    pub name: String,
    pub port: u16,
    pub directory: PathBuf,
}

/// One operator-declared writable host root: a name in the root-name set and the absolute host
/// directory behind it (ADR 0038 decision 2).
///
/// The daemon's own configuration vocabulary, converted at the composition root as a secret slot
/// is (invariant 4).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WritableRootConfig {
    pub name: String,
    pub path: PathBuf,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GitSourceConfig {
    pub name: String,
    pub base_url: String,
}

/// One operator-declared secret slot: a name, and the file behind it (ADR 0012).
///
/// The daemon's own configuration vocabulary, not the driver's. Invariant 4 is why it is declared
/// here rather than re-exported from `substrate_host`: a second driver written against the port
/// would otherwise find the daemon already shaped around the first one's types. `serve` converts it
/// at the composition root, and nowhere else.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SecretSlot {
    pub name: String,
    pub path: PathBuf,
}

/// Authenticated TCP listener for hosted/private-overlay composition.
#[derive(Debug, Clone)]
pub struct TcpDaemonConfig {
    pub listen: SocketAddr,
    pub path_prefix: String,
    pub bearer_file: PathBuf,
    pub subject: String,
    pub actor: String,
    pub private_overlay: bool,
    /// Explicit acknowledgement that the static-bearer transport is not the accepted hosted
    /// trust-envelope profile and must not be exposed as a production control surface.
    pub development_only: bool,
}

impl DaemonConfig {
    pub fn minimum(
        socket: impl Into<PathBuf>,
        state: impl Into<PathBuf>,
        workspaces: impl Into<PathBuf>,
        deployment: impl Into<String>,
        allow_uids: Vec<u32>,
    ) -> Self {
        Self {
            socket: socket.into(),
            state: state.into(),
            driver: DriverSelection::Host,
            workspaces: workspaces.into(),
            deployment: deployment.into(),
            allow_uids,
            allow_unrecorded_sessions: false,
            cgroup_root: None,
            project_quota_ids: None,
            exec_cpu_cores: 1,
            tmp_bytes: None,
            git_sources: Vec::new(),
            bubblewrap: PathBuf::from("/usr/bin/bwrap"),
            event_retention: 10_000,
            secret_slots: Vec::new(),
            egress_apertures: Vec::new(),
            local_endpoints: Vec::new(),
            writable_roots: Vec::new(),
            ca_bundle: None,
            exec_gate: None,
            image_store: None,
            image_store_bytes: crate::DEFAULT_IMAGE_STORE_BYTES,
            delegated_context_keys: Vec::new(),
            require_delegated_context: false,
            tcp: None,
            tls: None,
            hosted_identity: None,
            ops: None,
        }
    }
}

/// Serve one daemon until the process receives its shutdown signal.
///
/// # Errors
///
/// Returns an error before serving if the configuration or required host isolation is invalid,
/// and after serving if the shutdown signal cannot be installed.
#[allow(clippy::too_many_lines)] // Startup proof, ownership, and accept-loop cleanup stay adjacent.
pub async fn serve(config: DaemonConfig) -> anyhow::Result<()> {
    if config.tcp.is_some() && config.tls.is_some() {
        bail!(
            "tls.listener-config-invalid: development TCP and production TLS are mutually exclusive"
        );
    }
    if config.tls.is_some() != config.hosted_identity.is_some() {
        bail!(
            "auth.listener-config-invalid: production TLS and hosted Identity admission require each other"
        );
    }
    if config.tcp.is_none() && config.tls.is_none() && config.allow_uids.is_empty() {
        bail!("at least one explicit --allow-uid mapping is required");
    }
    if config.deployment.is_empty()
        || !config
            .deployment
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-'))
    {
        bail!("deployment must be a non-empty stable identifier");
    }
    prepare_private_state_path(&config.state)?;
    let _instance_lock = lock_state_identity(&config.state)?;
    if config.tcp.is_none() && config.tls.is_none() {
        prepare_socket(&config.socket)?;
    }
    if config.event_retention == 0 {
        bail!("event retention must be nonzero");
    }
    check_ops_listener(&config)?;
    let host = match &config.driver {
        DriverSelection::Host => Some(check_host_declarations(&config)?),
        DriverSelection::Kubernetes { .. } => {
            check_kubernetes_selection(&config)?;
            None
        }
    };
    // Every posture and both drivers: what a read-only source must not meet is the daemon's own
    // configuration, whichever listener admits the caller (ADR 0010, amendment of 2026-11-22).
    let private_host_paths = PrivateHostPaths::of(&config)?;
    // Resolved before any listener exists: a trust anchor that only becomes usable later would let
    // the daemon serve mutations it could not attribute (ADR 0011).
    let delegated_context = resolve_delegated_context(
        &config.delegated_context_keys,
        config.require_delegated_context,
    )?;
    let tls_identity = config
        .tls
        .as_ref()
        .map(|tls| {
            load_server_config(tls).map_err(|error| {
                anyhow!(
                    "{}: production TLS identity material refused",
                    error.startup_code()
                )
            })
        })
        .transpose()?;
    let hosted_admission = config
        .hosted_identity
        .as_ref()
        .map(HostedAdmission::load)
        .transpose()?;
    let store = Arc::new(
        Store::open_with_event_retention(&config.state, config.event_retention)
            .context("open durable state")?,
    );
    std::fs::set_permissions(&config.state, std::fs::Permissions::from_mode(0o600))
        .context("restrict durable state database")?;
    let (driver, host_processes, namespace) = if let Some(declared) = host {
        let opened = open_host_driver(&config, declared)?;
        (opened.driver, opened.processes, None)
    } else {
        let namespace = open_namespace_driver(&config, &store)?;
        (
            Arc::clone(&namespace) as Arc<dyn substrate_host::Driver>,
            None,
            Some(namespace),
        )
    };
    let mut app = App::with_delegated_context(
        store,
        driver,
        config.deployment,
        Arc::new(SystemAuthority),
        delegated_context,
        private_host_paths,
    )?;
    let configured = Arc::get_mut(&mut app)
        .context("configure capture policy before sharing the application")?;
    configured.allow_unrecorded_sessions = config.allow_unrecorded_sessions;
    configured.image_store_bytes = config.image_store_bytes;
    configured.local_endpoints = config
        .local_endpoints
        .iter()
        .map(|endpoint| endpoint.name.clone())
        .collect();
    // S7: without a driver, the logs an earlier run left are still read from the state
    // directory; nothing is created there and nothing runs.
    let host_process_logs = if host_processes.is_none() {
        Some(
            substrate_host::StoredProcessLogs::open(&process_state_root(&config.state))
                as Arc<dyn substrate_host::ProcessLogs>,
        )
    } else {
        None
    };
    let configured = Arc::get_mut(&mut app)
        .context("configure host processes before sharing the application")?;
    configured.host_processes = host_processes;
    configured.host_process_logs = host_process_logs;
    app.sweep_expired().await;
    let maintenance = MaintenanceTasks::start(&app);
    // Design 34 § 6.1: steps 2 to 7 run, and run again, in the driver's own task; until they
    // succeed every driver fact is absent and the daemon still serves.
    // ADR 0045 D5 A: readiness reads the snapshot taken once that first open sequence has
    // finished or failed, never one taken before its probe could run.
    let opening_settled = namespace.as_ref().map(|namespace| {
        let namespace = Arc::clone(namespace);
        async move { namespace.opening_settles().await }
    });
    let _driver_task = DriverTask(namespace.map(|namespace| tokio::spawn(namespace.serve())));
    let _ops_listener =
        start_ops_listener(&app, &maintenance, config.ops.as_ref(), opening_settled).await?;
    if let Some(tcp) = config.tcp.as_ref() {
        let result = serve_tcp(Arc::clone(&app), tcp).await;
        maintenance.abort();
        return result;
    }
    if let (Some(tls), Some(identity)) = (config.tls.as_ref(), tls_identity) {
        let hosted_admission = hosted_admission.ok_or_else(|| {
            anyhow!(
                "auth.listener-config-invalid: production TLS requires hosted Identity admission"
            )
        })?;
        let result = serve_tls(Arc::clone(&app), tls, identity, hosted_admission).await;
        maintenance.abort();
        return result;
    }
    let listener = bind_api_socket(&config.socket)?;
    let socket_cleanup = SocketCleanup(config.socket.clone());
    let listener = UnixListener::from_std(listener).context("register unix socket")?;
    let allowed = config.allow_uids.into_iter().collect::<BTreeSet<_>>();
    let transport_policy = UnixTransportPolicy::production();
    let connection_limits = ConnectionLimits::new(&allowed, transport_policy);
    app.telemetry
        .register_listener(Listener::Unix, connection_limits.gauge());
    let request_metrics = RequestMetrics::new(&app, Listener::Unix);
    let shutdown = shutdown_signal();
    tokio::pin!(shutdown);
    let mut connections = tokio::task::JoinSet::new();
    app.telemetry.start_accepting();
    info!(socket = %config.socket.display(), "substrate ready");

    loop {
        tokio::select! {
            accepted = accept_authorized(
                &listener,
                &allowed,
                &connection_limits,
                transport_policy.accept_retry_delay,
            ) => {
                let AcceptedConnection {
                    stream,
                    peer,
                    permit,
                } = accepted;
                let uid = peer.uid;
                let identity = peer.identity();
                let service = router(Arc::clone(&app))
                    .layer(Extension(identity))
                    .layer(middleware::from_fn_with_state(
                        request_metrics.clone(),
                        record_request,
                    ));
                connections.spawn(async move {
                    let io = TokioIo::new(stream);
                    let builder = http1_builder(transport_policy);
                    let connection = builder
                        .serve_connection(
                            io,
                            TowerToHyperService::new(admitted_service(&permit, service)),
                        )
                        .with_upgrades();
                    match enforce_connection_lifetime(
                        permit,
                        transport_policy.connection_lifetime,
                        connection,
                    )
                    .await
                    {
                        Ok(Ok(())) => {}
                        Ok(Err(error)) => warn!(%error, "unix HTTP connection failed"),
                        Err(_) => warn!(uid, "unix HTTP connection lifetime expired"),
                    }
                });
            }
            joined = connections.join_next(), if !connections.is_empty() => {
                if let Some(Err(error)) = joined {
                    warn!(%error, "unix connection task failed");
                }
            }
            signal = &mut shutdown => {
                // Readiness turns before any listener closes (ADR 0045 decision 6).
                app.telemetry.stop_accepting();
                signal?;
                break;
            }
        }
    }
    maintenance.abort();
    drop(listener);
    connections.abort_all();
    while let Some(result) = connections.join_next().await {
        if let Err(error) = result
            && !error.is_cancelled()
        {
            warn!(%error, "unix connection task failed while stopping");
        }
    }
    app.driver
        .shutdown()
        .await
        .map_err(|error| anyhow!("driver shutdown refused: {}: {}", error.code, error.message))?;
    drop(socket_cleanup);
    Ok(())
}

/// The namespace driver's Lease and probe task, aborted when serving ends on any path.
struct DriverTask(Option<tokio::task::JoinHandle<()>>);

impl Drop for DriverTask {
    fn drop(&mut self) {
        if let Some(task) = &self.0 {
            task.abort();
        }
    }
}

/// What the host driver's startup checks resolved, carried to [`open_host_driver`].
struct HostDeclarations {
    git_sources: Vec<substrate_host::GitSourceBinding>,
    egress_apertures: Vec<substrate_host::EgressAperture>,
    local_endpoints: Vec<substrate_host::LocalEndpoint>,
}

/// The host driver and, on a Unix-socket-only daemon that proved it, the host-process supervisor.
struct OpenedHost {
    driver: Arc<dyn substrate_host::Driver>,
    processes: Option<Arc<dyn substrate_host::ProcessSupervisor>>,
}

/// Every startup rule the host driver's own declarations must satisfy, in the order they have
/// always been checked.
fn check_host_declarations(config: &DaemonConfig) -> anyhow::Result<HostDeclarations> {
    check_secret_slots(&config.secret_slots)?;
    let git_sources = config
        .git_sources
        .iter()
        .map(|source| {
            substrate_host::GitSourceBinding::new(
                source.name.clone(),
                &source.base_url,
                config.ca_bundle.clone(),
            )
            .map_err(|_| anyhow!("workspace.git-source-invalid: Git source binding refused"))
        })
        .collect::<Result<Vec<_>, _>>()?;
    // Resolved once, here, and pinned for the process's lifetime: the sandbox gets no resolver, so
    // a name that only resolves later resolves nowhere at all (ADR 0013).
    let egress_apertures = resolve_egress_apertures(&config.egress_apertures)?;
    let local_endpoints = open_local_endpoints(&config.local_endpoints, &config.egress_apertures)?;
    check_git_root_host_paths(&config.workspaces)?;
    check_writable_roots(
        &config.writable_roots,
        &config.workspaces,
        state_directory(&config.state)?,
        nix::unistd::Uid::effective().as_raw(),
    )?;
    check_writable_roots_clear_of(&config.writable_roots, &protected_host_paths(config))?;
    check_writable_roots_outside_local_endpoints(&config.writable_roots, &config.local_endpoints)?;
    check_local_endpoints_apart(config)?;
    check_ca_bundle(config.ca_bundle.as_deref())?;
    Ok(HostDeclarations {
        git_sources,
        egress_apertures,
        local_endpoints,
    })
}

/// Opens every declared local endpoint's directory once and holds it (ADR 0054 decisions 1 and
/// 2).
///
/// # Errors
///
/// `config.local-endpoint-invalid`, naming the endpoint and never its path, for a name declared
/// twice or also declared as an egress aperture, more apertures of both kinds than
/// `MAX_DEPLOYMENT_EGRESS_APERTURES`, and a declaration the host driver cannot open: a bad name,
/// a port of zero, a path that is not absolute, an entry that is not a directory or is a
/// symbolic link, or a directory not owned by this daemon's effective uid or writable by its
/// group or by others.
fn open_local_endpoints(
    declared: &[LocalEndpointConfig],
    apertures: &[EgressAperture],
) -> anyhow::Result<Vec<substrate_host::LocalEndpoint>> {
    const CODE: &str = substrate_host::local_endpoint::LOCAL_ENDPOINT_INVALID;
    if declared.len() + apertures.len() > MAX_DEPLOYMENT_EGRESS_APERTURES {
        bail!(
            "{CODE}: at most {MAX_DEPLOYMENT_EGRESS_APERTURES} egress apertures and local \
             endpoints may be declared together"
        );
    }
    let mut names: BTreeSet<&str> = apertures
        .iter()
        .map(|aperture| aperture.name.as_str())
        .collect();
    let mut opened = Vec::with_capacity(declared.len());
    for endpoint in declared {
        if apertures
            .iter()
            .any(|aperture| aperture.name == endpoint.name)
        {
            bail!(
                "{CODE}: {} is declared both as an egress aperture and as a local endpoint",
                endpoint.name
            );
        }
        if !names.insert(endpoint.name.as_str()) {
            bail!(
                "{CODE}: local endpoint {} is declared more than once",
                endpoint.name
            );
        }
        let endpoint =
            substrate_host::LocalEndpoint::open(&endpoint.name, endpoint.port, &endpoint.directory)
                .map_err(|error| anyhow!("{}: {}", error.code, error.message))?;
        if let Some(earlier) = opened
            .iter()
            .find(|earlier: &&substrate_host::LocalEndpoint| earlier.same_directory(&endpoint))
        {
            bail!(
                "{CODE}: local endpoints {} and {} are declared over one directory",
                earlier.name,
                endpoint.name
            );
        }
        opened.push(endpoint);
    }
    Ok(opened)
}

/// Refuses a local endpoint directory that meets a path the daemon owns (ADR 0054 decision 2):
/// the workspace root, the state directory, or any of [`protected_host_paths`]. A directory at or
/// beneath the workspace root is one a run may hold read-write (a workspace, or a directory
/// `workspace.adopt` serves), so a run could create the entries a relay reaches; a directory
/// holding the API socket, or another path of the daemon's, lets a key name it. Each path is
/// compared as written and as resolved, in both directions.
///
/// # Errors
///
/// `config.local-endpoint-invalid`, naming the endpoint and what its directory meets, never a
/// path.
fn check_local_endpoints_apart(config: &DaemonConfig) -> anyhow::Result<()> {
    const CODE: &str = substrate_host::local_endpoint::LOCAL_ENDPOINT_INVALID;
    if config.local_endpoints.is_empty() {
        return Ok(());
    }
    let mut owned = vec![
        (config.workspaces.clone(), "the workspace root".to_owned()),
        (
            state_directory(&config.state)?.to_path_buf(),
            "the state directory".to_owned(),
        ),
    ];
    owned.extend(
        protected_host_paths(config)
            .into_iter()
            .filter(|(path, _)| {
                !config
                    .local_endpoints
                    .iter()
                    .any(|endpoint| &endpoint.directory == path)
            }),
    );
    let mut forms = Vec::new();
    for (path, what) in &owned {
        if let Ok(absolute) = std::path::absolute(path) {
            forms.push((absolute, what));
        }
        forms.push((resolved_prefix(path)?, what));
    }
    for endpoint in &config.local_endpoints {
        let mut directories = vec![resolved_prefix(&endpoint.directory)?];
        if let Ok(absolute) = std::path::absolute(&endpoint.directory) {
            directories.push(absolute);
        }
        for directory in &directories {
            if let Some((_, what)) = forms
                .iter()
                .find(|(path, _)| directory.starts_with(path) || path.starts_with(directory))
            {
                bail!(
                    "{CODE}: the directory of local endpoint {} meets {what}",
                    endpoint.name
                );
            }
        }
    }
    Ok(())
}

/// Design 34 § 3: beside `--driver kubernetes` a host-only declaration is refused by name, never
/// set aside. `main` refuses the same flags in `clap`; this holds a caller that builds the
/// configuration itself to the same rule. The bubblewrap path and the CPU ceiling carry defaults
/// a value cannot be told apart from, so only `clap` sees those two.
fn check_kubernetes_selection(config: &DaemonConfig) -> anyhow::Result<()> {
    let declared = [
        ("workspaces", !config.workspaces.as_os_str().is_empty()),
        ("cgroup_root", config.cgroup_root.is_some()),
        ("project_quota_ids", config.project_quota_ids.is_some()),
        ("git_sources", !config.git_sources.is_empty()),
        ("secret_slots", !config.secret_slots.is_empty()),
        ("egress_apertures", !config.egress_apertures.is_empty()),
        ("local_endpoints", !config.local_endpoints.is_empty()),
        ("writable_roots", !config.writable_roots.is_empty()),
        ("ca_bundle", config.ca_bundle.is_some()),
        ("exec_gate", config.exec_gate.is_some()),
        ("image_store", config.image_store.is_some()),
    ];
    if let Some((field, _)) = declared.into_iter().find(|(_, declared)| *declared) {
        bail!(
            "config.driver-conflict: {field} is a host driver setting, and the kubernetes driver \
             reads none"
        );
    }
    Ok(())
}

/// Opens the host driver over the checked declarations, with host processes when this daemon's
/// one listener is the personal Unix socket.
fn open_host_driver(
    config: &DaemonConfig,
    declared: HostDeclarations,
) -> anyhow::Result<OpenedHost> {
    let mut host_config = HostConfig::minimum(&config.workspaces);
    host_config.config_generation = configuration_generation(config);
    host_config.cgroup_root.clone_from(&config.cgroup_root);
    host_config.project_quota_ids = config.project_quota_ids;
    host_config.exec_cpu_cores = config.exec_cpu_cores;
    host_config.tmp_bytes = config.tmp_bytes;
    host_config.git_sources = declared.git_sources;
    host_config.bubblewrap.clone_from(&config.bubblewrap);
    host_config.event_retention = config.event_retention;
    host_config.secret_slots = config
        .secret_slots
        .iter()
        .map(|slot| substrate_host::SecretSlot {
            name: slot.name.clone(),
            path: slot.path.clone(),
        })
        .collect();
    host_config.egress_apertures = declared.egress_apertures;
    host_config.local_endpoints = declared.local_endpoints;
    host_config.writable_roots = config
        .writable_roots
        .iter()
        .map(|root| substrate_host::DeclaredWritableRoot {
            name: root.name.clone(),
            path: root.path.clone(),
        })
        .collect();
    host_config.aperture_root = aperture_state_root(&config.state);
    host_config.ca_bundle.clone_from(&config.ca_bundle);
    host_config.exec_gate.clone_from(&config.exec_gate);
    host_config.image_store.clone_from(&config.image_store);
    // ADR 0036 S2: host processes are served only by a daemon whose one listener is the personal
    // Unix socket, and only once the driver proved the delegated cgroup root usable for process
    // cgroups. Any other daemon opens no driver and publishes no `process.host`; every start it
    // receives is a named refusal, and nothing degrades into a weaker profile.
    let unix_only = config.tcp.is_none() && config.tls.is_none();
    let host_processes = if unix_only {
        match substrate_host::host_process::HostProcessSupervisor::open(
            host_config.cgroup_root.as_deref(),
            &process_state_root(&config.state),
        ) {
            Ok(supervisor) => Some(supervisor as Arc<dyn substrate_host::ProcessSupervisor>),
            Err(error) => {
                info!(code = error.code, "host processes are not served");
                None
            }
        }
    } else {
        None
    };
    host_config.host_processes = host_processes.is_some();
    let driver = HostDriver::open(host_config).context("open host driver")?;
    Ok(OpenedHost {
        driver,
        processes: host_processes,
    })
}

/// Design 34 § 6.1 step 1: loads the namespace driver from the one configuration file the
/// operator named, over the store's backend ledger. A file that does not load stops the daemon
/// with its reason code; whether the cluster opens the driver is the driver task's to find out.
/// The configuration names no subject: the daemon's subject stays the peer's credentials.
fn open_namespace_driver(
    config: &DaemonConfig,
    store: &Arc<Store>,
) -> anyhow::Result<Arc<substrate_kubernetes::NamespaceDriver>> {
    let DriverSelection::Kubernetes { config: path } = &config.driver else {
        bail!("config.driver-conflict: the namespace driver was opened for the host selection");
    };
    let ledger = Arc::new(crate::StoreBackendLedger::new(
        Arc::clone(store),
        config.deployment.clone(),
        Arc::new(SystemAuthority),
    ));
    let driver = substrate_kubernetes::NamespaceDriver::load(path, &config.deployment, ledger)
        .map_err(|refused| anyhow!("{}: {}", refused.code, refused.message))?
        .with_event_retention(config.event_retention);
    Ok(Arc::new(driver))
}

/// Every rule a declared slot must satisfy before the daemon will serve at all.
///
/// Startup is the right place for all of it. A slot that only turns out to be undeclarable on the
/// first start that names it is a refusal the operator hears from a client instead of from the
/// process they configured.
///
/// # Errors
///
/// Returns the first rule broken, naming the slot and never reading its bytes.
#[allow(clippy::verbose_bit_mask)] // Permission masks read better than bit-position arithmetic.
fn check_secret_slots(slots: &[SecretSlot]) -> anyhow::Result<()> {
    let mut declared: BTreeSet<&str> = BTreeSet::new();
    for slot in slots {
        if !substrate_wire::valid_secret_slot_name(&slot.name) {
            bail!("secret slot names must match [a-z][a-z0-9_]{{0,63}}");
        }
        if !declared.insert(slot.name.as_str()) {
            bail!("secret slot {} is declared more than once", slot.name);
        }
        let metadata = std::fs::symlink_metadata(&slot.path)
            .with_context(|| format!("inspect the file declared for secret slot {}", slot.name))?;
        let mode = metadata.permissions().mode();
        if !metadata.is_file()
            || metadata.len() == 0
            || metadata.len() > substrate_wire::MAX_SECRET_SLOT_BYTES
            || metadata.uid() != nix::unistd::geteuid().as_raw()
            || mode & 0o077 != 0
        {
            bail!(
                "secret slot {} must name one bounded regular file with private workload ownership",
                slot.name
            );
        }
    }
    Ok(())
}

/// How many egress apertures one deployment may declare: the wire's
/// [`substrate_wire::MAX_DEPLOYMENT_EGRESS_APERTURES`] (ADR 0013, amended 2026-11-20), which also
/// bounds the `exec.egress-apertures` fact this host publishes.
const MAX_DEPLOYMENT_EGRESS_APERTURES: usize =
    substrate_wire::MAX_DEPLOYMENT_EGRESS_APERTURES as usize;

/// Resolves every declared aperture exactly once, at declaration, and pins what it resolved to.
///
/// DNS is outside the aperture. A run gets no resolver and performs no lookup, so a destination
/// that is not an address by the time the daemon is ready is a destination this daemon cannot
/// reach — said here, at startup, rather than by a run failing later for a reason nobody logged.
///
/// # Errors
///
/// Returns the first rule broken, naming the aperture.
fn resolve_egress_apertures(
    declared: &[EgressAperture],
) -> anyhow::Result<Vec<substrate_host::EgressAperture>> {
    if declared.len() > MAX_DEPLOYMENT_EGRESS_APERTURES {
        bail!("at most {MAX_DEPLOYMENT_EGRESS_APERTURES} egress apertures may be declared");
    }
    let mut names: BTreeSet<&str> = BTreeSet::new();
    let mut resolved = Vec::with_capacity(declared.len());
    for aperture in declared {
        if !substrate_wire::valid_aperture_name(&aperture.name) {
            bail!("egress aperture names must match [a-z][a-z0-9_]{{0,63}}");
        }
        if !names.insert(aperture.name.as_str()) {
            bail!(
                "egress aperture {} is declared more than once",
                aperture.name
            );
        }
        if aperture.port == 0 {
            bail!("egress aperture {} declares no port", aperture.name);
        }
        // A ceiling of zero passes nothing, which no operator means and no run could use. Said
        // here rather than served, because an aperture that refuses its first byte is an outage
        // with a declaration behind it (ADR 0014).
        if aperture.max_bytes == Some(0) {
            bail!(
                "egress aperture {} declares a byte ceiling of zero",
                aperture.name
            );
        }
        let pinned =
            std::net::ToSocketAddrs::to_socket_addrs(&(aperture.host.as_str(), aperture.port))
                .with_context(|| {
                    format!(
                        "resolve the destination of egress aperture {}",
                        aperture.name
                    )
                })?
                .find(std::net::SocketAddr::is_ipv4)
                .ok_or_else(|| {
                    anyhow::anyhow!(
                        "egress aperture {} resolved to no IPv4 destination",
                        aperture.name
                    )
                })?;
        resolved.push(substrate_host::EgressAperture {
            max_bytes: aperture.max_bytes,
            name: aperture.name.clone(),
            host: aperture.host.clone(),
            port: aperture.port,
            pinned,
        });
    }
    Ok(resolved)
}

/// The directory holding the durable state database and everything keyed beside it: the
/// aperture and host-process state roots and the instance lock.
pub(crate) fn state_directory(state: &Path) -> anyhow::Result<&Path> {
    state
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .context("durable state path requires a parent directory")
}

/// `path` with every symlink in its existing prefix resolved, and the part that does not exist yet
/// appended as written: what a later `create_dir_all` would make.
pub(crate) fn resolved_prefix(path: &Path) -> anyhow::Result<PathBuf> {
    let absolute =
        std::path::absolute(path).with_context(|| format!("make {} absolute", path.display()))?;
    let mut existing = absolute.as_path();
    let mut rest = Vec::new();
    loop {
        match std::fs::canonicalize(existing) {
            Ok(resolved) => {
                return Ok(rest
                    .into_iter()
                    .rev()
                    .fold(resolved, |path: PathBuf, part| path.join(part)));
            }
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                let (Some(parent), Some(name)) = (existing.parent(), existing.file_name()) else {
                    return Err(error).with_context(|| format!("resolve {}", path.display()));
                };
                rest.push(name);
                existing = parent;
            }
            Err(error) => return Err(error).with_context(|| format!("resolve {}", path.display())),
        }
    }
}

/// Refuses, naming the root and the condition, any writable host root the driver could not bind
/// exactly as declared (ADR 0038 decision 2). Each must have a name in the root-name set declared
/// once, and a path that is absolute and in normal form, exists as a directory reached through no
/// symlink, is owned by `uid` (the daemon's own), and neither lies under nor contains the
/// workspace root or the state directory: a program could otherwise write another workspace, or
/// this daemon's own ledger.
///
/// The driver opens each root again, by descriptor, at every start that names it; this is the
/// startup half, so a declaration that could never be served stops the daemon rather than turning
/// into a refusal on every run.
///
/// # Errors
///
/// Returns the first rule broken, prefixed `config.writable-root-invalid`.
/// The longest workspace root, in bytes, under which every Git root's applied `host_path` is
/// within its wire bound (ADR 0053 decision 7). A Git root's `host_path` is the workspace root
/// joined with the workspace's root name: the root's bytes, one `/`, and at most
/// `MAX_ROOT_NAME_BYTES` (255) bytes of name. So the root may hold
/// `MAX_READ_ONLY_FILE_PATH_BYTES - 1 - MAX_ROOT_NAME_BYTES` = 4,000 - 1 - 255 = 3,744 bytes.
const MAX_GIT_ROOT_WORKSPACE_ROOT_BYTES: usize =
    substrate_wire::MAX_READ_ONLY_FILE_PATH_BYTES - 1 - substrate_wire::MAX_ROOT_NAME_BYTES;

/// Refuses a workspace root under which a Git root's `host_path` could exceed
/// `MAX_READ_ONLY_FILE_PATH_BYTES`, by name, before anything is opened. The host driver's
/// `pin_git` holds the same bound at the open.
fn check_git_root_host_paths(workspaces: &Path) -> anyhow::Result<()> {
    let bytes = workspaces.as_os_str().len();
    if bytes > MAX_GIT_ROOT_WORKSPACE_ROOT_BYTES {
        bail!(
            "config.workspace-root-invalid: the workspace root is {bytes} bytes; a Git root's \
             host path beneath it would exceed {} bytes, so the root holds at most \
             {MAX_GIT_ROOT_WORKSPACE_ROOT_BYTES} bytes",
            substrate_wire::MAX_READ_ONLY_FILE_PATH_BYTES
        );
    }
    Ok(())
}

fn check_writable_roots(
    declared: &[WritableRootConfig],
    workspaces: &Path,
    state_directory: &Path,
    uid: u32,
) -> anyhow::Result<()> {
    let workspaces = resolved_prefix(workspaces)?;
    let state_directory = resolved_prefix(state_directory)?;
    let mut names: BTreeSet<&str> = BTreeSet::new();
    for root in declared {
        let name = root.name.as_str();
        let path = root.path.as_path();
        let refuse = |condition: &str| {
            anyhow!("config.writable-root-invalid: writable root {name:?} {condition}")
        };
        if !substrate_wire::is_root_name(name) {
            return Err(refuse("is not a valid root name"));
        }
        if !names.insert(name) {
            return Err(refuse("is declared more than once"));
        }
        // ADR 0038 decision 2: the applied record states the bound host path as a string, so a
        // path with no exact string form can never be recorded as bound.
        if path.to_str().is_none() {
            return Err(refuse("does not name a UTF-8 path"));
        }
        // ADR 0053 decision 7: the applied record states the path whole, so a path longer than
        // its wire bound could never be recorded and is refused here, never shortened.
        if path.as_os_str().len() > substrate_wire::MAX_READ_ONLY_FILE_PATH_BYTES {
            return Err(refuse(&format!(
                "names a path longer than {} bytes",
                substrate_wire::MAX_READ_ONLY_FILE_PATH_BYTES
            )));
        }
        if !path.is_absolute() {
            return Err(refuse("does not name an absolute path"));
        }
        let normal = path
            .components()
            .skip(1)
            .all(|component| matches!(component, std::path::Component::Normal(_)))
            && path.components().collect::<PathBuf>().as_os_str() == path.as_os_str();
        if !normal {
            return Err(refuse("does not name a path in normal form"));
        }
        let metadata = match std::fs::symlink_metadata(path) {
            Ok(metadata) => metadata,
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                return Err(refuse("does not exist"));
            }
            Err(error) => {
                return Err(error).with_context(|| format!("inspect writable root {name:?}"));
            }
        };
        if !metadata.is_dir() {
            return Err(refuse("is not a directory"));
        }
        if std::fs::canonicalize(path).ok().as_deref() != Some(path) {
            return Err(refuse("is reached through a symlink"));
        }
        if metadata.uid() != uid {
            return Err(refuse(&format!("is not owned by the daemon's uid {uid}")));
        }
        for (reserved, what) in [
            (&workspaces, "the workspace root"),
            (&state_directory, "the state directory"),
        ] {
            if path.starts_with(reserved) {
                return Err(refuse(&format!("lies under {what}")));
            }
            if reserved.starts_with(path) {
                return Err(refuse(&format!("contains {what}")));
            }
        }
    }
    Ok(())
}

/// Every host path the daemon trusts outside the workspace root and the state directory, each
/// with what it is: the daemon executable, the API socket, the bubblewrap binary, every
/// secret-slot source, the CA bundle, the delegated cgroup root, the production TLS private key
/// and certificate chain, the hosted Identity CA bundle and the static-bearer file. A program
/// given a writable root containing one could replace the daemon or the confinement binary, read
/// or rewrite a secret, the daemon's identity key or the bearer it admits, swap a trust anchor,
/// talk to the API as the daemon's peer or move itself out of its cgroup.
fn protected_host_paths(config: &DaemonConfig) -> Vec<(PathBuf, String)> {
    let mut protected = vec![
        (config.socket.clone(), "the API socket".to_owned()),
        (
            config.bubblewrap.clone(),
            "the bubblewrap binary".to_owned(),
        ),
    ];
    if let Ok(executable) = std::env::current_exe() {
        protected.push((executable, "the daemon executable".to_owned()));
    }
    if let Some(tls) = &config.tls {
        protected.push((tls.private_key.clone(), "the TLS private key".to_owned()));
        protected.push((
            tls.certificate_chain.clone(),
            "the TLS certificate chain".to_owned(),
        ));
    }
    if let Some(identity) = &config.hosted_identity {
        protected.push((
            identity.ca_bundle.clone(),
            "the hosted Identity CA bundle".to_owned(),
        ));
    }
    if let Some(tcp) = &config.tcp {
        protected.push((tcp.bearer_file.clone(), "the static-bearer file".to_owned()));
    }
    protected.extend(config.secret_slots.iter().map(|slot| {
        (
            slot.path.clone(),
            format!("the source of secret slot {:?}", slot.name),
        )
    }));
    if let Some(ca_bundle) = &config.ca_bundle {
        protected.push((ca_bundle.clone(), "the CA bundle".to_owned()));
    }
    if let Some(cgroup_root) = &config.cgroup_root {
        protected.push((cgroup_root.clone(), "the delegated cgroup root".to_owned()));
    }
    protected.extend(config.local_endpoints.iter().map(|endpoint| {
        (
            endpoint.directory.clone(),
            format!("the directory of local endpoint {:?}", endpoint.name),
        )
    }));
    protected
}

/// Refuses, naming the root, a writable root that lies under a local endpoint's directory
/// (ADR 0054 decision 2): a run that could write there could create a socket under another
/// run's name. [`check_writable_roots_clear_of`] refuses one that equals or contains it.
///
/// # Errors
///
/// Returns the first such root, prefixed `config.writable-root-invalid`.
fn check_writable_roots_outside_local_endpoints(
    declared: &[WritableRootConfig],
    local_endpoints: &[LocalEndpointConfig],
) -> anyhow::Result<()> {
    for endpoint in local_endpoints {
        let directory = resolved_prefix(&endpoint.directory)?;
        if let Some(root) = declared
            .iter()
            .find(|root| resolved_prefix(&root.path).is_ok_and(|path| path.starts_with(&directory)))
        {
            bail!(
                "config.writable-root-invalid: writable root {:?} lies under the directory of \
                 local endpoint {:?}",
                root.name,
                endpoint.name
            );
        }
    }
    Ok(())
}

/// Refuses, naming the root, a writable root that equals or contains any of `protected`
/// ([`protected_host_paths`]). Each protected path is compared both as written and as resolved,
/// so a symlink to it inside the root and the root holding its target are both refused.
///
/// # Errors
///
/// Returns the first containment found, prefixed `config.writable-root-invalid`.
fn check_writable_roots_clear_of(
    declared: &[WritableRootConfig],
    protected: &[(PathBuf, String)],
) -> anyhow::Result<()> {
    let mut forms = Vec::new();
    for (path, what) in protected {
        if let Ok(absolute) = std::path::absolute(path) {
            forms.push((absolute, what));
        }
        forms.push((resolved_prefix(path)?, what));
    }
    for root in declared {
        let resolved = resolved_prefix(&root.path)?;
        for (path, what) in &forms {
            if path.starts_with(&root.path) || path.starts_with(&resolved) {
                return Err(anyhow!(
                    "config.writable-root-invalid: writable root {:?} contains {what}",
                    root.name
                ));
            }
        }
    }
    Ok(())
}

/// The trust anchor must exist and be readable now, not on the first run that needs it.
///
/// # Errors
///
/// Returns why the configured bundle cannot be snapshotted per run.
fn check_ca_bundle(path: Option<&std::path::Path>) -> anyhow::Result<()> {
    let Some(path) = path else {
        return Ok(());
    };
    let metadata = std::fs::symlink_metadata(path)
        .or_else(|_| std::fs::metadata(path))
        .with_context(|| "inspect the configured certificate bundle".to_owned())?;
    if !metadata.is_file() || metadata.len() == 0 {
        bail!("the certificate bundle must name one non-empty regular file");
    }
    Ok(())
}

/// Turns declared trusted keys into the policy the admission path uses.
///
/// Deliberately absent from [`configuration_generation`]: nothing about delegated context is a
/// published capability fact in `substrate-wire/0.7.0`, so rotating a key tells no client anything
/// and must not invalidate a capability snapshot or an admitted operation — the same reasoning that
/// keeps a secret slot's *file* out of the generation.
fn resolve_delegated_context(
    declared: &[DelegatedContextKey],
    required: bool,
) -> anyhow::Result<DelegatedContextPolicy> {
    let mut keys = Vec::with_capacity(declared.len());
    for key in declared {
        if key.kid.is_empty() || key.issuer.is_empty() {
            bail!("a delegated-context key needs a kid and an issuer");
        }
        let verifying_key = VerifyingKey::from_bytes(&key.public_key)
            .with_context(|| format!("delegated-context key {} is not an Ed25519 key", key.kid))?;
        keys.push(TrustedKey {
            kid: key.kid.clone(),
            issuer: key.issuer.clone(),
            verifying_key,
        });
    }
    DelegatedContextPolicy::new(keys, required).map_err(|error| anyhow!(error))
}

fn configuration_generation(config: &DaemonConfig) -> u64 {
    let mut material = Vec::new();
    for value in [
        config.deployment.as_bytes(),
        config.workspaces.as_os_str().as_encoded_bytes(),
        config.bubblewrap.as_os_str().as_encoded_bytes(),
    ] {
        material.extend_from_slice(&(value.len() as u64).to_be_bytes());
        material.extend_from_slice(value);
    }
    if let Some(root) = &config.cgroup_root {
        let value = root.as_os_str().as_encoded_bytes();
        material.extend_from_slice(&(value.len() as u64).to_be_bytes());
        material.extend_from_slice(value);
    } else {
        material.extend_from_slice(&0_u64.to_be_bytes());
    }
    material.extend_from_slice(&config.event_retention.to_be_bytes());
    // Slot **names** only. Which slots exist is configuration a client may notice change; what is
    // behind one is not, so a rotation must move nothing here (ADR 0012).
    let mut names: Vec<&str> = config
        .secret_slots
        .iter()
        .map(|slot| slot.name.as_str())
        .collect();
    names.sort_unstable();
    for name in names {
        material.extend_from_slice(&(name.len() as u64).to_be_bytes());
        material.extend_from_slice(name.as_bytes());
    }
    // Apertures whole — name *and* destination. Unlike a secret slot, what is behind an aperture is
    // exactly what a client is told (`exec.egress-apertures` publishes it), so changing it must
    // move the generation and invalidate every snapshot (design 02 V1 decision 5).
    let mut apertures: Vec<String> = config
        .egress_apertures
        .iter()
        .map(|aperture| {
            // The declaration as written, ceiling included: the fact publishes the ceiling, so a
            // ceiling that changed without moving the generation would leave a client holding a
            // snapshot that states a bound the daemon no longer enforces (ADR 0014).
            let ceiling = aperture
                .max_bytes
                .map(|max| format!("/max={max}"))
                .unwrap_or_default();
            format!(
                "{}={}:{}/tcp{ceiling}",
                aperture.name, aperture.host, aperture.port
            )
        })
        .collect();
    apertures.sort_unstable();
    for aperture in apertures {
        material.extend_from_slice(&(aperture.len() as u64).to_be_bytes());
        material.extend_from_slice(aperture.as_bytes());
    }
    // Writable roots whole, name and path: the fact publishes the names, and the path is what a
    // write lands in, so moving either must invalidate every snapshot. Nothing is added when none
    // is declared, so a daemon without one keeps the generation it had (ADR 0038).
    let mut writable_roots = config
        .writable_roots
        .iter()
        .map(|root| {
            let mut material = root.name.as_bytes().to_vec();
            material.push(b'=');
            material.extend_from_slice(root.path.as_os_str().as_encoded_bytes());
            material
        })
        .collect::<Vec<_>>();
    writable_roots.sort_unstable();
    for root in writable_roots {
        material.extend_from_slice(&(root.len() as u64).to_be_bytes());
        material.extend_from_slice(&root);
    }
    let mut git_sources = config
        .git_sources
        .iter()
        .map(|source| format!("{}={}", source.name, source.base_url))
        .collect::<Vec<_>>();
    git_sources.sort_unstable();
    for source in git_sources {
        material.extend_from_slice(&(source.len() as u64).to_be_bytes());
        material.extend_from_slice(source.as_bytes());
    }
    // Local endpoints whole: the fact publishes the name and the port, and the directory is what
    // a relay connects into (ADR 0054). Nothing is added when none is declared, so a daemon
    // without one keeps the generation it had.
    let mut local_endpoints = config
        .local_endpoints
        .iter()
        .map(|endpoint| {
            let mut material = format!("local:{}={}:", endpoint.name, endpoint.port).into_bytes();
            material.extend_from_slice(endpoint.directory.as_os_str().as_encoded_bytes());
            material
        })
        .collect::<Vec<_>>();
    local_endpoints.sort_unstable();
    for endpoint in local_endpoints {
        material.extend_from_slice(&(endpoint.len() as u64).to_be_bytes());
        material.extend_from_slice(&endpoint);
    }
    let digest = Sha256::digest(material);
    u64::from_be_bytes(
        digest[..8]
            .try_into()
            .expect("SHA-256 prefix is eight bytes"),
    )
    .max(1)
}

#[derive(Clone)]
struct TcpAuthState {
    bearer_sha256: [u8; 32],
}

#[allow(clippy::too_many_lines)] // Admission, instrumentation and the accept loop stay adjacent.
async fn serve_tcp(app: Arc<App>, config: &TcpDaemonConfig) -> anyhow::Result<()> {
    if !config.development_only {
        bail!("static-bearer TCP is available only in the explicit development profile");
    }
    if !config.private_overlay {
        bail!("hosted TCP requires an explicitly configured private overlay");
    }
    if !config.listen.ip().is_loopback() {
        bail!("tls.listener-config-invalid: development static-bearer TCP must bind loopback");
    }
    if !valid_path_prefix(&config.path_prefix) {
        bail!("hosted TCP path prefix must be absolute, lowercase, and have no trailing slash");
    }
    if !valid_identity_ref(&config.subject) || !valid_identity_ref(&config.actor) {
        bail!("hosted TCP subject and actor must be bounded stable references");
    }
    let auth = TcpAuthState {
        bearer_sha256: read_bearer_digest(&config.bearer_file)?,
    };
    let identity = Identity {
        subject: config.subject.clone(),
        actor: config.actor.clone(),
        principal: None,
    };
    let service = development_router(Arc::clone(&app))
        .layer(Extension(identity))
        .layer(middleware::from_fn_with_state(auth, require_tcp_bearer))
        .layer(middleware::from_fn_with_state(
            RequestMetrics::new(&app, Listener::TcpDevelopment),
            record_request,
        ));
    let service = if config.path_prefix == "/" {
        service
    } else {
        Router::new().nest(&config.path_prefix, service)
    };
    let listener = TcpListener::bind(config.listen)
        .await
        .context("bind authenticated TCP listener")?;
    info!(listen = %config.listen, "substrate development-only authenticated TCP ready");
    let policy = UnixTransportPolicy::production();
    let limits = TcpConnectionLimits::production();
    app.telemetry
        .register_listener(Listener::TcpDevelopment, limits.gauge());
    app.telemetry.start_accepting();
    let shutdown = shutdown_signal();
    tokio::pin!(shutdown);
    let mut connections = tokio::task::JoinSet::new();
    loop {
        tokio::select! {
            accepted = listener.accept() => {
                let (stream, address) = match accepted {
                    Ok(accepted) => accepted,
                    Err(error) => {
                        warn!(%error, "transient TCP accept failure");
                        tokio::time::sleep(policy.accept_retry_delay).await;
                        continue;
                    }
                };
                let Some(permit) = limits.acquire(address.ip()) else {
                    warn!(source = %address.ip(), "refused TCP peer at connection capacity");
                    continue;
                };
                let service = service.clone();
                connections.spawn(async move {
                    let io = TokioIo::new(stream);
                    let builder = http1_builder(policy);
                    let connection = builder
                        .serve_connection(
                            io,
                            TowerToHyperService::new(admitted_service(&permit, service)),
                        )
                        .with_upgrades();
                    match enforce_connection_lifetime(
                        permit,
                        policy.connection_lifetime,
                        connection,
                    )
                    .await
                    {
                        Ok(Ok(())) => {}
                        Ok(Err(error)) => warn!(%error, "TCP HTTP connection failed"),
                        Err(_) => warn!(source = %address.ip(), "TCP connection lifetime expired"),
                    }
                });
            }
            joined = connections.join_next(), if !connections.is_empty() => {
                if let Some(Err(error)) = joined {
                    warn!(%error, "TCP connection task failed");
                }
            }
            signal = &mut shutdown => {
                // Readiness turns before any listener closes (ADR 0045 decision 6).
                app.telemetry.stop_accepting();
                signal?;
                break;
            }
        }
    }
    drop(listener);
    drain_tcp_connections(&mut connections).await;
    app.driver
        .shutdown()
        .await
        .map_err(|error| anyhow!("driver shutdown refused: {}: {}", error.code, error.message))?;
    Ok(())
}

/// Serve the production transport while application identity remains fail-closed.
///
/// ADR 0024 deliberately does not turn a transport certificate into a caller identity. The next
/// Remote Foundation story replaces this pre-admission refusal with the hosted trust-envelope
/// verifier; until then no application handler can observe a fabricated remote subject.
async fn serve_tls(
    app: Arc<App>,
    config: &TlsDaemonConfig,
    mut identity: Arc<rustls::ServerConfig>,
    hosted_admission: HostedAdmission,
) -> anyhow::Result<()> {
    if config.listen.port() == 0 {
        bail!("tls.listener-config-invalid: production TLS requires a nonzero listen port");
    }
    let mut reload = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::hangup())
        .context("tls.listener-config-invalid: install SIGHUP reload signal")?;
    let hosted_admission = Arc::new(hosted_admission.with_telemetry(Arc::clone(&app.telemetry)));
    let listener = TcpListener::bind(config.listen)
        .await
        .context("tls.listener-config-invalid: bind production TLS listener")?;
    info!(listen = %config.listen, "substrate production HTTPS/WSS transport ready");
    let policy = UnixTransportPolicy::production();
    let limits = TcpConnectionLimits::production();
    app.telemetry
        .register_listener(Listener::Tls, limits.gauge());
    app.telemetry.start_accepting();
    let shutdown = shutdown_signal();
    tokio::pin!(shutdown);
    let mut connections = tokio::task::JoinSet::new();
    loop {
        tokio::select! {
            accepted = listener.accept() => {
                let Ok((stream, address)) = accepted else {
                    warn!("transient production TLS accept failure");
                    tokio::time::sleep(policy.accept_retry_delay).await;
                    continue;
                };
                let Some(permit) = limits.acquire(address.ip()) else {
                    warn!(source = %address.ip(), "refused TLS peer at connection capacity");
                    continue;
                };
                let acceptor = TlsAcceptor::from(Arc::clone(&identity));
                connections.spawn(serve_tls_connection(
                    stream,
                    address,
                    permit,
                    acceptor,
                    Arc::clone(&app),
                    Arc::clone(&hosted_admission),
                    policy,
                ));
            }
            joined = connections.join_next(), if !connections.is_empty() => {
                if let Some(Err(error)) = joined {
                    warn!(%error, "TLS connection task failed");
                }
            }
            signal = reload.recv() => {
                if signal.is_none() {
                    bail!("tls.listener-config-invalid: SIGHUP reload signal stream ended");
                }
                match load_server_config(config) {
                    Ok(replacement) => {
                        identity = replacement;
                        info!(code = "tls.identity-reloaded", "production TLS identity reloaded");
                    }
                    Err(_) => {
                        warn!(
                            code = "tls.reload-invalid",
                            certificate_chain = %config.certificate_chain.display(),
                            private_key = %config.private_key.display(),
                            "production TLS identity reload refused"
                        );
                    }
                }
            }
            signal = &mut shutdown => {
                // Readiness turns before any listener closes (ADR 0045 decision 6).
                app.telemetry.stop_accepting();
                signal?;
                break;
            }
        }
    }
    drop(listener);
    drain_tcp_connections(&mut connections).await;
    app.driver
        .shutdown()
        .await
        .map_err(|error| anyhow!("driver shutdown refused: {}: {}", error.code, error.message))?;
    Ok(())
}

async fn serve_tls_connection(
    stream: tokio::net::TcpStream,
    address: SocketAddr,
    permit: TransportPermit,
    acceptor: TlsAcceptor,
    app: Arc<App>,
    hosted_admission: Arc<HostedAdmission>,
    policy: UnixTransportPolicy,
) {
    let handshake = tokio::time::timeout(policy.header_read_timeout, acceptor.accept(stream)).await;
    let tls = match handshake {
        Ok(Ok(tls)) => tls,
        Ok(Err(_)) => {
            warn!(source = %address.ip(), "TLS handshake refused");
            return;
        }
        Err(_) => {
            warn!(source = %address.ip(), "TLS handshake timed out");
            return;
        }
    };
    let mut exporter = [0_u8; 32];
    if tls
        .get_ref()
        .1
        .export_keying_material(
            &mut exporter,
            substrate_wire::SESSION_AUTHORITY_EXPORTER_LABEL,
            None,
        )
        .is_err()
    {
        warn!(source = %address.ip(), "TLS session exporter unavailable");
        return;
    }
    let request_metrics = RequestMetrics::new(&app, Listener::Tls);
    let service = hosted_router(app, exporter)
        .layer(middleware::from_fn_with_state(
            hosted_admission,
            require_hosted_authority,
        ))
        .layer(middleware::from_fn_with_state(
            request_metrics,
            record_request,
        ));
    let io = TokioIo::new(tls);
    let builder = http1_builder(policy);
    let connection = builder
        .serve_connection(
            io,
            TowerToHyperService::new(admitted_service(&permit, service)),
        )
        .with_upgrades();
    match enforce_connection_lifetime(permit, policy.connection_lifetime, connection).await {
        Ok(Ok(())) => {}
        Ok(Err(_)) => warn!(source = %address.ip(), "TLS HTTP connection failed"),
        Err(_) => warn!(source = %address.ip(), "TLS connection lifetime expired"),
    }
}

async fn drain_tcp_connections(connections: &mut tokio::task::JoinSet<()>) {
    let drained = tokio::time::timeout(std::time::Duration::from_secs(5), async {
        while let Some(result) = connections.join_next().await {
            if let Err(error) = result {
                warn!(%error, "TCP connection task failed while draining");
            }
        }
    })
    .await;
    if drained.is_err() {
        connections.abort_all();
    }
    while let Some(result) = connections.join_next().await {
        if let Err(error) = result
            && !error.is_cancelled()
        {
            warn!(%error, "TCP connection task failed while stopping");
        }
    }
}

async fn shutdown_signal() -> anyhow::Result<()> {
    let interrupt = async {
        tokio::signal::ctrl_c()
            .await
            .context("install Ctrl-C shutdown signal")
    };
    #[cfg(unix)]
    let terminate = async {
        let mut signal = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())
            .context("install SIGTERM shutdown signal")?;
        signal.recv().await;
        Ok(())
    };
    #[cfg(not(unix))]
    let terminate = std::future::pending::<anyhow::Result<()>>();
    tokio::select! {
        result = interrupt => result,
        result = terminate => result,
    }
}

async fn require_tcp_bearer(
    State(auth): State<TcpAuthState>,
    request: Request,
    next: Next,
) -> Response {
    let presented = request
        .headers()
        .get(header::AUTHORIZATION)
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.strip_prefix("Bearer "));
    let admitted = presented.is_some_and(|value| {
        let digest = Sha256::digest(value.as_bytes());
        bool::from(auth.bearer_sha256.ct_eq(digest.as_ref()))
    });
    if admitted {
        next.run(request).await
    } else {
        (StatusCode::UNAUTHORIZED, "substrate bearer required\n").into_response()
    }
}

#[allow(clippy::verbose_bit_mask)] // Permission masks are clearer here than bit-position arithmetic.
fn read_bearer_digest(path: &Path) -> anyhow::Result<[u8; 32]> {
    let mut file = std::fs::File::open(path).context("open TCP bearer file")?;
    let metadata = file.metadata().context("inspect TCP bearer file")?;
    let mode = metadata.mode();
    let effective_user = nix::unistd::geteuid().as_raw();
    let effective_group = nix::unistd::getegid().as_raw();
    let current_user_private =
        metadata.uid() == effective_user && mode & 0o400 != 0 && mode & 0o077 == 0;
    let root_projected_group = metadata.uid() == 0
        && metadata.gid() == effective_group
        && mode & 0o040 != 0
        && mode & 0o037 == 0;
    if !metadata.is_file()
        || metadata.len() > 512
        || !(current_user_private || root_projected_group)
    {
        bail!("TCP bearer file must be one bounded regular file with private workload ownership");
    }
    let mut bearer = Zeroizing::new(String::new());
    (&mut file)
        .take(513)
        .read_to_string(&mut bearer)
        .context("read TCP bearer file")?;
    if bearer.len() > 512 {
        bail!("TCP bearer file exceeds its admitted bound");
    }
    let bearer = bearer.trim();
    let valid = bearer
        .strip_prefix("dl_substrate_v1_")
        .is_some_and(|token| {
            token.len() == 43
                && token
                    .bytes()
                    .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_'))
        });
    if !valid {
        bail!("TCP bearer file has an invalid credential shape");
    }
    Ok(Sha256::digest(bearer.as_bytes()).into())
}

fn valid_identity_ref(value: &str) -> bool {
    !value.is_empty() && value.len() <= 256 && value.bytes().all(|byte| byte.is_ascii_graphic())
}

fn valid_path_prefix(value: &str) -> bool {
    value == "/"
        || (value.starts_with('/')
            && !value.ends_with('/')
            && value.len() <= 128
            && value.split('/').skip(1).all(|segment| {
                !segment.is_empty()
                    && segment.bytes().all(|byte| {
                        byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'-'
                    })
            }))
}

fn prepare_private_state_path(state: &Path) -> anyhow::Result<()> {
    let parent = state
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .context("durable state path requires a parent directory")?;
    if !parent.exists() {
        std::fs::create_dir_all(parent).context("create state directory")?;
        std::fs::set_permissions(parent, std::fs::Permissions::from_mode(0o700))
            .context("restrict state directory")?;
    }
    let parent_metadata = std::fs::symlink_metadata(parent).context("inspect state directory")?;
    let current_uid = nix::unistd::Uid::current().as_raw();
    if !parent_metadata.is_dir()
        || parent_metadata.uid() != current_uid
        || !owner_only(parent_metadata.permissions().mode())
    {
        bail!("state directory must be owner-controlled with mode 0700 or stricter");
    }
    match std::fs::symlink_metadata(state) {
        Ok(metadata)
            if metadata.is_file()
                && metadata.uid() == current_uid
                && owner_only(metadata.permissions().mode()) => {}
        Ok(_) => bail!("state database must be an owner-only regular file, never a symlink"),
        Err(error) if error.kind() == io::ErrorKind::NotFound => {}
        Err(error) => return Err(error).context("inspect durable state database"),
    }
    Ok(())
}

fn owner_only(mode: u32) -> bool {
    mode.trailing_zeros() >= 6
}

/// Where this daemon's egress-aperture run state lives: beside its durable state database, in
/// the owner-private state directory, keyed by the same state identity the instance lock holds.
/// Never in the workspace root, which may hold an embedder's own checkouts.
fn aperture_state_root(state: &Path) -> PathBuf {
    state.with_extension("apertures")
}

/// The owner-private directory holding one bounded log per host process (ADR 0036 S7): beside the
/// durable state, never in a caller's working directory and never in a temporary directory.
fn process_state_root(state: &Path) -> PathBuf {
    state.with_extension("processes")
}

fn lock_state_identity(state: &Path) -> anyhow::Result<InstanceLock> {
    let path = state.with_extension("instance.lock");
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).context("create lock directory")?;
    }
    let file = std::fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .read(true)
        .write(true)
        .open(&path)
        .context("open instance lock")?;
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600))
        .context("restrict instance lock")?;
    let file = nix::fcntl::Flock::lock(file, nix::fcntl::FlockArg::LockExclusiveNonblock)
        .map_err(|(_, error)| error)
        .context("another substrate daemon owns this durable state identity")?;
    Ok(InstanceLock { path, _file: file })
}

fn prepare_socket(path: &Path) -> anyhow::Result<()> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).context("create socket directory")?;
    }
    match std::fs::symlink_metadata(path) {
        Ok(metadata) if metadata.file_type().is_socket() => {
            std::fs::remove_file(path).context("remove stale unix socket")?;
        }
        Ok(_) => bail!("socket path exists and is not a unix socket"),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Err(error) => return Err(error).context("inspect socket path"),
    }
    Ok(())
}

/// The bytes of `sun_path`, the terminating NUL included.
const SUN_PATH_BYTES: usize = if cfg!(any(
    target_os = "macos",
    target_os = "ios",
    target_os = "freebsd",
    target_os = "openbsd",
    target_os = "netbsd",
    target_os = "dragonfly"
)) {
    104
} else {
    108
};

/// Staging names this process has given API sockets, so two binds in one process never share one.
static API_SOCKET_STAGINGS: AtomicU64 = AtomicU64::new(0);

/// Binds the API socket so that its path, once it exists, names a socket that listens and is
/// mode `0600`.
///
/// `bind(2)` creates a path before `listen(2)` makes the socket accept, and a client that connects
/// in between is refused. So the socket is bound, listening and restricted at a staging name in
/// the same directory, then renamed onto `path`: a client finds no path, or one that accepts.
/// The staging name is bound by its own path where that fits `sun_path`; otherwise, on Linux,
/// through `/proc/self/fd/<fd>/<name>`, where `<fd>` holds the directory open.
fn bind_api_socket(path: &Path) -> anyhow::Result<std::os::unix::net::UnixListener> {
    let directory = match path.parent() {
        Some(parent) if !parent.as_os_str().is_empty() => parent,
        _ => Path::new("."),
    };
    let name = format!(
        ".substrate-bind-{}-{}",
        std::process::id(),
        API_SOCKET_STAGINGS.fetch_add(1, Ordering::Relaxed)
    );
    let staging = directory.join(&name);
    match std::fs::symlink_metadata(&staging) {
        Ok(metadata) if metadata.file_type().is_socket() => {
            std::fs::remove_file(&staging).context("remove stale staging socket")?;
        }
        Ok(_) => bail!("socket staging path exists and is not a unix socket"),
        Err(error) if error.kind() == io::ErrorKind::NotFound => {}
        Err(error) => return Err(error).context("inspect socket staging path"),
    }
    let listener = bind_staging(directory, &staging, &name).context("bind unix socket")?;
    let placed = std::fs::set_permissions(&staging, std::fs::Permissions::from_mode(0o600))
        .context("restrict unix socket")
        .and_then(|()| std::fs::rename(&staging, path).context("place unix socket"));
    if let Err(error) = placed {
        let _ = std::fs::remove_file(&staging);
        return Err(error);
    }
    listener
        .set_nonblocking(true)
        .context("unix socket nonblocking")?;
    Ok(listener)
}

/// Binds the staging entry `name` of `directory`, whose path is `staging`.
fn bind_staging(
    directory: &Path,
    staging: &Path,
    name: &str,
) -> io::Result<std::os::unix::net::UnixListener> {
    if staging.as_os_str().len() < SUN_PATH_BYTES {
        return std::os::unix::net::UnixListener::bind(staging);
    }
    bind_staging_beneath(directory, name)
}

#[cfg(target_os = "linux")]
fn bind_staging_beneath(
    directory: &Path,
    name: &str,
) -> io::Result<std::os::unix::net::UnixListener> {
    use std::os::fd::AsRawFd as _;

    let held = std::fs::File::open(directory)?;
    std::os::unix::net::UnixListener::bind(format!("/proc/self/fd/{}/{name}", held.as_raw_fd()))
}

#[cfg(not(target_os = "linux"))]
fn bind_staging_beneath(
    directory: &Path,
    name: &str,
) -> io::Result<std::os::unix::net::UnixListener> {
    Err(io::Error::new(
        io::ErrorKind::InvalidInput,
        format!(
            "the staging socket {name} beneath {} exceeds the {SUN_PATH_BYTES}-byte limit",
            directory.display()
        ),
    ))
}

/// Connections the operational listener serves at once; a ninth is closed unanswered.
const OPS_MAX_CONNECTIONS: usize = 8;
/// Of those, the connections one source address may hold; a fifth from it is closed unanswered.
const OPS_MAX_CONNECTIONS_PER_SOURCE: usize = 4;
/// How long a connection to the operational listener has to send its request head.
const OPS_HEADER_DEADLINE: std::time::Duration = std::time::Duration::from_secs(2);
/// How long one operational connection may live, its one exchange included.
const OPS_CONNECTION_LIFETIME: std::time::Duration = std::time::Duration::from_secs(10);
/// The request head the operational listener buffers: twice hyper's 8 KiB floor.
const OPS_MAX_BUFFER_BYTES: usize = 16 * 1024;
const OPS_MAX_HEADERS: usize = 32;

/// Every rule the operational listener's declaration must satisfy before the daemon serves.
///
/// # Errors
///
/// `ops.listener-config-invalid` for a zero port, an address a control listener also binds, or a
/// required fact that is not a capability fact name.
fn check_ops_listener(config: &DaemonConfig) -> anyhow::Result<()> {
    let Some(ops) = config.ops.as_ref() else {
        return Ok(());
    };
    if ops.listen.port() == 0 {
        bail!("ops.listener-config-invalid: the operational listener requires a nonzero port");
    }
    let shares_control = config
        .tcp
        .iter()
        .map(|tcp| tcp.listen)
        .chain(config.tls.iter().map(|tls| tls.listen))
        .any(|control| {
            // `[::ffff:a.b.c.d]` is `a.b.c.d` in its IPv4-mapped spelling: compare canonically.
            let (control_ip, ops_ip) =
                (control.ip().to_canonical(), ops.listen.ip().to_canonical());
            control.port() == ops.listen.port()
                && (control_ip == ops_ip || control_ip.is_unspecified() || ops_ip.is_unspecified())
        });
    if shares_control {
        bail!(
            "ops.listener-config-invalid: the operational listener must not share a control listener's address"
        );
    }
    if let Some(unknown) = ops
        .require_facts
        .iter()
        .find(|fact| !is_capability_fact_name(fact))
    {
        bail!(
            "ops.listener-config-invalid: --ops-require-fact {unknown:?} is not a capability fact name"
        );
    }
    Ok(())
}

/// The running operational listener; dropping it stops the listener and every connection on it.
struct OpsListener(tokio::task::JoinHandle<()>);

impl Drop for OpsListener {
    fn drop(&mut self) {
        self.0.abort();
    }
}

/// Binds and starts the operational listener when one is declared. It is bound before any
/// control listener, so the readiness a probe reads is `503` until a control listener is bound.
///
/// Readiness reads one startup snapshot (ADR 0045 D5 A). Without `opening_settled` the driver's
/// open has already finished, so the snapshot is taken now; with it, the snapshot is taken once
/// it resolves, and the `driver` check fails until then.
async fn start_ops_listener(
    app: &Arc<App>,
    maintenance: &MaintenanceTasks,
    config: Option<&OpsListenerConfig>,
    opening_settled: Option<impl Future<Output = ()> + Send + 'static>,
) -> anyhow::Result<Option<OpsListener>> {
    let Some(config) = config else {
        return Ok(None);
    };
    let listener = TcpListener::bind(config.listen)
        .await
        .map_err(|_| anyhow!("ops.listener-config-invalid: bind the operational listener"))?;
    let startup = StartupFacts::default();
    if opening_settled.is_none() {
        startup.take(&app.driver.machine().facts);
    }
    let operations = Operations::new(
        Arc::clone(app),
        maintenance.handles(),
        config.require_facts.clone(),
        startup.clone(),
        substrate_host::output_stall_terminations,
    );
    info!(listen = %config.listen, "substrate operational listener ready");
    let driver = Arc::clone(&app.driver);
    let snapshot = async move {
        if let Some(settled) = opening_settled {
            settled.await;
            startup.take(&driver.machine().facts);
        }
    };
    Ok(Some(OpsListener(tokio::spawn(async move {
        tokio::join!(serve_ops(listener, operations), snapshot);
    }))))
}

/// One exchange per connection, no keep-alive, no upgrade, no body read, no credential read.
async fn serve_ops(listener: TcpListener, operations: Arc<Operations>) {
    let slots = TcpConnectionLimits::operational();
    let mut connections = tokio::task::JoinSet::new();
    loop {
        tokio::select! {
            accepted = listener.accept() => {
                let Ok((stream, peer)) = accepted else {
                    tokio::time::sleep(std::time::Duration::from_millis(25)).await;
                    continue;
                };
                let Some(slot) = slots.acquire(peer.ip().to_canonical()) else {
                    continue;
                };
                let operations = Arc::clone(&operations);
                connections.spawn(async move {
                    let _slot = slot;
                    let service = hyper::service::service_fn(
                        move |request: hyper::Request<hyper::body::Incoming>| {
                            let (parts, _body) = request.into_parts();
                            let answer = operations.answer(&hyper::Request::from_parts(parts, ()));
                            std::future::ready(Ok::<_, std::convert::Infallible>(answer))
                        },
                    );
                    let mut builder = http1::Builder::new();
                    builder
                        .timer(TokioTimer::new())
                        .header_read_timeout(OPS_HEADER_DEADLINE)
                        .keep_alive(false)
                        .max_buf_size(OPS_MAX_BUFFER_BYTES)
                        .max_headers(OPS_MAX_HEADERS);
                    let connection = builder.serve_connection(TokioIo::new(stream), service);
                    let _ = tokio::time::timeout(OPS_CONNECTION_LIFETIME, connection).await;
                });
            }
            Some(_) = connections.join_next(), if !connections.is_empty() => {}
        }
    }
}

/// The daemon's maintenance tasks: the lease sweeper, the containment step and the workload
/// expiry step.
///
/// They are separate tasks so a driver that hangs on a containment kill stalls no other
/// maintenance duty, and they have one owner so every shutdown path that stops one stops the
/// others. Each of the three listener exits calls [`MaintenanceTasks::abort`]; dropping the value
/// aborts them on any other exit, an early `?` included. An attempt in flight when the daemon
/// stops is cancelled with its task, and `reconcile_after_restart` answers for its exec on the next
/// start, as it does for any exec live across a restart.
///
/// The expiry step runs each lease expiry's driver stop the sweeper queued as a task of its own
/// set, so a stop that waits its spec's grace holds up neither the sweeper nor another stop; the
/// set is dropped, and every stop in it aborted, with the step. A stop cut off so leaves its
/// workload `stopping`, which a later round ends as the lease's.
struct MaintenanceTasks {
    lease_sweeper: tokio::task::JoinHandle<()>,
    containment: tokio::task::JoinHandle<()>,
    workload_expiries: tokio::task::JoinHandle<()>,
}

impl MaintenanceTasks {
    fn start(app: &Arc<App>) -> Self {
        let sweeper_app = Arc::clone(app);
        let lease_sweeper = tokio::spawn(async move {
            let mut interval = tokio::time::interval(std::time::Duration::from_millis(250));
            loop {
                tokio::select! {
                    _ = interval.tick() => {}
                    () = sweeper_app.maintenance_notified() => {}
                }
                let started = std::time::Instant::now();
                sweeper_app.sweep_expired().await;
                sweeper_app
                    .telemetry
                    .maintenance_round(MaintenanceTask::LeaseSweep, started.elapsed());
            }
        });
        let containment_app = Arc::clone(app);
        let containment = tokio::spawn(async move {
            let mut interval = tokio::time::interval(std::time::Duration::from_millis(250));
            // A round held up by a kill the driver does not answer is followed by one tick, not
            // by a burst of the ticks it missed.
            interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
            loop {
                tokio::select! {
                    _ = interval.tick() => {}
                    () = containment_app.containment_notified() => {}
                }
                let started = std::time::Instant::now();
                containment_app.contain_pending().await;
                containment_app
                    .telemetry
                    .maintenance_round(MaintenanceTask::Containment, started.elapsed());
            }
        });
        let expiry_app = Arc::clone(app);
        let workload_expiries = tokio::spawn(async move {
            let mut stops = tokio::task::JoinSet::new();
            loop {
                tokio::select! {
                    queued = expiry_app.next_workload_expiries() => {
                        for stop in queued {
                            stops.spawn(stop);
                        }
                    }
                    Some(_) = stops.join_next(), if !stops.is_empty() => {}
                }
            }
        });
        Self {
            lease_sweeper,
            containment,
            workload_expiries,
        }
    }

    fn abort(&self) {
        self.lease_sweeper.abort();
        self.containment.abort();
        self.workload_expiries.abort();
    }

    /// What liveness watches: whether any task has ended.
    fn handles(&self) -> Vec<tokio::task::AbortHandle> {
        vec![
            self.lease_sweeper.abort_handle(),
            self.containment.abort_handle(),
            self.workload_expiries.abort_handle(),
        ]
    }
}

impl Drop for MaintenanceTasks {
    fn drop(&mut self) {
        self.abort();
    }
}

#[cfg(test)]
mod tests {
    /// A daemon serves only a driver snapshot that states the reserve its ledger decides every
    /// start against (ADR 0053 decision 4, amendment of 2026-11-24): over the host driver's probe,
    /// which states the wire constant, an application is constructed with a ledger as shipped,
    /// and is not with a ledger one byte under or one byte over it. Each refusal names both
    /// figures, as `serve` reports it.
    #[test]
    fn a_daemon_serves_only_a_snapshot_that_states_its_ledger_reserve() {
        let directory = tempfile::tempdir().expect("temporary directory");
        let driver: std::sync::Arc<dyn substrate_host::Driver> = super::HostDriver::open(
            super::HostConfig::minimum(directory.path().join("workspaces")),
        )
        .expect("host driver");
        let shipped = substrate_wire::OPERATION_RESULT_MAX_JSON_BYTES;
        let headroom = substrate_store::StoreConfig::default().operation_terminal_headroom_bytes;
        for (index, reserved) in [shipped, shipped - 1, shipped + 1].into_iter().enumerate() {
            let store = std::sync::Arc::new(
                super::Store::open_with_config(
                    directory.path().join(format!("state-{index}.db")),
                    substrate_store::StoreConfig {
                        operation_terminal_headroom_bytes: headroom + reserved - shipped,
                        ..substrate_store::StoreConfig::default()
                    },
                )
                .expect("state store"),
            );
            assert_eq!(store.success_result_json_bytes(), reserved);
            let built = super::App::new(store, std::sync::Arc::clone(&driver), "dep_runtime");
            if reserved == shipped {
                built.expect("the shipped driver and ledger state one figure");
                continue;
            }
            let Err(refused) = built else {
                panic!(
                    "a ledger reserving {reserved} under a snapshot stating {shipped} is refused"
                );
            };
            assert_eq!(
                refused,
                crate::ResultBoundMismatch {
                    published: shipped,
                    reserved
                }
            );
            let reported = anyhow::Error::from(refused).to_string();
            assert!(
                reported.contains(&format!(
                    "operation.result-max-json-bytes {shipped}, and the ledger reserves {reserved}"
                )),
                "{reported}"
            );
        }
    }

    /// Design 37 § 7: a helper the host driver's open refuses stops the daemon before it
    /// listens, with the driver's own error. A relative path is refused on every host,
    /// `config.exec-gate-invalid`, before the open reads the file.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_helper_the_open_refuses_stops_the_daemon_before_it_listens() {
        let directory = tempfile::tempdir().expect("temporary directory");
        let socket = directory.path().join("other/substrate.sock");
        std::fs::create_dir_all(directory.path().join("other")).expect("socket directory");
        // `state` is left for `serve` to create owner-private, as it requires.
        let mut config = super::DaemonConfig::minimum(
            &socket,
            directory.path().join("state/state.db"),
            directory.path().join("workspaces"),
            "dep_exec_gate",
            vec![nix::unistd::Uid::effective().as_raw()],
        );
        config.exec_gate = Some(std::path::PathBuf::from("substrate-exec-gate"));
        // A daemon that opened anyway would serve until a signal: bounded, it fails instead.
        let refused =
            tokio::time::timeout(std::time::Duration::from_secs(10), super::serve(config))
                .await
                .expect("the daemon stops at the open instead of serving")
                .expect_err("the open refuses a relative helper");
        let reported = format!("{refused:#}");
        assert!(reported.contains("config.exec-gate-invalid"), "{reported}");
        assert!(!socket.exists(), "no socket is bound: {reported}");
    }

    fn aperture(name: &str, port: u16) -> EgressAperture {
        EgressAperture {
            name: name.to_owned(),
            host: "127.0.0.1".to_owned(),
            port,
            max_bytes: None,
        }
    }

    #[test]
    fn a_deployment_declares_up_to_twelve_egress_apertures_and_no_more() {
        let twelve: Vec<EgressAperture> = (0..12u16)
            .map(|n| aperture(&format!("a{n}"), 9000 + n))
            .collect();
        assert_eq!(
            super::resolve_egress_apertures(&twelve)
                .expect("twelve are declared")
                .len(),
            12
        );
        let thirteen: Vec<EgressAperture> = (0..13u16)
            .map(|n| aperture(&format!("a{n}"), 9000 + n))
            .collect();
        let refused = super::resolve_egress_apertures(&thirteen).expect_err("thirteen are refused");
        assert!(
            refused
                .to_string()
                .contains("at most 12 egress apertures may be declared"),
            "{refused}"
        );
    }

    /// A private directory this user owns, as a local endpoint's declaration names it.
    fn local_endpoint(
        name: &str,
        directory: &std::path::Path,
        mode: u32,
    ) -> super::LocalEndpointConfig {
        use std::os::unix::fs::PermissionsExt as _;
        std::fs::create_dir_all(directory).expect("directory");
        std::fs::set_permissions(directory, std::fs::Permissions::from_mode(mode)).expect("mode");
        super::LocalEndpointConfig {
            name: name.to_owned(),
            port: 7000,
            directory: directory.to_path_buf(),
        }
    }

    /// ADR 0054 decisions 1 and 2 at startup: a local endpoint shares the apertures' name space
    /// and their deployment bound of twelve, and its directory is opened only when this user owns
    /// it and neither its group nor others may write it. Every refusal is
    /// `config.local-endpoint-invalid`, names the endpoint and never the path.
    #[test]
    fn local_endpoints_share_the_aperture_names_and_bound_and_open_only_a_private_directory() {
        let scratch = tempfile::tempdir().expect("scratch");
        let private = local_endpoint("agent", &scratch.path().join("private"), 0o700);
        let opened =
            super::open_local_endpoints(std::slice::from_ref(&private), &[aperture("model", 9)])
                .expect("a private directory is declared");
        assert_eq!(opened.len(), 1);
        assert_eq!(opened[0].name, "agent");

        let shared = local_endpoint("audit", &scratch.path().join("shared"), 0o770);
        let mut refusals = vec![
            super::open_local_endpoints(std::slice::from_ref(&private), &[aperture("agent", 9)])
                .expect_err("a name declared by both kinds"),
            super::open_local_endpoints(&[private.clone(), private.clone()], &[])
                .expect_err("a name declared twice"),
            super::open_local_endpoints(std::slice::from_ref(&shared), &[])
                .expect_err("a shared directory"),
        ];
        let twelve: Vec<super::EgressAperture> = (0..12u16)
            .map(|n| aperture(&format!("a{n}"), 9000 + n))
            .collect();
        refusals.push(
            super::open_local_endpoints(std::slice::from_ref(&private), &twelve)
                .expect_err("thirteen of both kinds"),
        );
        for refusal in refusals {
            let reported = refusal.to_string();
            assert!(
                reported.starts_with("config.local-endpoint-invalid: "),
                "{reported}"
            );
            assert!(
                !reported.contains(&scratch.path().display().to_string()),
                "{reported}"
            );
        }
        let eleven = &twelve[..11];
        assert!(super::open_local_endpoints(std::slice::from_ref(&private), eleven).is_ok());
    }

    /// ADR 0054 decision 2: the directory is a private host path, so a writable root that
    /// contains it or lies under it is refused, and the configuration generation moves with a
    /// local endpoint's declaration and not without one.
    #[test]
    fn a_local_endpoint_directory_is_kept_from_writable_roots_and_moves_the_generation() {
        let scratch = tempfile::tempdir().expect("scratch");
        let directory = scratch.path().join("endpoints").join("agent");
        let endpoint = local_endpoint("agent", &directory, 0o700);
        let beneath = directory.join("inner");
        std::fs::create_dir(&beneath).expect("beneath");
        let root = |name: &str, path: &std::path::Path| super::WritableRootConfig {
            name: name.to_owned(),
            path: path.to_path_buf(),
        };
        let mut config = super::DaemonConfig::minimum(
            scratch.path().join("api.sock"),
            scratch.path().join("state/state.db"),
            scratch.path().join("workspaces"),
            "dep_local",
            vec![0],
        );
        let without = super::configuration_generation(&config);
        config.local_endpoints = vec![endpoint.clone()];
        assert_ne!(super::configuration_generation(&config), without);
        let mut moved = endpoint.clone();
        moved.port = 7001;
        let with = super::configuration_generation(&config);
        config.local_endpoints = vec![moved];
        assert_ne!(super::configuration_generation(&config), with);
        config.local_endpoints = vec![endpoint.clone()];

        let refused = super::check_writable_roots_outside_local_endpoints(
            &[root("inner", &beneath)],
            std::slice::from_ref(&endpoint),
        )
        .expect_err("a writable root under the directory");
        assert!(
            refused
                .to_string()
                .starts_with("config.writable-root-invalid: "),
            "{refused}"
        );
        let refused = super::check_writable_roots_clear_of(
            &[root("outer", &scratch.path().join("endpoints"))],
            &super::protected_host_paths(&config),
        )
        .expect_err("a writable root containing the directory");
        assert!(refused.to_string().contains("local endpoint"), "{refused}");
        assert!(
            super::check_writable_roots_outside_local_endpoints(
                &[root("apart", &scratch.path().join("workspaces"))],
                std::slice::from_ref(&endpoint),
            )
            .is_ok()
        );
        assert!(
            super::PrivateHostPaths::of(&config)
                .expect("private paths")
                .resolve()
                .meets_a_root([beneath.to_str().expect("utf-8")])
        );
    }

    /// ADR 0053 decision 7: what an aperture's declaration puts in the applied record is within
    /// its wire bound where the aperture is declared. The widest name admitted is
    /// `MAX_APERTURE_NAME_CHARS` and one more is refused; the destination is the pinned IPv4
    /// socket address, at most `MAX_APERTURE_LISTEN_CHARS` (21) characters for the widest one,
    /// within `MAX_APERTURE_DESTINATION_CHARS`. The listen address is a `SocketAddrV4` of the
    /// same width.
    #[test]
    fn a_declared_aperture_puts_no_member_over_its_wire_bound_in_the_applied_record() {
        let widest_name = format!(
            "a{}",
            "b".repeat(substrate_wire::MAX_APERTURE_NAME_CHARS - 1)
        );
        let mut widest = aperture(&widest_name, u16::MAX);
        widest.host = "255.255.255.255".to_owned();
        let resolved = super::resolve_egress_apertures(&[widest]).expect("declared");
        assert_eq!(
            resolved[0].name.chars().count(),
            substrate_wire::MAX_APERTURE_NAME_CHARS
        );
        let destination = resolved[0].pinned.to_string();
        assert_eq!(destination, "255.255.255.255:65535");
        assert_eq!(destination.len(), substrate_wire::MAX_APERTURE_LISTEN_CHARS);
        assert!(destination.len() <= substrate_wire::MAX_APERTURE_DESTINATION_CHARS);
        let listen = std::net::SocketAddrV4::new(std::net::Ipv4Addr::BROADCAST, u16::MAX);
        assert_eq!(
            listen.to_string().len(),
            substrate_wire::MAX_APERTURE_LISTEN_CHARS
        );
        let over = format!("{widest_name}c");
        assert!(super::resolve_egress_apertures(&[aperture(&over, 9000)]).is_err());
    }

    /// ADR 0053 decision 7: the identity a lease records is held at admission. A Unix peer's
    /// actor and principal are made of a `u32` each; a development TCP listener's configured
    /// actor is admitted at `MAX_LEASE_ACTOR_CHARS` and refused one character over it, so the
    /// daemon does not start with it.
    #[test]
    fn every_admitted_identity_is_within_the_lease_identity_bounds() {
        let widest = super::PeerIdentity {
            uid: u32::MAX,
            pid: Some(u32::MAX),
        }
        .identity();
        assert_eq!(widest.actor, "unix-peer:4294967295");
        assert!(widest.actor.chars().count() <= substrate_wire::MAX_LEASE_ACTOR_CHARS);
        let principal = widest.principal.expect("a peer with a pid names it");
        assert_eq!(principal, "pid:4294967295");
        assert!(principal.chars().count() <= substrate_wire::MAX_LEASE_PRINCIPAL_CHARS);
        assert!(super::valid_identity_ref(
            &"a".repeat(substrate_wire::MAX_LEASE_ACTOR_CHARS)
        ));
        assert!(!super::valid_identity_ref(
            &"a".repeat(substrate_wire::MAX_LEASE_ACTOR_CHARS + 1)
        ));
    }
    use std::collections::VecDeque;
    use std::convert::Infallible;

    use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};

    use super::*;

    fn idle_maintenance_tasks() -> MaintenanceTasks {
        MaintenanceTasks {
            lease_sweeper: tokio::spawn(std::future::pending::<()>()),
            containment: tokio::spawn(std::future::pending::<()>()),
            workload_expiries: tokio::spawn(std::future::pending::<()>()),
        }
    }

    async fn await_finished(handles: &[tokio::task::AbortHandle]) {
        tokio::time::timeout(std::time::Duration::from_secs(5), async {
            while !handles.iter().all(tokio::task::AbortHandle::is_finished) {
                tokio::task::yield_now().await;
            }
        })
        .await
        .expect("both maintenance tasks end");
    }

    /// The call each of the three listener exits makes stops the containment step with the sweeper.
    #[tokio::test]
    async fn aborting_the_maintenance_tasks_stops_the_containment_step_with_the_sweeper() {
        let tasks = idle_maintenance_tasks();
        let handles = [
            tasks.lease_sweeper.abort_handle(),
            tasks.containment.abort_handle(),
        ];
        assert!(!handles.iter().any(tokio::task::AbortHandle::is_finished));
        tasks.abort();
        await_finished(&handles).await;
        drop(tasks);
    }

    /// Any other exit — an early `?` between starting the tasks and serving — drops the owner, and
    /// that stops both tasks too.
    #[tokio::test]
    async fn dropping_the_maintenance_tasks_stops_both() {
        let tasks = idle_maintenance_tasks();
        let handles = [
            tasks.lease_sweeper.abort_handle(),
            tasks.containment.abort_handle(),
        ];
        drop(tasks);
        await_finished(&handles).await;
    }

    /// The RFC 6455 example handshake key, spelled the way every other hand-written WebSocket
    /// client in this repository spells it (`tests/websocket.rs:23`, `tests/pipe_session.rs:40`,
    /// `tests/runtime_vectors.rs:93`). It is a constant rather than an inline literal because an
    /// inline value after `Sec-WebSocket-Key: ` gives Gitleaks' `generic-api-key` rule its keyword
    /// trigger, and `cargo xtask check-secrets` scans `--all` refs — so a branch that never merges
    /// still fails the gate.
    const HANDSHAKE_KEY: &str = "dGhlIHNhbXBsZSBub25jZQ==";

    const fn test_policy(
        global_connections: usize,
        connections_per_uid: usize,
    ) -> UnixTransportPolicy {
        UnixTransportPolicy {
            global_connections,
            connections_per_uid,
            header_read_timeout: std::time::Duration::from_secs(3),
            connection_lifetime: std::time::Duration::from_secs(7),
            accept_retry_delay: std::time::Duration::ZERO,
            max_buffer_bytes: 8 * 1024,
            max_headers: 8,
            keep_alive: false,
        }
    }

    #[test]
    fn tcp_source_limit_evicts_only_idle_sources() {
        let limits = TcpConnectionLimits {
            global: Arc::new(Semaphore::new(8)),
            global_limit: 8,
            by_source: Mutex::new(BTreeMap::new()),
            per_source: 1,
            max_sources: 2,
            sequence: AtomicU64::new(1),
            rejected: Arc::new(AtomicU64::new(0)),
        };
        let active = limits.acquire("127.0.0.1".parse().unwrap()).unwrap();
        assert!(limits.acquire("127.0.0.2".parse().unwrap()).is_some());
        assert!(
            limits.acquire("127.0.0.3".parse().unwrap()).is_some(),
            "the idle second source is evicted"
        );
        assert!(limits.acquire("127.0.0.1".parse().unwrap()).is_none());
        drop(active);
        for octet in 4..=255 {
            assert!(
                limits
                    .acquire(format!("127.0.0.{octet}").parse().unwrap())
                    .is_some()
            );
        }
    }

    #[test]
    fn connection_limits_are_global_subject_scoped_and_recover_on_drop() {
        let allowed = BTreeSet::from([1000, 1001, 1002]);
        let policy = test_policy(2, 1);
        let limits = ConnectionLimits::new(&allowed, policy);

        let uid_1000 = limits.acquire(1000).expect("uid 1000 capacity");
        assert!(limits.acquire(1000).is_none());
        let uid_1001 = limits.acquire(1001).expect("uid 1001 capacity");
        assert!(limits.acquire(1002).is_none());
        assert!(limits.acquire(9999).is_none());
        // ADR 0045: the two refused at capacity are counted; the unmapped uid is not one.
        let gauge = limits.gauge();
        assert_eq!(gauge.rejected.load(Ordering::Relaxed), 2);
        assert_eq!((gauge.open(), gauge.limit), (2, 2));

        drop(uid_1000);
        assert!(limits.acquire(1000).is_some());
        drop(uid_1001);
    }

    /// For a connection that stays un-upgraded, which is the whole of what this bound covers:
    /// the future here never resolves, so the deadline is what ends it. An upgraded connection
    /// resolves its future at the handshake and is bounded by its stream instead —
    /// `app::tests::upgraded_transport_slot` pins that.
    #[tokio::test(start_paused = true)]
    async fn connection_lifetime_is_hard_and_recovers_capacity() {
        let allowed = BTreeSet::from([1000]);
        let policy = test_policy(1, 1);
        let limits = ConnectionLimits::new(&allowed, policy);
        let permit = limits.acquire(1000).expect("connection capacity");
        let task = tokio::spawn(enforce_connection_lifetime(
            permit,
            policy.connection_lifetime,
            std::future::pending::<Result<(), Infallible>>(),
        ));
        tokio::task::yield_now().await;

        // Held for as long as the connection runs, which is the half a recovery assertion alone
        // cannot see: a permit released early would recover capacity too, and sooner.
        assert!(
            limits.acquire(1000).is_none(),
            "the connection holds its admission while it is being served"
        );
        tokio::time::advance(policy.connection_lifetime).await;
        assert!(task.await.expect("lifetime task").is_err());
        assert!(limits.acquire(1000).is_some());
    }

    #[tokio::test(start_paused = true)]
    async fn incomplete_headers_hit_the_configured_deadline() {
        let policy = test_policy(1, 1);
        let (mut client, server) = tokio::io::duplex(1_024);
        let task = tokio::spawn(async move {
            let service = hyper::service::service_fn(|_request| async {
                Ok::<_, Infallible>(hyper::Response::new(http_body_util::Empty::<
                    hyper::body::Bytes,
                >::new()))
            });
            http1_builder(policy)
                .serve_connection(TokioIo::new(server), service)
                .await
        });
        client
            .write_all(b"GET / HTTP/1.1\r\nHost:")
            .await
            .expect("partial request");
        tokio::task::yield_now().await;

        tokio::time::advance(policy.header_read_timeout).await;
        assert!(task.await.expect("HTTP task").is_err());
    }

    #[tokio::test]
    async fn header_count_is_rejected_at_the_configured_bound() {
        let policy = test_policy(1, 1);
        let (mut client, server) = tokio::io::duplex(4_096);
        let task = tokio::spawn(async move {
            let service = hyper::service::service_fn(|_request| async {
                Ok::<_, Infallible>(hyper::Response::new(http_body_util::Empty::<
                    hyper::body::Bytes,
                >::new()))
            });
            http1_builder(policy)
                .serve_connection(TokioIo::new(server), service)
                .await
        });
        let mut request = b"GET / HTTP/1.1\r\n".to_vec();
        for index in 0..=policy.max_headers {
            request.extend_from_slice(format!("x-{index}: value\r\n").as_bytes());
        }
        request.extend_from_slice(b"\r\n");
        client.write_all(&request).await.expect("request headers");

        assert!(task.await.expect("HTTP task").is_err());
    }

    enum AcceptStep {
        AcceptError,
        PeerError,
        Peer(PeerIdentity),
    }

    struct FakeStream {
        peer: Result<PeerIdentity, io::ErrorKind>,
    }

    impl PeerCredentialSource for FakeStream {
        fn peer_identity(&self) -> io::Result<PeerIdentity> {
            self.peer.map_err(io::Error::from)
        }
    }

    struct FakeConnectionSource {
        steps: tokio::sync::Mutex<VecDeque<AcceptStep>>,
    }

    #[async_trait::async_trait]
    impl ConnectionSource for FakeConnectionSource {
        type Stream = FakeStream;

        async fn accept_stream(&self) -> io::Result<Self::Stream> {
            match self
                .steps
                .lock()
                .await
                .pop_front()
                .expect("scripted accept step")
            {
                AcceptStep::AcceptError => Err(io::Error::from(io::ErrorKind::ConnectionAborted)),
                AcceptStep::PeerError => Ok(FakeStream {
                    peer: Err(io::ErrorKind::PermissionDenied),
                }),
                AcceptStep::Peer(peer) => Ok(FakeStream { peer: Ok(peer) }),
            }
        }
    }

    #[tokio::test]
    async fn accept_and_peer_errors_continue_to_an_authorized_connection() {
        let source = FakeConnectionSource {
            steps: tokio::sync::Mutex::new(VecDeque::from([
                AcceptStep::AcceptError,
                AcceptStep::PeerError,
                AcceptStep::Peer(PeerIdentity {
                    uid: 2000,
                    pid: Some(20),
                }),
                AcceptStep::Peer(PeerIdentity {
                    uid: 1000,
                    pid: Some(10),
                }),
            ])),
        };
        let allowed = BTreeSet::from([1000]);
        let policy = test_policy(1, 1);
        let limits = ConnectionLimits::new(&allowed, policy);

        let accepted =
            accept_authorized(&source, &allowed, &limits, policy.accept_retry_delay).await;
        assert_eq!(
            accepted.peer,
            PeerIdentity {
                uid: 1000,
                pid: Some(10)
            }
        );
        assert!(source.steps.lock().await.is_empty());
        assert!(limits.acquire(1000).is_none());
        drop(accepted);
        assert!(limits.acquire(1000).is_some());
    }

    /// The API socket's path appears by a rename of a socket that already listens and is mode
    /// `0600`, never by `bind(2)`: bind creates the path before `listen(2)` makes it accept, and
    /// a client that connects in between is refused. Held in a short directory, where the
    /// staging name is bound by its own path, and in one whose path leaves no room for the
    /// staging name within `sun_path`, where it is bound through the directory's descriptor.
    #[cfg(target_os = "linux")]
    #[test]
    fn the_api_socket_path_appears_listening_and_owner_only() {
        use nix::sys::inotify::{AddWatchFlags, InitFlags, Inotify};
        use std::os::fd::AsRawFd as _;

        let short = crate::test_unix_socket::tempdir("substrate.sock");
        let scratch = tempfile::tempdir().expect("scratch root");
        let held = std::fs::File::open(scratch.path()).expect("hold the scratch root");
        let parent = PathBuf::from(format!("/proc/self/fd/{}", held.as_raw_fd()));
        let long = parent.join("d".repeat(96 - parent.as_os_str().len() - 1));
        std::fs::create_dir(&long).expect("long directory");
        assert!(
            long.join(".substrate-bind-0-0").as_os_str().len() >= 108,
            "the long directory must leave no room for the staging name"
        );

        for (directory, name) in [
            (short.path().to_owned(), "substrate.sock"),
            (long, "a.sock"),
        ] {
            let path = directory.join(name);
            let watch = Inotify::init(InitFlags::IN_NONBLOCK).expect("inotify");
            watch
                .add_watch(
                    &directory,
                    AddWatchFlags::IN_CREATE | AddWatchFlags::IN_MOVED_TO,
                )
                .expect("watch the directory");

            let listener = bind_api_socket(&path).expect("bind the API socket");

            let events = watch.read_events().expect("directory events");
            let named = |flag: AddWatchFlags| {
                events
                    .iter()
                    .filter(|event| event.mask.contains(flag))
                    .filter_map(|event| event.name.clone())
                    .collect::<Vec<_>>()
            };
            assert!(
                !named(AddWatchFlags::IN_CREATE).contains(&name.into()),
                "{name} was created by bind: {events:?}"
            );
            assert_eq!(
                named(AddWatchFlags::IN_MOVED_TO),
                vec![std::ffi::OsString::from(name)],
                "{events:?}"
            );
            let metadata = std::fs::symlink_metadata(&path).expect("socket metadata");
            assert!(metadata.file_type().is_socket());
            assert_eq!(metadata.mode() & 0o777, 0o600);
            let entries = std::fs::read_dir(&directory)
                .expect("list the directory")
                .map(|entry| entry.expect("entry").file_name())
                .collect::<Vec<_>>();
            assert_eq!(entries, vec![std::ffi::OsString::from(name)]);
            let _client = std::os::unix::net::UnixStream::connect(&path).expect("connect");
            listener.accept().expect("the connection is pending");
        }
    }

    #[test]
    fn socket_cleanup_removes_bound_socket_on_early_drop() {
        let directory = crate::test_unix_socket::tempdir("substrate.sock");
        let path = directory.path().join("substrate.sock");
        let listener = std::os::unix::net::UnixListener::bind(&path).expect("bind socket");
        let cleanup = SocketCleanup(path.clone());
        assert!(path.exists());

        drop(listener);
        drop(cleanup);
        assert!(!path.exists());
    }

    #[test]
    fn hosted_bearer_file_is_closed_and_hashed() {
        let directory = tempfile::tempdir().expect("temporary directory");
        let path = directory.path().join("bearer");
        let bearer = format!("dl_substrate_v1_{}", "a".repeat(43));
        std::fs::write(&path, format!("{bearer}\n")).expect("write bearer");
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600))
            .expect("secure bearer");
        assert_eq!(
            read_bearer_digest(&path).unwrap(),
            Sha256::digest(bearer).as_slice()
        );

        std::fs::write(&path, "invalid").expect("replace bearer");
        assert!(read_bearer_digest(&path).is_err());
    }

    #[test]
    fn hosted_bearer_file_refuses_widened_and_oversized_material() {
        let directory = tempfile::tempdir().expect("temporary directory");
        let path = directory.path().join("bearer");
        let bearer = format!("dl_substrate_v1_{}", "a".repeat(43));
        std::fs::write(&path, &bearer).expect("write bearer");
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o640))
            .expect("widen bearer");
        assert!(read_bearer_digest(&path).is_err());

        std::fs::write(&path, "a".repeat(513)).expect("write oversized bearer");
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600))
            .expect("secure oversized bearer");
        assert!(read_bearer_digest(&path).is_err());
    }

    #[test]
    fn hosted_bearer_file_admits_a_projected_symlink_to_a_safe_target() {
        let directory = tempfile::tempdir().expect("temporary directory");
        let target = directory.path().join("bearer-target");
        let link = directory.path().join("bearer");
        let bearer = format!("dl_substrate_v1_{}", "a".repeat(43));
        std::fs::write(&target, &bearer).expect("write bearer");
        std::fs::set_permissions(&target, std::fs::Permissions::from_mode(0o600))
            .expect("secure bearer");
        std::os::unix::fs::symlink(&target, &link).expect("project bearer");

        assert_eq!(
            read_bearer_digest(&link).unwrap(),
            Sha256::digest(bearer).as_slice()
        );
    }

    #[test]
    fn tcp_capacity_is_global_and_source_scoped() {
        let limits = TcpConnectionLimits::production();
        let source: IpAddr = "192.0.2.1".parse().unwrap();
        let permits = (0..16)
            .map(|_| limits.acquire(source).expect("per-source capacity"))
            .collect::<Vec<_>>();
        assert!(limits.acquire(source).is_none());
        assert!(limits.acquire("192.0.2.2".parse().unwrap()).is_some());
        let gauge = limits.gauge();
        assert_eq!(gauge.rejected.load(Ordering::Relaxed), 1);
        assert_eq!((gauge.open(), gauge.limit), (16, 128));
        drop(permits);
        assert!(limits.acquire(source).is_some());
    }

    #[test]
    fn durable_state_requires_an_owner_private_directory_and_regular_file() {
        let directory = tempfile::tempdir().unwrap();
        let private = directory.path().join("private");
        std::fs::create_dir(&private).unwrap();
        std::fs::set_permissions(&private, std::fs::Permissions::from_mode(0o700)).unwrap();
        let state = private.join("state.db");
        prepare_private_state_path(&state).unwrap();

        let broad = directory.path().join("broad");
        std::fs::create_dir(&broad).unwrap();
        std::fs::set_permissions(&broad, std::fs::Permissions::from_mode(0o755)).unwrap();
        assert!(prepare_private_state_path(&broad.join("state.db")).is_err());

        std::os::unix::fs::symlink(&state, private.join("linked.db")).unwrap();
        assert!(prepare_private_state_path(&private.join("linked.db")).is_err());
    }

    /// A host tree for the writable-root startup checks: `workspaces`, `state` and two candidate
    /// roots beside them, every path canonical.
    fn writable_root_tree() -> (tempfile::TempDir, PathBuf) {
        let directory = tempfile::tempdir().unwrap();
        let base = std::fs::canonicalize(directory.path()).unwrap();
        for child in ["workspaces/inner", "state", "cache", "other"] {
            std::fs::create_dir_all(base.join(child)).unwrap();
        }
        (directory, base)
    }

    fn writable_root(name: &str, path: impl Into<PathBuf>) -> WritableRootConfig {
        WritableRootConfig {
            name: name.to_owned(),
            path: path.into(),
        }
    }

    fn writable_root_refusal(base: &Path, roots: &[WritableRootConfig], uid: u32) -> String {
        check_writable_roots(roots, &base.join("workspaces"), &base.join("state"), uid)
            .expect_err("a declaration the driver cannot bind stops startup")
            .to_string()
    }

    #[test]
    fn writable_roots_that_are_owned_directories_clear_of_both_roots_start() {
        let (_directory, base) = writable_root_tree();
        let uid = nix::unistd::Uid::effective().as_raw();
        check_writable_roots(&[], &base.join("workspaces"), &base.join("state"), uid).unwrap();
        check_writable_roots(
            &[
                writable_root("cache", base.join("cache")),
                writable_root("other", base.join("other")),
            ],
            &base.join("workspaces"),
            &base.join("state"),
            uid,
        )
        .unwrap();
        // A workspace root that does not exist yet is compared as it will be created.
        check_writable_roots(
            &[writable_root("cache", base.join("cache"))],
            &base.join("later/workspaces"),
            &base.join("state"),
            uid,
        )
        .unwrap();
    }

    /// ADR 0053 decision 7: a declared writable root's path is the applied record's `host_path`,
    /// bounded at `MAX_READ_ONLY_FILE_PATH_BYTES` (4000). A path at the bound passes the length
    /// rule and meets the next one; one byte more stops startup naming the root and the bound.
    #[test]
    fn a_writable_root_path_over_the_applied_record_bound_stops_startup() {
        let (_directory, base) = writable_root_tree();
        let uid = nix::unistd::Uid::effective().as_raw();
        let segment = format!("/{}", "a".repeat(99));
        let at_bound = PathBuf::from(segment.repeat(40));
        let over = PathBuf::from(format!("{}/{}", segment.repeat(39), "a".repeat(100)));
        assert_eq!(
            at_bound.as_os_str().len(),
            substrate_wire::MAX_READ_ONLY_FILE_PATH_BYTES
        );
        assert_eq!(
            over.as_os_str().len(),
            substrate_wire::MAX_READ_ONLY_FILE_PATH_BYTES + 1
        );
        assert_eq!(
            writable_root_refusal(&base, &[writable_root("cache", at_bound)], uid),
            "config.writable-root-invalid: writable root \"cache\" does not exist"
        );
        assert_eq!(
            writable_root_refusal(&base, &[writable_root("cache", over)], uid),
            "config.writable-root-invalid: writable root \"cache\" names a path longer than 4000 \
             bytes"
        );
    }

    /// ADR 0053 decision 7: a workspace root of 3,744 bytes leaves a Git root's `host_path` at
    /// most 3,744 + 1 + 255 = 4,000 bytes and is admitted; one byte more stops startup by name.
    #[test]
    fn a_workspace_root_under_which_a_git_root_path_could_pass_its_bound_stops_startup() {
        assert_eq!(super::MAX_GIT_ROOT_WORKSPACE_ROOT_BYTES, 3_744);
        let segment = format!("/{}", "a".repeat(103));
        let at_bound = PathBuf::from(segment.repeat(36));
        assert_eq!(at_bound.as_os_str().len(), 3_744);
        let widest_git_root = at_bound.join("r".repeat(substrate_wire::MAX_ROOT_NAME_BYTES));
        assert_eq!(
            widest_git_root.as_os_str().len(),
            substrate_wire::MAX_READ_ONLY_FILE_PATH_BYTES
        );
        super::check_git_root_host_paths(&at_bound).expect("a root at the bound is admitted");
        let over = PathBuf::from(format!("{}b", segment.repeat(36)));
        let refusal = super::check_git_root_host_paths(&over)
            .expect_err("one byte more stops startup")
            .to_string();
        assert!(
            refusal.starts_with(
                "config.workspace-root-invalid: the workspace root is 3745 bytes; a Git root's \
                 host path beneath it would exceed 4000 bytes"
            ),
            "{refusal}"
        );
    }

    #[test]
    #[allow(clippy::too_many_lines)] // One case per startup condition, each on its own fixture path.
    fn each_writable_root_startup_condition_is_refused_naming_the_root() {
        let (_directory, base) = writable_root_tree();
        let uid = nix::unistd::Uid::effective().as_raw();
        std::fs::write(base.join("file"), "x").unwrap();
        std::os::unix::fs::symlink(base.join("cache"), base.join("linked")).unwrap();
        std::os::unix::fs::symlink(&base, base.join("cache/up")).unwrap();
        let cases: Vec<(Vec<WritableRootConfig>, u32, &str, &str)> = vec![
            (
                vec![writable_root("-cache", base.join("cache"))],
                uid,
                "\"-cache\"",
                "is not a valid root name",
            ),
            (
                vec![
                    writable_root("cache", base.join("cache")),
                    writable_root("cache", base.join("other")),
                ],
                uid,
                "\"cache\"",
                "is declared more than once",
            ),
            (
                vec![writable_root("cache", "srv/cache")],
                uid,
                "\"cache\"",
                "does not name an absolute path",
            ),
            (
                vec![writable_root("cache", base.join("other/../cache"))],
                uid,
                "\"cache\"",
                "does not name a path in normal form",
            ),
            (
                vec![writable_root(
                    "cache",
                    format!("{}/./cache", base.display()),
                )],
                uid,
                "\"cache\"",
                "does not name a path in normal form",
            ),
            (
                vec![writable_root("cache", format!("{}/cache/", base.display()))],
                uid,
                "\"cache\"",
                "does not name a path in normal form",
            ),
            (
                vec![writable_root("cache", base.join("absent"))],
                uid,
                "\"cache\"",
                "does not exist",
            ),
            (
                vec![writable_root("cache", base.join("file"))],
                uid,
                "\"cache\"",
                "is not a directory",
            ),
            (
                vec![writable_root("cache", base.join("linked"))],
                uid,
                "\"cache\"",
                "is not a directory",
            ),
            (
                vec![writable_root("cache", base.join("cache/up/other"))],
                uid,
                "\"cache\"",
                "is reached through a symlink",
            ),
            (
                vec![writable_root("cache", base.join("cache"))],
                uid.wrapping_add(1),
                "\"cache\"",
                "is not owned by the daemon's uid",
            ),
            (
                vec![writable_root("cache", base.join("workspaces/inner"))],
                uid,
                "\"cache\"",
                "lies under the workspace root",
            ),
            (
                vec![writable_root("cache", base.clone())],
                uid,
                "\"cache\"",
                "contains the workspace root",
            ),
            (
                vec![writable_root("cache", base.join("workspaces"))],
                uid,
                "\"cache\"",
                "lies under the workspace root",
            ),
            (
                vec![writable_root("cache", base.join("state"))],
                uid,
                "\"cache\"",
                "lies under the state directory",
            ),
        ];
        for (roots, uid, name, condition) in cases {
            let refusal = writable_root_refusal(&base, &roots, uid);
            assert!(
                refusal.starts_with("config.writable-root-invalid: writable root "),
                "{refusal}"
            );
            assert!(refusal.contains(name), "{refusal} names {name}");
            assert!(refusal.contains(condition), "{refusal} states {condition}");
        }
        // The state directory contained by a root, apart from the workspace root.
        let state = base.join("cache/state");
        std::fs::create_dir_all(&state).unwrap();
        let refusal = check_writable_roots(
            &[writable_root("cache", base.join("cache"))],
            &base.join("workspaces"),
            &state,
            uid,
        )
        .unwrap_err()
        .to_string();
        assert!(
            refusal.contains("contains the state directory"),
            "{refusal}"
        );
    }

    /// A daemon configuration over the writable-root tree whose protected paths all lie in
    /// `other`, with `cache` declared writable; each case moves one protected path into `cache`.
    fn protected_config(base: &Path) -> DaemonConfig {
        let mut config = DaemonConfig::minimum(
            base.join("other/api.sock"),
            base.join("state/state.db"),
            base.join("workspaces"),
            "d",
            vec![1],
        );
        config.bubblewrap = base.join("other/bwrap");
        config.writable_roots = vec![writable_root("cache", base.join("cache"))];
        config
    }

    fn protected_refusal(config: &DaemonConfig) -> String {
        check_writable_roots_clear_of(&config.writable_roots, &protected_host_paths(config))
            .expect_err("a writable root holding a protected path stops startup")
            .to_string()
    }

    fn assert_protected_refusal(config: &DaemonConfig, what: &str) {
        let refusal = protected_refusal(config);
        assert!(
            refusal.starts_with("config.writable-root-invalid: writable root \"cache\" contains "),
            "{refusal}"
        );
        assert!(refusal.contains(what), "{refusal} names {what}");
    }

    #[test]
    fn a_writable_root_clear_of_every_protected_path_starts() {
        let (_directory, base) = writable_root_tree();
        let mut config = protected_config(&base);
        config.secret_slots = vec![SecretSlot {
            name: "token".to_owned(),
            path: base.join("other/token"),
        }];
        config.ca_bundle = Some(base.join("other/ca.pem"));
        config.cgroup_root = Some(base.join("other/cgroup"));
        check_writable_roots_clear_of(&config.writable_roots, &protected_host_paths(&config))
            .unwrap();
    }

    #[test]
    fn a_writable_root_containing_the_daemon_executable_is_refused() {
        let (_directory, base) = writable_root_tree();
        let mut config = protected_config(&base);
        let executable = std::fs::canonicalize(std::env::current_exe().unwrap()).unwrap();
        config.writable_roots = vec![writable_root(
            "cache",
            executable.parent().expect("executable directory"),
        )];
        assert_protected_refusal(&config, "the daemon executable");
    }

    #[test]
    fn a_writable_root_path_that_is_not_utf8_is_refused_naming_the_root() {
        use std::os::unix::ffi::OsStrExt as _;
        let (_directory, base) = writable_root_tree();
        let uid = nix::unistd::Uid::effective().as_raw();
        let path = base.join(std::ffi::OsStr::from_bytes(b"cache-\xff"));
        std::fs::create_dir(&path).unwrap();
        let refusal = writable_root_refusal(&base, &[writable_root("cache", path)], uid);
        assert!(
            refusal.starts_with("config.writable-root-invalid: writable root \"cache\" "),
            "{refusal}"
        );
        assert!(refusal.contains("does not name a UTF-8 path"), "{refusal}");
    }

    #[test]
    fn a_writable_root_containing_the_api_socket_is_refused() {
        let (_directory, base) = writable_root_tree();
        let mut config = protected_config(&base);
        config.socket = base.join("cache/api.sock");
        assert_protected_refusal(&config, "the API socket");
    }

    #[test]
    fn a_writable_root_containing_the_bubblewrap_binary_is_refused() {
        let (_directory, base) = writable_root_tree();
        let mut config = protected_config(&base);
        config.bubblewrap = base.join("cache/bin/bwrap");
        assert_protected_refusal(&config, "the bubblewrap binary");
        // Reached through a symlink outside the root: the resolved target is what runs.
        std::fs::write(base.join("cache/bwrap"), "x").unwrap();
        std::os::unix::fs::symlink(base.join("cache/bwrap"), base.join("other/bwrap")).unwrap();
        config.bubblewrap = base.join("other/bwrap");
        assert_protected_refusal(&config, "the bubblewrap binary");
    }

    #[test]
    fn a_writable_root_containing_a_secret_slot_source_is_refused() {
        let (_directory, base) = writable_root_tree();
        let mut config = protected_config(&base);
        config.secret_slots = vec![
            SecretSlot {
                name: "clear".to_owned(),
                path: base.join("other/clear"),
            },
            SecretSlot {
                name: "token".to_owned(),
                path: base.join("cache/token"),
            },
        ];
        assert_protected_refusal(&config, "the source of secret slot \"token\"");
    }

    #[test]
    fn a_writable_root_containing_the_ca_bundle_is_refused() {
        let (_directory, base) = writable_root_tree();
        let mut config = protected_config(&base);
        config.ca_bundle = Some(base.join("cache/ca.pem"));
        assert_protected_refusal(&config, "the CA bundle");
    }

    #[test]
    fn a_writable_root_containing_or_equal_to_the_delegated_cgroup_root_is_refused() {
        let (_directory, base) = writable_root_tree();
        let mut config = protected_config(&base);
        config.cgroup_root = Some(base.join("cache/delegated"));
        assert_protected_refusal(&config, "the delegated cgroup root");
        config.cgroup_root = Some(base.join("cache"));
        assert_protected_refusal(&config, "the delegated cgroup root");
    }

    /// The read set of [`protected_config`]: the state directory `state`, the workspace root
    /// `workspaces` and the API socket `other/api.sock`.
    fn private_paths(config: &DaemonConfig) -> PrivateHostPaths {
        PrivateHostPaths::of(config).expect("the read set of a configuration with a state parent")
    }

    /// One admission: the set resolved at this moment, then compared.
    fn meets_root(private: &PrivateHostPaths, path: &Path) -> bool {
        private
            .resolve()
            .meets_a_root([path.to_str().expect("a UTF-8 fixture path")])
    }

    fn meets_file(private: &PrivateHostPaths, path: &Path) -> bool {
        private
            .resolve()
            .meets_a_file([path.to_str().expect("a UTF-8 fixture path")])
    }

    #[test]
    fn a_read_only_root_equal_to_under_or_containing_a_private_path_meets_it() {
        let (_directory, base) = writable_root_tree();
        let private = private_paths(&protected_config(&base));
        for (root, relation) in [
            ("state", "equals the state directory"),
            ("state/inner", "lies under the state directory"),
            ("workspaces", "equals the workspace root"),
            ("workspaces/inner", "lies under the workspace root"),
            ("other/api.sock", "equals the API socket"),
            ("other", "contains the API socket"),
            ("", "contains the state directory and the workspace root"),
        ] {
            let path = if root.is_empty() {
                base.clone()
            } else {
                base.join(root)
            };
            assert!(meets_root(&private, &path), "a root that {relation}");
        }
        assert!(
            private.resolve().meets_a_root(
                [base.join("cache"), base.join("state")]
                    .iter()
                    .map(|path| path.to_str().unwrap())
            ),
            "one root of several meets the set"
        );
        assert!(!meets_root(&private, &base.join("cache")));
        assert!(!private.resolve().meets_a_root([]));
        // What a start naming no source is given compares the entries as written.
        assert!(
            private
                .as_written()
                .meets_a_root([base.join("state").to_str().unwrap()])
        );
    }

    #[test]
    fn a_read_only_file_equal_to_or_under_a_private_path_meets_it() {
        let (_directory, base) = writable_root_tree();
        let mut config = protected_config(&base);
        config.secret_slots = vec![SecretSlot {
            name: "token".to_owned(),
            path: base.join("other/token"),
        }];
        let private = private_paths(&config);
        for (file, relation) in [
            ("state/state.db", "lies under the state directory"),
            (
                "state/state.processes/log",
                "lies under the state directory",
            ),
            ("workspaces/inner/file", "lies under the workspace root"),
            ("other/token", "equals a secret-slot source"),
            ("other/api.sock", "equals the API socket"),
        ] {
            assert!(
                meets_file(&private, &base.join(file)),
                "a file that {relation}"
            );
        }
        assert!(!meets_file(&private, &base.join("cache/tool")));
        // The rule for a file has no "contains": a path with an entry beneath it is a
        // directory, which the driver refuses as not a regular file.
        assert!(!meets_file(&private, &base.join("other")));
    }

    #[test]
    fn a_read_only_source_is_compared_by_path_component_never_by_string_prefix() {
        let (_directory, base) = writable_root_tree();
        let private = private_paths(&protected_config(&base));
        for sibling in [
            "state-backup",
            "stat",
            "workspaces2",
            "workspace",
            "other/api.sock.d",
        ] {
            let path = base.join(sibling);
            assert!(!meets_root(&private, &path), "{sibling} as a root");
            assert!(!meets_file(&private, &path), "{sibling} as a file");
        }
    }

    /// ADR 0010, amendment of 2026-11-22, decision 4: the set is the daemon's. A directory an
    /// embedding application keeps beside the state directory and the workspace root mounts; a
    /// state file kept directly in the embedder's directory makes all of it the state directory.
    #[test]
    fn an_embedders_directory_beside_the_state_directory_is_clear_of_the_read_set() {
        let (_directory, base) = writable_root_tree();
        let embedder = base.join("embedder");
        let tools = embedder.join("presets/runbook/1/tools");
        let apart = DaemonConfig::minimum(
            base.join("other/api.sock"),
            embedder.join("substrate/state.db"),
            embedder.join("workspaces"),
            "d",
            vec![1],
        );
        let private = private_paths(&apart);
        assert!(!meets_root(&private, &tools));
        assert!(!meets_file(&private, &tools.join("bin/tool")));
        assert!(meets_root(&private, &embedder), "an ancestor of both");
        assert!(meets_root(&private, &embedder.join("substrate")));
        assert!(meets_root(&private, &embedder.join("workspaces")));

        let shared = DaemonConfig::minimum(
            base.join("other/api.sock"),
            embedder.join("state.db"),
            embedder.join("workspaces"),
            "d",
            vec![1],
        );
        let private = private_paths(&shared);
        assert!(meets_root(&private, &tools));
        assert!(meets_file(&private, &tools.join("bin/tool")));
    }

    /// Decision 3: what a writable root is kept clear of only against replacement is not in the
    /// read set, so a toolchain root that holds it still mounts.
    #[test]
    fn a_toolchain_root_holding_what_is_only_protected_against_replacement_is_clear() {
        let (_directory, base) = writable_root_tree();
        let mut config = protected_config(&base);
        config.bubblewrap = PathBuf::from("/usr/bin/bwrap");
        config.ca_bundle = Some(base.join("cache/ca.pem"));
        config.tls = Some(TlsDaemonConfig {
            listen: "127.0.0.1:0".parse().unwrap(),
            certificate_chain: base.join("cache/tls/chain.pem"),
            private_key: base.join("other/tls/key.pem"),
        });
        let private = private_paths(&config);
        assert!(!meets_root(&private, Path::new("/usr")));
        assert!(!meets_file(&private, Path::new("/usr/bin/bwrap")));
        let executable = std::fs::canonicalize(std::env::current_exe().unwrap()).unwrap();
        assert!(!meets_root(&private, executable.parent().unwrap()));
        assert!(!meets_root(&private, &base.join("cache")));
        assert!(!meets_file(&private, &base.join("cache/ca.pem")));
        assert!(!meets_file(&private, &base.join("cache/tls/chain.pem")));
        // The key beside that chain is in the set.
        assert!(meets_file(&private, &base.join("other/tls/key.pem")));
    }

    #[test]
    fn every_entry_of_the_read_set_is_met_by_a_root_that_holds_it_and_a_file_that_names_it() {
        let (_directory, base) = writable_root_tree();
        let mut config = protected_config(&base);
        config.socket = base.join("cache/run/api.sock");
        config.tls = Some(TlsDaemonConfig {
            listen: "127.0.0.1:0".parse().unwrap(),
            certificate_chain: base.join("other/chain.pem"),
            private_key: base.join("cache/tls/key.pem"),
        });
        config.tcp = Some(TcpDaemonConfig {
            listen: "127.0.0.1:0".parse().unwrap(),
            path_prefix: String::new(),
            bearer_file: base.join("cache/bearer/token"),
            subject: "s".to_owned(),
            actor: "a".to_owned(),
            private_overlay: true,
            development_only: true,
        });
        config.secret_slots = vec![SecretSlot {
            name: "token".to_owned(),
            path: base.join("cache/slots/token"),
        }];
        config.cgroup_root = Some(base.join("cache/cgroup/delegated"));
        let private = private_paths(&config);
        for entry in [
            "cache/run/api.sock",
            "cache/tls/key.pem",
            "cache/bearer/token",
            "cache/slots/token",
            "cache/cgroup/delegated",
        ] {
            let path = base.join(entry);
            assert!(meets_file(&private, &path), "{entry} named as a file");
            assert!(meets_root(&private, &path), "{entry} named as a root");
            assert!(
                meets_root(&private, path.parent().unwrap()),
                "a root that holds {entry}"
            );
            assert!(
                !meets_file(&private, &path.with_extension("beside")),
                "a file beside {entry}"
            );
        }
        assert!(meets_root(&private, &base.join("cache")));
        assert!(meets_file(
            &private,
            &base.join("cache/cgroup/delegated/exec/cgroup.procs")
        ));
    }

    /// Decision 6: each entry is compared as written and as resolved, so the place a symlinked
    /// entry leads to is private as well as the name the configuration gave it.
    #[test]
    fn a_private_path_behind_a_symlink_is_met_as_written_and_as_resolved() {
        let (_directory, base) = writable_root_tree();
        std::fs::create_dir(base.join("cache/slots")).unwrap();
        std::fs::write(base.join("cache/slots/token"), "x").unwrap();
        std::os::unix::fs::symlink(base.join("cache/slots"), base.join("other/slots")).unwrap();
        let mut config = protected_config(&base);
        config.secret_slots = vec![SecretSlot {
            name: "token".to_owned(),
            path: base.join("other/slots/token"),
        }];
        let private = private_paths(&config);
        assert!(meets_file(&private, &base.join("other/slots/token")));
        assert!(meets_file(&private, &base.join("cache/slots/token")));
        assert!(meets_root(&private, &base.join("cache/slots")));
        assert!(meets_root(&private, &base.join("cache")));
        assert!(!meets_file(&private, &base.join("cache/slots/other")));
    }

    /// Decision 6: the resolved form is the one of that admission, not of startup. An operator
    /// may replace a secret-slot source without a restart (ADR 0012).
    #[test]
    fn a_private_path_is_resolved_at_each_admission_not_once_at_startup() {
        let (_directory, base) = writable_root_tree();
        for name in ["first", "second"] {
            std::fs::write(base.join("cache").join(name), "x").unwrap();
        }
        let source = base.join("other/token");
        std::os::unix::fs::symlink(base.join("cache/first"), &source).unwrap();
        let mut config = protected_config(&base);
        config.secret_slots = vec![SecretSlot {
            name: "token".to_owned(),
            path: source.clone(),
        }];
        let private = private_paths(&config);
        assert!(meets_file(&private, &base.join("cache/first")));
        assert!(!meets_file(&private, &base.join("cache/second")));
        std::fs::remove_file(&source).unwrap();
        std::os::unix::fs::symlink(base.join("cache/second"), &source).unwrap();
        assert!(meets_file(&private, &base.join("cache/second")));
        assert!(meets_file(&private, &source), "the entry as written");
    }

    /// Decision 6: an entry that is a link to a place not written yet is followed by hand, link
    /// by link and a bounded number of them, with a relative target read beside its link.
    #[test]
    fn a_private_link_chain_to_a_place_not_written_yet_is_followed_a_bounded_number_of_links() {
        let (_directory, base) = writable_root_tree();
        std::fs::create_dir(base.join("cache/slots")).unwrap();
        let source = base.join("other/token");
        std::os::unix::fs::symlink("next", &source).unwrap();
        std::os::unix::fs::symlink("../cache/slots/token", base.join("other/next")).unwrap();
        // Longer than the bound: followed as far as the bound, and never a failure.
        for index in 0..12 {
            std::os::unix::fs::symlink(
                format!("long{}", index + 1),
                base.join(format!("other/long{index}")),
            )
            .unwrap();
        }
        let mut config = protected_config(&base);
        config.secret_slots = vec![
            SecretSlot {
                name: "token".to_owned(),
                path: source.clone(),
            },
            SecretSlot {
                name: "long".to_owned(),
                path: base.join("other/long0"),
            },
        ];
        let private = private_paths(&config);
        assert!(meets_file(&private, &source), "the entry as written");
        assert!(meets_file(&private, &base.join("other/next")));
        assert!(meets_file(&private, &base.join("cache/slots/token")));
        assert!(meets_root(&private, &base.join("cache/slots")));
        assert!(!meets_file(&private, &base.join("cache/slots/other")));
        assert!(meets_file(&private, &base.join("other/long0")));
        assert!(meets_file(&private, &base.join("other/long8")));
        assert!(!meets_file(&private, &base.join("other/long12")));
    }

    /// Decision 6: an entry that cannot be resolved at an admission is compared as written only,
    /// and the admission does not fail for it.
    #[test]
    fn a_private_path_that_cannot_be_resolved_is_compared_as_written() {
        let (_directory, base) = writable_root_tree();
        std::os::unix::fs::symlink("loop", base.join("other/loop")).unwrap();
        let source = base.join("other/loop/token");
        assert!(
            resolved_prefix(&source).is_err(),
            "the fixture entry resolves"
        );
        let mut config = protected_config(&base);
        config.secret_slots = vec![SecretSlot {
            name: "token".to_owned(),
            path: source.clone(),
        }];
        let private = private_paths(&config);
        assert!(meets_file(&private, &source));
        assert!(meets_root(&private, &base.join("other/loop")));
        assert!(meets_root(&private, &base.join("other")));
        assert!(!meets_root(&private, &base.join("cache")));
        // The entries that do resolve are still compared in both forms.
        assert!(meets_root(&private, &base.join("state")));
    }

    /// A relative entry is compared as the absolute path it names, and a path the configuration
    /// leaves empty (the workspace root beside the Kubernetes driver) names nothing.
    #[test]
    fn the_read_set_makes_a_relative_entry_absolute_and_skips_an_empty_one() {
        let (_directory, base) = writable_root_tree();
        let mut config = protected_config(&base);
        config.driver = DriverSelection::Kubernetes {
            config: base.join("other/kubeconfig.json"),
        };
        config.workspaces = PathBuf::new();
        config.socket = PathBuf::from("relative-run/api.sock");
        let private = private_paths(&config);
        let current = std::env::current_dir().unwrap();
        assert!(meets_file(&private, &current.join("relative-run/api.sock")));
        assert!(meets_root(&private, &current.join("relative-run")));
        assert!(!meets_root(&private, &current.join("src")));
        assert!(!meets_root(&private, &base.join("workspaces")));
        assert!(meets_root(&private, &base.join("state")));
        // The namespace driver's kubeconfig is a credential file of the daemon's.
        assert!(meets_file(&private, &base.join("other/kubeconfig.json")));
        assert!(
            PrivateHostPaths::of(&DaemonConfig::minimum(
                "s.sock",
                "state.db",
                "ws",
                "d",
                vec![1]
            ))
            .is_err(),
            "a state path with no parent directory has no state directory"
        );
    }

    #[test]
    fn writable_roots_move_the_configuration_generation_only_when_declared() {
        let base = DaemonConfig::minimum("/srv/s.sock", "/srv/state/s.db", "/srv/ws", "d", vec![1]);
        let mut declared = base.clone();
        declared.writable_roots = vec![writable_root("cache", "/srv/cache")];
        let mut moved = base.clone();
        moved.writable_roots = vec![writable_root("cache", "/srv/elsewhere")];
        let mut renamed = base.clone();
        renamed.writable_roots = vec![writable_root("tools", "/srv/cache")];
        let generations = [&base, &declared, &moved, &renamed].map(configuration_generation);
        assert_eq!(
            generations.iter().collect::<BTreeSet<_>>().len(),
            4,
            "{generations:?}"
        );
    }

    /// `story:aperture-state-outside-workspace-root`: the daemon keeps aperture run state in its
    /// own owner-private state directory, keyed by its state identity, not in the workspace root.
    #[test]
    fn aperture_state_lives_beside_the_durable_state_not_in_the_workspace_root() {
        let state = Path::new("/srv/substrate/state/state.db");
        let root = aperture_state_root(state);
        assert_eq!(root, Path::new("/srv/substrate/state/state.apertures"));
        assert_eq!(root.parent(), state.parent());
        assert_ne!(
            aperture_state_root(Path::new("/srv/substrate/state/other.db")),
            root,
            "two state identities in one directory share aperture state"
        );
    }

    /// The production unix accept-and-serve loop, over a route that upgrades to a WebSocket and
    /// keeps its socket open the way a session attachment does.
    ///
    /// The route takes a slot from `stream_slots` before it answers `101` and refuses `429` when
    /// none is free, as every served stream family does with its own cap (ADR 0042), so a case can
    /// observe both budgets: the transport's and the stream's.
    async fn serve_attachable_unix_listener(
        listener: UnixListener,
        allowed: BTreeSet<u32>,
        limits: Arc<ConnectionLimits>,
        policy: UnixTransportPolicy,
        stream_slots: Arc<Semaphore>,
    ) {
        loop {
            let AcceptedConnection { stream, permit, .. } =
                accept_authorized(&listener, &allowed, &limits, policy.accept_retry_delay).await;
            let stream_slots = Arc::clone(&stream_slots);
            let service = Router::new().route(
                "/attach",
                axum::routing::get(
                    |transport: Option<Extension<TransportPermit>>,
                     upgrade: axum::extract::ws::WebSocketUpgrade| async move {
                        // The stream's own admission, taken before the `101` as every served
                        // stream takes its permit in the handler.
                        let Ok(stream_slot) = stream_slots.try_acquire_owned() else {
                            return StatusCode::TOO_MANY_REQUESTS.into_response();
                        };
                        let stream_slot = FixtureStreamSlot(stream_slot);
                        // The hand-over the three production routes make, made here too: the
                        // admission this connection was accepted under is taken out of the request,
                        // moved into the upgraded task and handed to the stream slot there, so what
                        // this fixture measures is the production mechanism rather than one written
                        // for the test.
                        let transport_admission = transport.map(|Extension(permit)| permit);
                        // Bounded like every served upgrade, so the crate-wide check in
                        // `app::metrics::tests::every_websocket_upgrade_declares_its_frame_message_and_lifetime_bounds`
                        // holds for fixtures too. It reads `src/` recursively and does not know a
                        // test harness from a route, which is the strict reading and the right
                        // one: a fixture that may run unbounded is a fixture that does not
                        // resemble the thing it stands in for.
                        upgrade
                            .max_frame_size(1_024)
                            .max_message_size(1_024)
                            .on_upgrade(move |mut socket| async move {
                                // A fixture carries a lifetime for the same reason a route does:
                                // the crate-wide check reads `src/` recursively and cannot tell a
                                // harness from a served route. A fixture allowed to run unbounded
                                // does not resemble the thing it stands in for.
                                struct FixturePolicy {
                                    lifetime: std::time::Duration,
                                }
                                hand_over_transport(transport_admission, &stream_slot);
                                let _stream_slot = stream_slot;
                                let policy = FixturePolicy {
                                    lifetime: std::time::Duration::from_secs(30),
                                };
                                let _ = tokio::time::timeout(policy.lifetime, async move {
                                    // One frame proves the upgraded socket is live; it then stays
                                    // open.
                                    let _ =
                                        socket.send(axum::extract::ws::Message::from("live")).await;
                                    while socket.recv().await.is_some() {}
                                })
                                .await;
                            })
                            .into_response()
                    },
                ),
            );
            tokio::spawn(async move {
                let io = TokioIo::new(stream);
                let connection = http1_builder(policy)
                    .serve_connection(
                        io,
                        TowerToHyperService::new(admitted_service(&permit, service)),
                    )
                    .with_upgrades();
                let _ = enforce_connection_lifetime(permit, policy.connection_lifetime, connection)
                    .await;
            });
        }
    }

    /// The fixture route's stream permit: a slot of the stream cap the listener was given.
    struct FixtureStreamSlot(#[allow(dead_code)] OwnedSemaphorePermit);

    impl StreamSlot for FixtureStreamSlot {}

    /// What one plain HTTP request on a brand new connection is answered with, or `None` when the
    /// daemon served nothing at all.
    ///
    /// A connection refused at capacity is dropped by `accept_authorized` before anything reads
    /// it, which the kernel reports to the client as an orderly end of file or as a reset,
    /// depending on whether the client's request bytes were still queued. Both are the same
    /// observation — nothing was served — and neither is confusable with the bytes of a response.
    async fn ask_over_a_new_connection(
        socket_path: &Path,
        deadline: std::time::Duration,
    ) -> Option<String> {
        let mut stream = UnixStream::connect(socket_path)
            .await
            .expect("connect a client");
        stream
            .write_all(b"GET /attach HTTP/1.1\r\nHost: localhost\r\n\r\n")
            .await
            .expect("send a plain request");
        let mut served = [0_u8; 128];
        match tokio::time::timeout(deadline, stream.read(&mut served))
            .await
            .expect("the connection is refused or served within the deadline")
        {
            Ok(0) => None,
            Ok(read) => Some(String::from_utf8_lossy(&served[..read]).into_owned()),
            Err(error) if error.kind() == io::ErrorKind::ConnectionReset => None,
            Err(error) => panic!("read the connection: {error}"),
        }
    }

    /// The response head an upgrade request on a brand new connection is answered with, and the
    /// connection, or `None` when the daemon served nothing at all (refused at accept, as
    /// `ask_over_a_new_connection` describes).
    async fn upgrade_over_a_new_connection(
        socket_path: &Path,
        deadline: std::time::Duration,
    ) -> Option<(String, UnixStream)> {
        let mut stream = UnixStream::connect(socket_path)
            .await
            .expect("connect the upgrading client");
        stream
            .write_all(
                format!(
                    "GET /attach HTTP/1.1\r\n\
                     Host: localhost\r\n\
                     Connection: Upgrade\r\n\
                     Upgrade: websocket\r\n\
                     Sec-WebSocket-Version: 13\r\n\
                     Sec-WebSocket-Key: {HANDSHAKE_KEY}\r\n\r\n"
                )
                .as_bytes(),
            )
            .await
            .ok()?;
        let mut head = Vec::new();
        let mut byte = [0_u8; 1];
        while !head.ends_with(b"\r\n\r\n") {
            assert!(head.len() < 4_096, "bounded response head");
            match tokio::time::timeout(deadline, stream.read_exact(&mut byte))
                .await
                .expect("the connection is refused or served within the deadline")
            {
                Ok(_) => head.push(byte[0]),
                Err(error)
                    if head.is_empty()
                        && matches!(
                            error.kind(),
                            io::ErrorKind::UnexpectedEof | io::ErrorKind::ConnectionReset
                        ) =>
                {
                    return None;
                }
                Err(error) => panic!("read the response head: {error}"),
            }
        }
        Some((
            String::from_utf8(head).expect("utf-8 response head"),
            stream,
        ))
    }

    /// The first upgrade answer on a new connection, polled past refusals at accept: a plain
    /// connection that just ended may still hold its transport slot until the server observes the
    /// closed peer.
    async fn upgrade_when_admitted(
        socket_path: &Path,
        deadline: std::time::Duration,
    ) -> (String, UnixStream) {
        for _ in 0..100 {
            if let Some(answer) = upgrade_over_a_new_connection(socket_path, deadline).await {
                return answer;
            }
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        }
        panic!("no upgrade request was admitted at the transport within two seconds");
    }

    /// **An upgraded connection hands its transport slot to its stream** (ADR 0042, decisions 1
    /// and 2). hyper resolves an upgradeable connection future when it hands the socket to the
    /// upgrade, and from then on the socket is counted by its stream's cap, not the transport's.
    ///
    /// Measured here rather than inferred, in three steps, with the per-uid transport budget and
    /// the fixture route's stream cap both set to one:
    ///
    /// 1. with an upgraded socket provably still serving, the next plain connection from that uid
    ///    is served — the transport slot came back at the upgrade;
    /// 2. a second upgrade from that uid is admitted at the transport and refused `429` by the
    ///    stream cap — the upgraded socket is still counted, by the stream's budget;
    /// 3. once the upgraded socket ends, a new upgrade from the same uid is `101` again — the
    ///    stream slot is held for the socket's life rather than leaked for the process's.
    ///
    /// This case was `an_upgraded_websocket_keeps_its_per_uid_connection_permit`, which asserted
    /// that finding 4's socket kept the transport slot for the stream's lifetime
    /// (`story:upgraded-connections-keep-their-permit`). ADR 0042 moves what counts it; step 2 is
    /// finding 4's guarantee in its new form, so the socket is never counted by neither budget.
    #[tokio::test]
    async fn an_upgraded_websocket_hands_its_per_uid_connection_permit_to_its_stream() {
        const DEADLINE: std::time::Duration = std::time::Duration::from_secs(2);

        let directory = crate::test_unix_socket::tempdir("substrate.sock");
        let socket_path = directory.path().join("substrate.sock");
        let listener = UnixListener::bind(&socket_path).expect("bind unix socket");
        let uid = std::fs::metadata(&socket_path)
            .expect("socket metadata")
            .uid();
        let allowed = BTreeSet::from([uid]);
        // An upgrade needs HTTP/1.1 keep-alive semantics, exactly as the production policy states.
        let policy = UnixTransportPolicy {
            keep_alive: true,
            ..test_policy(4, 1)
        };
        let limits = Arc::new(ConnectionLimits::new(&allowed, policy));

        let _server = tokio::spawn(serve_attachable_unix_listener(
            listener,
            allowed,
            Arc::clone(&limits),
            policy,
            Arc::new(Semaphore::new(1)),
        ));

        let (head, mut upgrading) = upgrade_over_a_new_connection(&socket_path, DEADLINE)
            .await
            .expect("the first connection is admitted");
        assert!(
            head.starts_with("HTTP/1.1 101 "),
            "the websocket upgrade succeeded: {head}"
        );
        let mut frame = [0_u8; 6];
        tokio::time::timeout(DEADLINE, upgrading.read_exact(&mut frame))
            .await
            .expect("the upgraded socket sends its first frame")
            .expect("read the first frame");
        assert_eq!(
            &frame, b"\x81\x04live",
            "the upgraded socket is serving after the handshake"
        );

        // 1. The transport slot came back at the upgrade: the hand-over runs before the first
        // frame, so the only per-uid slot is free while the upgraded socket still serves.
        let served = ask_over_a_new_connection(&socket_path, DEADLINE).await;
        assert!(
            served
                .as_deref()
                .is_some_and(|answer| answer.starts_with("HTTP/1.1 ")),
            "the upgraded socket still holds the only per-uid transport slot, so a second \
             connection from that uid was refused at accept; ADR 0042 hands it to the stream at \
             the upgrade. It answered: {served:?}"
        );

        // 2. Still counted, by the stream's cap.
        let (refused, refused_stream) = upgrade_when_admitted(&socket_path, DEADLINE).await;
        assert!(
            refused.starts_with("HTTP/1.1 429 "),
            "the upgraded socket holds the only stream slot, so a second upgrade must be refused \
             by the stream cap: {refused}"
        );
        drop(refused_stream);

        // 3. Held for the socket's life, not leaked: when the upgraded socket ends, a new upgrade
        // from the same uid is served again. Polled, because the upgraded task returns its stream
        // slot when it observes the closed peer rather than when the peer closes.
        drop(upgrading);
        let mut answer = String::new();
        for _ in 0..100 {
            let (head, again) = upgrade_when_admitted(&socket_path, DEADLINE).await;
            answer = head;
            if answer.starts_with("HTTP/1.1 101 ") {
                drop(again);
                break;
            }
            drop(again);
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        }
        assert!(
            answer.starts_with("HTTP/1.1 101 "),
            "the ended upgraded socket returns its stream slot, so the same uid upgrades again; \
             it answered: {answer}"
        );
    }

    // Adversary case: the state directory and the workspace root behind a linked ancestor are private at their real place, by component.
    #[test]
    fn adversary_private_directories_behind_a_linked_ancestor_are_met_at_their_real_place() {
        let (_directory, base) = writable_root_tree();
        for child in ["state", "workspaces"] {
            std::fs::create_dir_all(base.join("cache/real").join(child)).unwrap();
        }
        std::os::unix::fs::symlink(base.join("cache/real"), base.join("other/daemon")).unwrap();
        let private = private_paths(&DaemonConfig::minimum(
            base.join("other/api.sock"),
            base.join("other/daemon/state/state.db"),
            base.join("other/daemon/workspaces"),
            "d",
            vec![1],
        ));
        assert!(meets_file(
            &private,
            &base.join("cache/real/state/state.db")
        ));
        assert!(meets_file(
            &private,
            &base.join("cache/real/state/state.processes/log")
        ));
        assert!(meets_root(
            &private,
            &base.join("cache/real/workspaces/one")
        ));
        assert!(meets_root(&private, &base.join("cache/real")));
        assert!(meets_root(&private, &base.join("cache")));
        for clear in [
            "cache/real/state-tools",
            "cache/real/stat",
            "cache/real/workspaces2",
            "cache/tools",
        ] {
            let path = base.join(clear);
            assert!(!meets_root(&private, &path), "{clear} as a root");
            assert!(!meets_file(&private, &path), "{clear} as a file");
        }
    }

    // Adversary case: an entry written with `..`, `.`, a doubled or a trailing slash is private at the place it names.
    #[test]
    fn adversary_an_entry_written_in_an_unusual_form_is_met_at_the_place_it_names() {
        let (_directory, base) = writable_root_tree();
        let text = base.to_str().unwrap();
        let private = private_paths(&DaemonConfig::minimum(
            format!("{text}/other/../other//api.sock"),
            format!("{text}/cache/..//state/./state.db"),
            format!("/{text}/workspaces/./"),
            "d",
            vec![1],
        ));
        assert!(meets_file(&private, &base.join("other/api.sock")));
        assert!(meets_root(&private, &base.join("other")));
        assert!(meets_file(&private, &base.join("state/state.db")));
        assert!(meets_root(&private, &base.join("state")));
        assert!(meets_root(&private, &base.join("workspaces")));
        assert!(meets_file(&private, &base.join("workspaces/inner/file")));
        assert!(meets_root(&private, &base));
        assert!(!meets_file(&private, &base.join("cache/tool")));
        assert!(!meets_root(&private, &base.join("cache/tools")));
    }

    // Adversary case: a directory that an entry's text only passes through with `..` holds nothing private and is not refused.
    #[test]
    fn adversary_a_directory_an_entry_only_passes_through_with_dot_dot_is_clear() {
        let (_directory, base) = writable_root_tree();
        let text = base.to_str().unwrap();
        let private = private_paths(&DaemonConfig::minimum(
            base.join("other/api.sock"),
            format!("{text}/cache/../state/state.db"),
            base.join("workspaces"),
            "d",
            vec![1],
        ));
        assert!(meets_root(&private, &base.join("state")));
        assert!(
            !meets_root(&private, &base.join("cache")),
            "the state directory is not in this directory"
        );
    }

    // Adversary case: a slot source reached through a re-pointed directory link is private at the new place before the file is written there.
    #[test]
    fn adversary_a_private_file_behind_a_repointed_directory_link_is_met_before_it_is_written() {
        let (_directory, base) = writable_root_tree();
        for version in ["first", "second"] {
            std::fs::create_dir(base.join("cache").join(version)).unwrap();
        }
        std::fs::write(base.join("cache/first/token"), "x").unwrap();
        let current = base.join("other/current");
        std::os::unix::fs::symlink(base.join("cache/first"), &current).unwrap();
        let mut config = protected_config(&base);
        config.secret_slots = vec![SecretSlot {
            name: "token".to_owned(),
            path: current.join("token"),
        }];
        let private = private_paths(&config);
        assert!(meets_file(&private, &base.join("cache/first/token")));
        std::fs::remove_file(&current).unwrap();
        std::os::unix::fs::symlink(base.join("cache/second"), &current).unwrap();
        assert!(meets_file(&private, &base.join("cache/second/token")));
        assert!(meets_root(&private, &base.join("cache/second")));
        assert!(meets_file(&private, &current.join("token")));
    }

    // Adversary case: a slot source that is a link to a file not written yet keeps the place the link names private.
    #[test]
    fn adversary_a_private_link_whose_target_is_not_written_yet_keeps_the_named_place_private() {
        let (_directory, base) = writable_root_tree();
        std::fs::create_dir(base.join("cache/slots")).unwrap();
        let source = base.join("other/token");
        std::os::unix::fs::symlink(base.join("cache/slots/token"), &source).unwrap();
        let mut config = protected_config(&base);
        config.secret_slots = vec![SecretSlot {
            name: "token".to_owned(),
            path: source.clone(),
        }];
        let private = private_paths(&config);
        assert!(meets_file(&private, &source), "the entry as written");
        assert!(
            meets_file(&private, &base.join("cache/slots/token")),
            "the file the link names"
        );
        assert!(
            meets_root(&private, &base.join("cache/slots")),
            "the directory the file is written into"
        );
    }

    // Adversary case: an entry whose bytes are not UTF-8 is compared by component without a panic.
    #[test]
    fn adversary_an_entry_that_is_not_utf8_is_compared_by_component() {
        use std::os::unix::ffi::OsStrExt as _;
        let (_directory, base) = writable_root_tree();
        let mut config = protected_config(&base);
        config.secret_slots = vec![SecretSlot {
            name: "token".to_owned(),
            path: base
                .join("cache")
                .join(std::ffi::OsStr::from_bytes(b"sl\xffts"))
                .join("token"),
        }];
        let private = private_paths(&config);
        assert!(meets_root(&private, &base.join("cache")));
        assert!(!meets_root(&private, &base.join("cache/slots")));
        assert!(!meets_file(&private, &base.join("cache/slots/token")));
    }

    // Adversary case: sixty-four slot sources are resolved for one admission and every one is still met.
    #[test]
    fn adversary_many_private_entries_are_all_compared_at_one_admission() {
        let (_directory, base) = writable_root_tree();
        std::fs::create_dir(base.join("cache/slots")).unwrap();
        let mut config = protected_config(&base);
        config.secret_slots = (0..64)
            .map(|index| SecretSlot {
                name: format!("slot{index}"),
                path: base.join(format!("cache/slots/slot{index}")),
            })
            .collect();
        let private = private_paths(&config);
        for index in 0..64 {
            assert!(meets_file(
                &private,
                &base.join(format!("cache/slots/slot{index}"))
            ));
        }
        assert!(!meets_file(&private, &base.join("cache/slots/slot64")));
        assert!(meets_root(&private, &base.join("cache/slots")));
    }
}
