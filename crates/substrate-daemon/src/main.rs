#![forbid(unsafe_code)]

use std::net::SocketAddr;
use std::path::PathBuf;

use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD as BASE64URL;
use clap::Parser;
use substrate_daemon::{
    DaemonConfig, DelegatedContextKey, DriverSelection, EgressAperture, GitSourceConfig,
    HostedIdentityConfig, LocalEndpointConfig, OpsListenerConfig, SecretSlot, TcpDaemonConfig,
    TlsDaemonConfig, WritableRootConfig, serve,
};
use tracing_subscriber::EnvFilter;

/// Parses one `--secret-slot name=path`.
///
/// Splits at the **first** `=`, so a path may contain one. The name shape is the wire's own rule,
/// not a second copy of it.
fn parse_secret_slot(value: &str) -> Result<SecretSlot, String> {
    let (name, path) = value
        .split_once('=')
        .ok_or_else(|| "a secret slot is declared as name=path".to_owned())?;
    if !substrate_wire::valid_secret_slot_name(name) {
        return Err("a secret slot name must match [a-z][a-z0-9_]{0,63}".to_owned());
    }
    if path.is_empty() {
        return Err(format!("secret slot {name} declares no file"));
    }
    Ok(SecretSlot {
        name: name.to_owned(),
        path: PathBuf::from(path),
    })
}

/// Parses one `--writable-root name=path` (ADR 0038 kind 1).
///
/// Splits at the **first** `=`, so a path may contain one. The name shape is the wire's own
/// root-name rule. Whether the path is a directory this daemon may bind is `serve`'s startup check.
fn parse_writable_root(value: &str) -> Result<WritableRootConfig, String> {
    let (name, path) = value
        .split_once('=')
        .ok_or_else(|| "a writable root is declared as name=path".to_owned())?;
    if !substrate_wire::is_root_name(name) {
        return Err(format!(
            "writable root name {name:?} must be 1 to {} bytes of [A-Za-z0-9_-], not starting with -",
            substrate_wire::MAX_ROOT_NAME_BYTES
        ));
    }
    if path.is_empty() {
        return Err(format!("writable root {name} declares no path"));
    }
    Ok(WritableRootConfig {
        name: name.to_owned(),
        path: PathBuf::from(path),
    })
}

fn parse_git_source(value: &str) -> Result<GitSourceConfig, String> {
    let (name, base_url) = value
        .split_once('=')
        .ok_or_else(|| "a Git source is declared as name=https://origin/path-prefix".to_owned())?;
    if name.is_empty()
        || name.len() > 64
        || !name
            .bytes()
            .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'_')
        || !base_url.starts_with("https://")
        || !base_url.ends_with('/')
    {
        return Err(
            "a Git source must have a lowercase name and segment-bounded HTTPS URL prefix ending in /"
                .to_owned(),
        );
    }
    Ok(GitSourceConfig {
        name: name.to_owned(),
        base_url: base_url.to_owned(),
    })
}

/// A decimal byte count with an optional **binary** suffix: `1048576`, `512KiB`, `64MiB`, `2GiB`.
///
/// Never a decimal-power unit. `MB` means 1,000,000 bytes to a disk vendor and 1,048,576 to most
/// of the people who would write it in a configuration file, and a bound that means two things is
/// an operator error waiting to happen — so `1MB` is refused rather than guessed at (ADR 0014).
fn parse_byte_ceiling(value: &str) -> Result<u64, String> {
    let (digits, scale) = [
        ("KiB", 1_u64 << 10),
        ("MiB", 1 << 20),
        ("GiB", 1 << 30),
        ("TiB", 1 << 40),
    ]
    .into_iter()
    .find_map(|(suffix, scale)| value.strip_suffix(suffix).map(|digits| (digits, scale)))
    .unwrap_or((value, 1));
    if digits.is_empty() || !digits.bytes().all(|byte| byte.is_ascii_digit()) {
        return Err(
            "a byte ceiling is a decimal count with an optional KiB/MiB/GiB/TiB suffix".to_owned(),
        );
    }
    let count: u64 = digits
        .parse()
        .map_err(|_| "a byte ceiling is out of range".to_owned())?;
    let bytes = count
        .checked_mul(scale)
        .ok_or_else(|| "a byte ceiling is out of range".to_owned())?;
    if bytes == 0 {
        return Err("a byte ceiling of zero passes nothing".to_owned());
    }
    Ok(bytes)
}

fn parse_project_quota_ids(value: &str) -> Result<(u32, u32), String> {
    let (start, end) = value
        .split_once('-')
        .ok_or_else(|| "a project quota range is START-END".to_owned())?;
    let start = start
        .parse::<u32>()
        .map_err(|_| "a project quota range has an invalid start".to_owned())?;
    let end = end
        .parse::<u32>()
        .map_err(|_| "a project quota range has an invalid end".to_owned())?;
    if start == 0 || start > end || u64::from(end - start) + 1 < 128 {
        return Err("a project quota range must contain at least 128 nonzero ids".to_owned());
    }
    Ok((start, end))
}

/// Parses one `--egress-aperture name=host:port/tcp[/max=<size>]`.
///
/// The protocol suffix is required and is `tcp`, so a later slice that serves another one does not
/// silently reinterpret a declaration written today (design 10 § 9 decision 3). The ceiling is a
/// second term in the same place, and an **unrecognised term is a startup error rather than an
/// ignored one** — a term the daemon reads past would give back exactly the silent
/// reinterpretation `/tcp` exists to prevent (ADR 0014). A comma cannot be the separator: it
/// splits repeated declarations at `value_delimiter` below.
fn parse_egress_aperture(value: &str) -> Result<EgressAperture, String> {
    let (name, declaration) = value.split_once('=').ok_or_else(|| {
        "an egress aperture is declared as name=host:port/tcp[/max=<size>]".to_owned()
    })?;
    if !substrate_wire::valid_aperture_name(name) {
        return Err("an egress aperture name must match [a-z][a-z0-9_]{0,63}".to_owned());
    }
    let mut terms = declaration.split('/');
    let destination = terms.next().unwrap_or_default();
    if terms.next() != Some("tcp") {
        return Err(format!(
            "egress aperture {name} must declare a /tcp destination"
        ));
    }
    let mut max_bytes = None;
    for term in terms {
        let ceiling = term.strip_prefix("max=").ok_or_else(|| {
            format!("egress aperture {name} declares an unrecognised term /{term}")
        })?;
        if max_bytes.is_some() {
            return Err(format!(
                "egress aperture {name} declares more than one byte ceiling"
            ));
        }
        max_bytes = Some(
            parse_byte_ceiling(ceiling)
                .map_err(|reason| format!("egress aperture {name}: {reason}"))?,
        );
    }
    let (host, port) = destination
        .rsplit_once(':')
        .ok_or_else(|| format!("egress aperture {name} must declare host:port"))?;
    if host.is_empty() {
        return Err(format!("egress aperture {name} declares no host"));
    }
    let port: u16 = port
        .parse()
        .map_err(|_| format!("egress aperture {name} declares no usable port"))?;
    if port == 0 {
        return Err(format!("egress aperture {name} declares no usable port"));
    }
    Ok(EgressAperture {
        name: name.to_owned(),
        host: host.to_owned(),
        port,
        max_bytes,
    })
}

/// Parses one `--local-endpoint name=port:directory` (ADR 0054 decision 1).
///
/// The name is an aperture name and shares their name space; the port is the one its listener
/// takes inside a run; the directory is the host directory of Unix sockets, absolute. Whether the
/// directory may be used is decided where it is opened, at startup.
fn parse_local_endpoint(value: &str) -> Result<LocalEndpointConfig, String> {
    let (name, declaration) = value
        .split_once('=')
        .ok_or_else(|| "a local endpoint is declared as name=port:directory".to_owned())?;
    if !substrate_wire::valid_aperture_name(name) {
        return Err("a local endpoint name must match [a-z][a-z0-9_]{0,63}".to_owned());
    }
    let (port, directory) = declaration
        .split_once(':')
        .ok_or_else(|| format!("local endpoint {name} must declare port:directory"))?;
    let port: u16 = port
        .parse()
        .map_err(|_| format!("local endpoint {name} declares no usable port"))?;
    if port == 0 {
        return Err(format!("local endpoint {name} declares no usable port"));
    }
    let directory = PathBuf::from(directory);
    if !directory.is_absolute() {
        return Err(format!(
            "local endpoint {name} must name an absolute directory"
        ));
    }
    Ok(LocalEndpointConfig {
        name: name.to_owned(),
        port,
        directory,
    })
}

/// Parses one `--delegated-context-key kid=issuer=base64url-ed25519-public-key`.
///
/// Public material only. Substrate mints no delegated context, so there is no shape of this flag
/// that takes a seed or a signing key, and which service signs is exactly this declaration
/// (ADR 0011). The key is base64url without padding, so the value carries no `=` of its own and the
/// two splits are unambiguous.
fn parse_delegated_context_key(value: &str) -> Result<DelegatedContextKey, String> {
    let (kid, rest) = value.split_once('=').ok_or_else(|| {
        "a delegated-context key is declared as kid=issuer=base64url-public-key".to_owned()
    })?;
    let (issuer, encoded) = rest.split_once('=').ok_or_else(|| {
        "a delegated-context key is declared as kid=issuer=base64url-public-key".to_owned()
    })?;
    if kid.is_empty() || kid.len() > 128 {
        return Err("a delegated-context key id must be 1..=128 bytes".to_owned());
    }
    if issuer.is_empty() || issuer.len() > 512 {
        return Err(format!("delegated-context key {kid} declares no issuer"));
    }
    let raw = BASE64URL
        .decode(encoded)
        .map_err(|_| format!("delegated-context key {kid} is not unpadded base64url"))?;
    let public_key: [u8; 32] = raw
        .try_into()
        .map_err(|_| format!("delegated-context key {kid} is not a 32-byte Ed25519 key"))?;
    Ok(DelegatedContextKey {
        kid: kid.to_owned(),
        issuer: issuer.to_owned(),
        public_key,
    })
}

#[derive(Debug, Parser)]
#[allow(
    clippy::struct_excessive_bools,
    reason = "independent clap switches are intentionally represented as boolean flags"
)]
#[command(
    name = "substrate-daemon",
    version,
    about = "b10x minimum substrate host"
)]
struct Arguments {
    #[arg(long, env = "SUBSTRATE_SOCKET")]
    socket: PathBuf,

    #[arg(long, env = "SUBSTRATE_STATE")]
    state: PathBuf,

    /// The driver this daemon opens (design 34 § 3): configuration, never a request.
    #[arg(
        long,
        env = "SUBSTRATE_DRIVER",
        value_enum,
        default_value_t = DriverChoice::Host
    )]
    driver: DriverChoice,

    /// Design 28's self-contained JSON kubeconfig carrying the `b10x-substrate/namespace-driver`
    /// extension. Required with `--driver kubernetes` and refused with `host`; no other cluster
    /// configuration is ever read. Every host-only flag conflicts with it.
    #[arg(
        long,
        env = "SUBSTRATE_KUBERNETES_CONFIG",
        value_name = "PATH",
        required_if_eq("driver", "kubernetes"),
        conflicts_with_all = [
            "workspaces",
            "cgroup_root",
            "bubblewrap",
            "project_quota_ids",
            "exec_cpu_cores",
            "tmp_bytes",
            "git_sources",
            "secret_slots",
            "egress_apertures",
            "local_endpoints",
            "writable_roots",
            "ca_bundle",
            "exec_gate",
            "image_store",
            "image_store_bytes",
        ]
    )]
    kubernetes_config: Option<PathBuf>,

    #[arg(
        long,
        env = "SUBSTRATE_WORKSPACES",
        required_unless_present = "kubernetes_config"
    )]
    workspaces: Option<PathBuf>,

    #[arg(long, env = "SUBSTRATE_DEPLOYMENT")]
    deployment: String,

    #[arg(long = "allow-uid", env = "SUBSTRATE_ALLOW_UID", value_delimiter = ',')]
    allow_uids: Vec<u32>,

    /// Permit authorized clients to select live terminal delivery without durable capture.
    #[arg(long, env = "SUBSTRATE_ALLOW_UNRECORDED_SESSIONS")]
    allow_unrecorded_sessions: bool,

    #[arg(long, env = "SUBSTRATE_CGROUP_ROOT")]
    cgroup_root: Option<PathBuf>,

    /// Inclusive project-id range reserved exclusively for Substrate storage quotas.
    #[arg(
        long,
        env = "SUBSTRATE_PROJECT_QUOTA_IDS",
        value_name = "START-END",
        value_parser = parse_project_quota_ids
    )]
    project_quota_ids: Option<(u32, u32)>,

    /// Ceiling on one exec's CPU bandwidth, in whole cores.
    ///
    /// An exec's CPU quota is still derived from its declared CPU time over its timeout; this caps
    /// it. 0, or more cores than this process may run on, refuses startup.
    #[arg(
        long,
        env = "SUBSTRATE_EXEC_CPU_CORES",
        value_name = "N",
        default_value_t = 1
    )]
    exec_cpu_cores: u32,

    /// The size of every confined run's `/tmp`, in bytes (ADR 0049).
    ///
    /// Absent keeps the kernel's tmpfs default, half the RAM. Under one MiB, or with a bubblewrap
    /// that does not take `--size`, refuses startup.
    #[arg(long, env = "SUBSTRATE_TMP_BYTES", value_name = "BYTES")]
    tmp_bytes: Option<u64>,

    /// Declare a read-only Git source as `name=https://origin/path-prefix/` (repeatable).
    #[arg(
        long = "git-source",
        env = "SUBSTRATE_GIT_SOURCE",
        value_name = "NAME=HTTPS_URL_PREFIX",
        value_delimiter = ',',
        value_parser = parse_git_source
    )]
    git_sources: Vec<GitSourceConfig>,

    #[arg(long, default_value = "/usr/bin/bwrap")]
    bubblewrap: PathBuf,

    #[arg(long, default_value_t = 10_000)]
    event_retention: u64,

    /// Stop this managed child when its parent's stdin pipe closes.
    #[arg(long, hide = true)]
    exit_on_stdin_close: bool,

    /// Declare a secret slot as `name=path` (repeatable). ADR 0012.
    ///
    /// The path never leaves this process: it is not a capability fact, not an event field and not
    /// an error message. Rotating the file behind a declared name needs no restart and invalidates
    /// no admitted operation.
    #[arg(
        long = "secret-slot",
        env = "SUBSTRATE_SECRET_SLOT",
        value_name = "NAME=PATH",
        value_delimiter = ',',
        value_parser = parse_secret_slot
    )]
    secret_slots: Vec<SecretSlot>,

    /// Declare an egress aperture as `name=host:port/tcp[/max=<size>]` (repeatable).
    /// ADR 0013, ADR 0014.
    ///
    /// This is where reach is decided, and now how much of it. A request may name one of these and
    /// may never carry a destination or a ceiling; the host is resolved once, here, and pinned for
    /// this process's lifetime. The optional ceiling bounds `to_destination + from_destination` for
    /// one run, and an aperture declared without it passes what it always passed.
    #[arg(
        long = "egress-aperture",
        env = "SUBSTRATE_EGRESS_APERTURE",
        value_name = "NAME=HOST:PORT/tcp[/max=SIZE]",
        value_delimiter = ',',
        value_parser = parse_egress_aperture
    )]
    egress_apertures: Vec<EgressAperture>,

    /// Declare a local endpoint as `name=port:directory` (repeatable). ADR 0054.
    ///
    /// An aperture whose connections are relayed to a Unix socket in `directory`: the start's
    /// `sandbox.local_endpoint_key`, else the run id. It shares the egress apertures' names and
    /// their deployment bound. Startup refuses a directory that is not owned by this daemon's user
    /// or is writable by its group or by others; it is opened once and held.
    #[arg(
        long = "local-endpoint",
        env = "SUBSTRATE_LOCAL_ENDPOINT",
        value_name = "NAME=PORT:DIRECTORY",
        value_delimiter = ',',
        value_parser = parse_local_endpoint
    )]
    local_endpoints: Vec<LocalEndpointConfig>,

    /// Declare a writable host root as `name=path` (repeatable). ADR 0038 kind 1.
    ///
    /// The only directories outside the workspace a confined program may write. A start names a
    /// declared root and where to mount it, never a path. Startup refuses, naming the root, a path
    /// that is not absolute and normal, not an existing directory reached through no symlink, not
    /// owned by this daemon's uid, or that lies under or contains the workspace root or the state
    /// directory. Published as `exec.writable-roots.host` only once a probe proves the bind.
    #[arg(
        long = "writable-root",
        env = "SUBSTRATE_WRITABLE_ROOT",
        value_name = "NAME=PATH",
        value_delimiter = ',',
        value_parser = parse_writable_root
    )]
    writable_roots: Vec<WritableRootConfig>,

    /// A certificate bundle a run with an aperture gets a private read-only snapshot of.
    ///
    /// Without it a sandbox has no trust anchor — its only `/etc` is `/etc/alternatives` — so
    /// TLS crosses the aperture intact and fails verification inside. Absent and unverifiable,
    /// never present and unverified.
    #[arg(long, env = "SUBSTRATE_CA_BUNDLE", value_name = "PATH")]
    ca_bundle: Option<PathBuf>,

    /// The statically linked `substrate-exec-gate` helper that holds a run to its executable
    /// lists (design 35, design 37 § 7).
    ///
    /// Absent, no start may name a list. A helper the host driver refuses stops startup; where
    /// a path of the open lies on a file-system type the helper does not serve, the daemon
    /// starts without the lists and its snapshot says why.
    #[arg(long, value_name = "PATH")]
    exec_gate: Option<PathBuf>,

    /// The directory of the image store, which receives root filesystem archives and holds their
    /// unpacked trees (ADR 0055 decision 6).
    ///
    /// Absent, the `image.archive` fact is absent and every image create and every start that
    /// names an image is refused. The directory must be owned by the daemon's uid with no group
    /// or other permission, and empty or a store this daemon made; otherwise the daemon starts
    /// without the fact.
    #[arg(long, value_name = "DIRECTORY")]
    image_store: Option<PathBuf>,

    /// The bytes of unpacked data the image store holds (ADR 0055 decision 6, amendment of
    /// 2026-11-28): every record is charged its own unpacked bytes, or its declared size while
    /// it is received, whether or not another record names the same tree. One subject holds at
    /// most a quarter of it. Beyond either, a create or a complete is `image.store-full`.
    #[arg(
        long,
        value_name = "BYTES",
        default_value_t = substrate_daemon::DEFAULT_IMAGE_STORE_BYTES,
        value_parser = clap::value_parser!(u64).range(1..)
    )]
    image_store_bytes: u64,

    /// Trust a delegated-context signer as `kid=issuer=base64url-public-key` (repeatable). ADR 0011.
    ///
    /// This is the whole of "who signs". Substrate verifies the binding a document declares and
    /// records the grant it names; it never evaluates that grant and never calls the issuer.
    #[arg(
        long = "delegated-context-key",
        env = "SUBSTRATE_DELEGATED_CONTEXT_KEY",
        value_name = "KID=ISSUER=BASE64URL",
        value_delimiter = ',',
        value_parser = parse_delegated_context_key
    )]
    delegated_context_keys: Vec<DelegatedContextKey>,

    /// Refuse an effectful operation that presents no delegated context.
    ///
    /// Requires a trusted key: requiring what cannot be verified refuses every mutation, which
    /// startup rejects rather than serving.
    #[arg(
        long = "require-delegated-context",
        env = "SUBSTRATE_REQUIRE_DELEGATED_CONTEXT",
        requires = "delegated_context_keys"
    )]
    require_delegated_context: bool,

    #[arg(
        long,
        env = "SUBSTRATE_TCP_LISTEN",
        requires_all = ["tcp_bearer_file", "tcp_subject", "tcp_actor", "tcp_private_overlay"]
    )]
    tcp_listen: Option<SocketAddr>,

    #[arg(long, env = "SUBSTRATE_TCP_PATH_PREFIX", requires = "tcp_listen")]
    tcp_path_prefix: Option<String>,

    #[arg(long, env = "SUBSTRATE_TCP_BEARER_FILE", requires = "tcp_listen")]
    tcp_bearer_file: Option<PathBuf>,

    #[arg(long, env = "SUBSTRATE_TCP_SUBJECT", requires = "tcp_listen")]
    tcp_subject: Option<String>,

    #[arg(long, env = "SUBSTRATE_TCP_ACTOR", requires = "tcp_listen")]
    tcp_actor: Option<String>,

    #[arg(long, env = "SUBSTRATE_TCP_PRIVATE_OVERLAY", requires = "tcp_listen")]
    tcp_private_overlay: bool,

    #[arg(long, env = "SUBSTRATE_TCP_DEVELOPMENT_ONLY", requires = "tcp_listen")]
    tcp_development_only: bool,

    /// Bind the production HTTPS/WSS control listener (ADR 0024).
    #[arg(
        long,
        env = "SUBSTRATE_TLS_LISTEN",
        requires_all = [
            "tls_certificate_chain",
            "tls_private_key",
            "hosted_identity_origin",
            "hosted_identity_ca_bundle"
        ],
        conflicts_with = "tcp_listen"
    )]
    tls_listen: Option<SocketAddr>,

    /// PEM certificate chain for the production listener. Reloaded atomically on SIGHUP.
    #[arg(
        long,
        env = "SUBSTRATE_TLS_CERTIFICATE_CHAIN",
        value_name = "PATH",
        requires = "tls_listen"
    )]
    tls_certificate_chain: Option<PathBuf>,

    /// Owner-private PEM private key for the production listener. Reloaded atomically on SIGHUP.
    #[arg(
        long,
        env = "SUBSTRATE_TLS_PRIVATE_KEY",
        value_name = "PATH",
        requires = "tls_listen"
    )]
    tls_private_key: Option<PathBuf>,

    /// Exact HTTPS origin of the Identity authority resolver (ADR 0026).
    #[arg(
        long,
        env = "SUBSTRATE_HOSTED_IDENTITY_ORIGIN",
        requires_all = ["tls_listen", "hosted_identity_ca_bundle"]
    )]
    hosted_identity_origin: Option<String>,

    /// PEM trust roots used only for the hosted Identity origin.
    #[arg(
        long,
        env = "SUBSTRATE_HOSTED_IDENTITY_CA_BUNDLE",
        value_name = "PATH",
        requires_all = ["tls_listen", "hosted_identity_origin"]
    )]
    hosted_identity_ca_bundle: Option<PathBuf>,

    /// Bind the operational listener (ADR 0045): plaintext and unauthenticated, `GET /livez`,
    /// `/readyz` and `/metrics` only. Off unless given; never a control listener's address.
    #[arg(long, env = "SUBSTRATE_OPS_LISTEN")]
    ops_listen: Option<SocketAddr>,

    /// A capability fact readiness requires the startup snapshot to publish. Repeatable.
    #[arg(
        long = "ops-require-fact",
        env = "SUBSTRATE_OPS_REQUIRE_FACT",
        value_name = "FACT",
        value_delimiter = ',',
        requires = "ops_listen"
    )]
    ops_require_facts: Vec<String>,
}

/// The value of `--driver`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, clap::ValueEnum)]
enum DriverChoice {
    Host,
    Kubernetes,
}

impl Arguments {
    /// What clap cannot state: a namespace configuration beside the host driver is refused, never
    /// ignored, so an operator who forgot `--driver kubernetes` hears it at startup.
    fn validated(self) -> Result<Self, clap::Error> {
        if self.driver == DriverChoice::Host && self.kubernetes_config.is_some() {
            return Err(<Self as clap::CommandFactory>::command().error(
                clap::error::ErrorKind::ArgumentConflict,
                "--kubernetes-config is read only with --driver kubernetes",
            ));
        }
        Ok(self)
    }
}

impl From<Arguments> for DaemonConfig {
    fn from(arguments: Arguments) -> Self {
        let driver = match arguments.driver {
            DriverChoice::Host => DriverSelection::Host,
            DriverChoice::Kubernetes => DriverSelection::Kubernetes {
                config: arguments
                    .kubernetes_config
                    .expect("clap requires a configuration with the kubernetes driver"),
            },
        };
        let tcp = arguments.tcp_listen.map(|listen| TcpDaemonConfig {
            listen,
            path_prefix: arguments.tcp_path_prefix.unwrap_or_else(|| "/".to_owned()),
            bearer_file: arguments
                .tcp_bearer_file
                .expect("clap requires a bearer file with TCP"),
            subject: arguments
                .tcp_subject
                .expect("clap requires a subject with TCP"),
            actor: arguments
                .tcp_actor
                .expect("clap requires an actor with TCP"),
            private_overlay: arguments.tcp_private_overlay,
            development_only: arguments.tcp_development_only,
        });
        let tls = arguments.tls_listen.map(|listen| TlsDaemonConfig {
            listen,
            certificate_chain: arguments
                .tls_certificate_chain
                .expect("clap requires a certificate chain with TLS"),
            private_key: arguments
                .tls_private_key
                .expect("clap requires a private key with TLS"),
        });
        let hosted_identity = arguments
            .hosted_identity_origin
            .map(|origin| HostedIdentityConfig {
                origin,
                ca_bundle: arguments
                    .hosted_identity_ca_bundle
                    .expect("clap requires Identity trust roots with its origin"),
            });
        Self {
            socket: arguments.socket,
            state: arguments.state,
            driver,
            workspaces: arguments.workspaces.unwrap_or_default(),
            deployment: arguments.deployment,
            allow_uids: arguments.allow_uids,
            allow_unrecorded_sessions: arguments.allow_unrecorded_sessions,
            cgroup_root: arguments.cgroup_root,
            project_quota_ids: arguments.project_quota_ids,
            exec_cpu_cores: arguments.exec_cpu_cores,
            tmp_bytes: arguments.tmp_bytes,
            git_sources: arguments.git_sources,
            bubblewrap: arguments.bubblewrap,
            event_retention: arguments.event_retention,
            secret_slots: arguments.secret_slots,
            egress_apertures: arguments.egress_apertures,
            local_endpoints: arguments.local_endpoints,
            writable_roots: arguments.writable_roots,
            ca_bundle: arguments.ca_bundle,
            exec_gate: arguments.exec_gate,
            image_store: arguments.image_store,
            image_store_bytes: arguments.image_store_bytes,
            delegated_context_keys: arguments.delegated_context_keys,
            require_delegated_context: arguments.require_delegated_context,
            tcp,
            tls,
            hosted_identity,
            ops: arguments.ops_listen.map(|listen| OpsListenerConfig {
                listen,
                require_facts: arguments.ops_require_facts,
            }),
        }
    }
}

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    tracing_subscriber::fmt()
        .with_env_filter(
            EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info")),
        )
        .init();
    let arguments = Arguments::parse()
        .validated()
        .unwrap_or_else(|error| error.exit());
    let exit_on_stdin_close = arguments.exit_on_stdin_close;
    let daemon = serve(arguments.into());
    tokio::pin!(daemon);
    if !exit_on_stdin_close {
        return daemon.await;
    }
    let mut stdin = tokio::io::stdin();
    let mut byte = [0_u8; 1];
    tokio::select! {
        result = &mut daemon => result,
        read = tokio::io::AsyncReadExt::read(&mut stdin, &mut byte) => {
            read?;
            let pid = i32::try_from(std::process::id())
                .map_err(|_| anyhow::anyhow!("process id is outside i32"))?;
            nix::sys::signal::kill(
                nix::unistd::Pid::from_raw(pid),
                nix::sys::signal::Signal::SIGTERM,
            )?;
            daemon.await
        }
    }
}

#[cfg(test)]
mod tests {
    use clap::Parser as _;

    use super::{
        Arguments, parse_egress_aperture, parse_local_endpoint, parse_project_quota_ids,
        parse_writable_root,
    };

    const REQUIRED: [&str; 9] = [
        "substrate-daemon",
        "--socket",
        "s.sock",
        "--state",
        "s.db",
        "--workspaces",
        "ws",
        "--deployment",
        "test",
    ];

    /// ADR 0049 decision 2: no `--tmp-bytes` keeps the kernel default; a given size reaches the
    /// host configuration unchanged, and a negative one is not a size.
    #[test]
    fn tmp_bytes_is_absent_by_default_and_reaches_the_host_configuration() {
        let default = Arguments::try_parse_from(REQUIRED).expect("default arguments");
        assert_eq!(super::DaemonConfig::from(default).tmp_bytes, None);
        let sized =
            Arguments::try_parse_from(REQUIRED.into_iter().chain(["--tmp-bytes", "67108864"]))
                .expect("a size");
        assert_eq!(super::DaemonConfig::from(sized).tmp_bytes, Some(67_108_864));
        assert!(
            Arguments::try_parse_from(REQUIRED.into_iter().chain(["--tmp-bytes", "-1"])).is_err(),
            "a negative size is not a size"
        );
    }

    /// Design 37 § 7: no `--exec-gate` names no helper; a given path reaches the host
    /// configuration unchanged.
    #[test]
    fn exec_gate_is_absent_by_default_and_reaches_the_host_configuration() {
        let default = Arguments::try_parse_from(REQUIRED).expect("default arguments");
        assert_eq!(super::DaemonConfig::from(default).exec_gate, None);
        let named = Arguments::try_parse_from(
            REQUIRED
                .into_iter()
                .chain(["--exec-gate", "/usr/libexec/substrate-exec-gate"]),
        )
        .expect("a helper");
        assert_eq!(
            super::DaemonConfig::from(named).exec_gate,
            Some(std::path::PathBuf::from("/usr/libexec/substrate-exec-gate"))
        );
    }

    /// ADR 0055 decision 6: no `--image-store` names no store, and no environment variable names
    /// one; a given directory reaches the host configuration unchanged.
    #[test]
    fn image_store_is_absent_by_default_and_reaches_the_host_configuration() {
        let default = Arguments::try_parse_from(REQUIRED).expect("default arguments");
        assert_eq!(super::DaemonConfig::from(default).image_store, None);
        let named = Arguments::try_parse_from(
            REQUIRED
                .into_iter()
                .chain(["--image-store", "/var/lib/substrate/images"]),
        )
        .expect("a store");
        assert_eq!(
            super::DaemonConfig::from(named).image_store,
            Some(std::path::PathBuf::from("/var/lib/substrate/images"))
        );
    }

    /// ADR 0055, amendment of 2026-11-28: the store's bytes default to 16 GiB, take a figure
    /// over zero and reach the application's configuration.
    #[test]
    fn image_store_bytes_default_to_sixteen_gibibytes_and_take_a_figure_over_zero() {
        let default = Arguments::try_parse_from(REQUIRED).expect("default arguments");
        assert_eq!(
            super::DaemonConfig::from(default).image_store_bytes,
            17_179_869_184
        );
        let named = Arguments::try_parse_from(
            REQUIRED
                .into_iter()
                .chain(["--image-store-bytes", "1073741824"]),
        )
        .expect("a figure");
        assert_eq!(
            super::DaemonConfig::from(named).image_store_bytes,
            1_073_741_824
        );
        assert!(
            Arguments::try_parse_from(REQUIRED.into_iter().chain(["--image-store-bytes", "0"]))
                .is_err(),
            "zero bytes"
        );
    }

    #[test]
    fn exec_cpu_cores_defaults_to_one_core_and_takes_an_explicit_count() {
        let default = Arguments::try_parse_from(REQUIRED).expect("default arguments");
        assert_eq!(default.exec_cpu_cores, 1);
        let explicit =
            Arguments::try_parse_from(REQUIRED.into_iter().chain(["--exec-cpu-cores", "4"]))
                .expect("explicit ceiling");
        assert_eq!(explicit.exec_cpu_cores, 4);
        assert_eq!(super::DaemonConfig::from(explicit).exec_cpu_cores, 4);
        assert!(
            Arguments::try_parse_from(REQUIRED.into_iter().chain(["--exec-cpu-cores", "-1"]))
                .is_err(),
            "a negative core count is not a ceiling"
        );
    }

    #[test]
    fn writable_roots_are_repeatable_name_path_pairs_split_at_the_first_equals() {
        let none = Arguments::try_parse_from(REQUIRED).expect("default arguments");
        assert!(none.writable_roots.is_empty());
        let declared = Arguments::try_parse_from(REQUIRED.into_iter().chain([
            "--writable-root",
            "cache=/srv/cache",
            "--writable-root",
            "odd=/srv/a=b",
        ]))
        .expect("two declared roots");
        let config = super::DaemonConfig::from(declared);
        assert_eq!(
            config
                .writable_roots
                .iter()
                .map(|root| (root.name.as_str(), root.path.to_str().unwrap()))
                .collect::<Vec<_>>(),
            [("cache", "/srv/cache"), ("odd", "/srv/a=b")]
        );
        for refused in [
            "cache",
            "=/srv/cache",
            "-cache=/srv/cache",
            "ca/che=/srv",
            "cache=",
        ] {
            assert!(parse_writable_root(refused).is_err(), "{refused}");
        }
    }

    /// ADR 0045 decision 1: off by default; a required fact needs the listener it is read by.
    #[test]
    fn the_operational_listener_is_off_by_default_and_takes_repeatable_required_facts() {
        let default = Arguments::try_parse_from(REQUIRED).expect("default arguments");
        assert!(super::DaemonConfig::from(default).ops.is_none());
        let declared = Arguments::try_parse_from(REQUIRED.into_iter().chain([
            "--ops-listen",
            "127.0.0.1:9464",
            "--ops-require-fact",
            "exec.no-egress",
            "--ops-require-fact",
            "events.pull,workspace.git",
        ]))
        .expect("declared listener");
        let ops = super::DaemonConfig::from(declared)
            .ops
            .expect("operational listener");
        assert_eq!(ops.listen.to_string(), "127.0.0.1:9464");
        assert_eq!(
            ops.require_facts,
            ["exec.no-egress", "events.pull", "workspace.git"]
        );
        assert!(
            Arguments::try_parse_from(
                REQUIRED
                    .into_iter()
                    .chain(["--ops-require-fact", "exec.no-egress"])
            )
            .is_err(),
            "a required fact without the operational listener is refused"
        );
    }

    const KUBERNETES: [&str; 11] = [
        "substrate-daemon",
        "--socket",
        "s.sock",
        "--state",
        "s.db",
        "--deployment",
        "test",
        "--driver",
        "kubernetes",
        "--kubernetes-config",
        "k.json",
    ];

    /// Design 34 § 3: `--driver` defaults to `host`, which keeps requiring `--workspaces`.
    #[test]
    fn the_driver_defaults_to_the_host_which_requires_its_workspace_root() {
        let default = Arguments::try_parse_from(REQUIRED).expect("default arguments");
        assert_eq!(
            super::DaemonConfig::from(default.validated().expect("host")).driver,
            super::DriverSelection::Host
        );
        let without_workspaces = REQUIRED
            .into_iter()
            .filter(|argument| !matches!(*argument, "--workspaces" | "ws"));
        assert!(Arguments::try_parse_from(without_workspaces).is_err());
        let configured = Arguments::try_parse_from(
            REQUIRED
                .into_iter()
                .chain(["--kubernetes-config", "k.json"]),
        )
        .and_then(Arguments::validated);
        assert!(
            configured.is_err(),
            "a namespace configuration beside the host driver is refused, never ignored"
        );
    }

    /// `--driver kubernetes` takes its configuration file and no workspace root.
    #[test]
    fn the_kubernetes_driver_takes_its_configuration_and_no_workspace_root() {
        let parsed = Arguments::try_parse_from(KUBERNETES)
            .and_then(Arguments::validated)
            .expect("kubernetes arguments");
        let config = super::DaemonConfig::from(parsed);
        assert_eq!(
            config.driver,
            super::DriverSelection::Kubernetes {
                config: "k.json".into()
            }
        );
        assert_eq!(config.workspaces, std::path::PathBuf::new());
        assert!(
            Arguments::try_parse_from(KUBERNETES.into_iter().take(9)).is_err(),
            "--driver kubernetes without its configuration is refused"
        );
    }

    /// The host-only flags conflict with `kubernetes` in clap (design 34 § 3).
    #[test]
    fn every_host_only_flag_conflicts_with_the_kubernetes_driver() {
        for host_only in [
            ["--workspaces", "ws"],
            ["--cgroup-root", "/sys/fs/cgroup/x"],
            ["--bubblewrap", "/usr/bin/bwrap"],
            ["--project-quota-ids", "200000-200127"],
            ["--exec-cpu-cores", "2"],
            ["--git-source", "origin=https://git.invalid/"],
            ["--secret-slot", "token=/run/token"],
            ["--egress-aperture", "model=127.0.0.1:443/tcp"],
            ["--local-endpoint", "agent=7000:/run/agent"],
            ["--writable-root", "cache=/srv/cache"],
            ["--ca-bundle", "/etc/ca.pem"],
            ["--exec-gate", "/usr/libexec/substrate-exec-gate"],
            ["--image-store", "/var/lib/substrate/images"],
            ["--image-store-bytes", "1073741824"],
        ] {
            let refused = Arguments::try_parse_from(KUBERNETES.into_iter().chain(host_only))
                .and_then(Arguments::validated);
            assert!(refused.is_err(), "{host_only:?} beside --driver kubernetes");
        }
    }

    /// ADR 0054 decision 1: `name=port:directory`, an aperture name, a port other than zero and
    /// an absolute directory; anything else is refused before startup opens a directory.
    #[test]
    fn a_local_endpoint_is_declared_as_name_port_directory() {
        assert_eq!(
            parse_local_endpoint("agent=7000:/run/agent"),
            Ok(super::LocalEndpointConfig {
                name: "agent".to_owned(),
                port: 7000,
                directory: std::path::PathBuf::from("/run/agent"),
            })
        );
        for invalid in [
            "agent",
            "Agent=7000:/run/agent",
            "agent=0:/run/agent",
            "agent=70000:/run/agent",
            "agent=x:/run/agent",
            "agent=7000",
            "agent=7000:run/agent",
            "agent=7000:",
        ] {
            assert!(parse_local_endpoint(invalid).is_err(), "{invalid:?}");
        }
        let parsed = Arguments::try_parse_from(REQUIRED.into_iter().chain([
            "--local-endpoint",
            "agent=7000:/run/agent,audit=7001:/run/audit",
        ]))
        .expect("parsed");
        let config = super::DaemonConfig::from(parsed);
        assert_eq!(
            config
                .local_endpoints
                .iter()
                .map(|endpoint| endpoint.name.as_str())
                .collect::<Vec<_>>(),
            ["agent", "audit"]
        );
    }

    #[test]
    fn project_quota_ids_are_nonzero_inclusive_and_bounded_below() {
        assert_eq!(
            parse_project_quota_ids("200000-200127"),
            Ok((200_000, 200_127))
        );
        for invalid in ["", "1", "0-127", "200127-200000", "1-127", "one-two"] {
            assert!(
                parse_project_quota_ids(invalid).is_err(),
                "{invalid:?} must not reserve a quota range"
            );
        }
    }

    /// The declaration that exists today parses exactly as it does today, and declares no ceiling.
    #[test]
    fn an_aperture_without_the_term_declares_no_ceiling() {
        let declared = parse_egress_aperture("model=127.0.0.1:443/tcp").expect("declared");
        assert_eq!(declared.name, "model");
        assert_eq!(declared.host, "127.0.0.1");
        assert_eq!(declared.port, 443);
        assert_eq!(declared.max_bytes, None);
    }

    /// `<size>` is a decimal byte count with an optional **binary** suffix (ADR 0014).
    #[test]
    fn the_ceiling_takes_a_byte_count_or_a_binary_suffix() {
        for (declared, expected) in [
            ("model=app.example.invalid:443/tcp/max=1048576", 1_048_576),
            ("model=app.example.invalid:443/tcp/max=512KiB", 524_288),
            ("model=app.example.invalid:443/tcp/max=64MiB", 67_108_864),
            ("model=app.example.invalid:443/tcp/max=2GiB", 2_147_483_648),
            ("model=app.example.invalid:443/tcp/max=1", 1),
        ] {
            assert_eq!(
                parse_egress_aperture(declared).expect(declared).max_bytes,
                Some(expected),
                "{declared}"
            );
        }
    }

    /// A `MB` that means two things is an operator error waiting in a configuration file, so it
    /// is refused rather than guessed at.
    #[test]
    fn a_decimal_power_unit_is_refused() {
        for declared in [
            "model=app.example.invalid:443/tcp/max=1MB",
            "model=app.example.invalid:443/tcp/max=1M",
            "model=app.example.invalid:443/tcp/max=1kB",
            "model=app.example.invalid:443/tcp/max=1GB",
            "model=app.example.invalid:443/tcp/max=1gb",
        ] {
            parse_egress_aperture(declared).expect_err(declared);
        }
    }

    /// An unrecognised term is a startup error rather than an ignored one: the `/tcp` term exists
    /// so that a declaration written today cannot be silently reinterpreted later, and a term
    /// nobody reads would give that back.
    #[test]
    fn an_unrecognised_term_is_a_startup_error() {
        for declared in [
            "model=app.example.invalid:443/tcp/turbo",
            "model=app.example.invalid:443/tcp/max=1MiB/turbo",
            "model=app.example.invalid:443/tcp/max=1MiB/max=2MiB",
            "model=app.example.invalid:443/tcp/max=",
            "model=app.example.invalid:443/tcp/max=0",
            "model=app.example.invalid:443/tcp/max=-1",
            "model=app.example.invalid:443/tcp/max=1MiB extra",
            "model=app.example.invalid:443/udp",
            "model=app.example.invalid:443",
        ] {
            parse_egress_aperture(declared).expect_err(declared);
        }
    }
}
