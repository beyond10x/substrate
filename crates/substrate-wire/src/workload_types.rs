//! The workload family of ADR 0056 (bundles `0.33.0` to `0.35.0`): a long-lived, confined run of
//! one program from one image, supervised by the daemon on the host driver. Written by hand: no
//! ESS projection declares it.
//!
//! Bundle `0.33.0` served `restart: "never"` alone and no `lease_ttl`; bundle `0.34.0` adds the
//! policies `on-failure` and `always`, the back-off state, the lease and the restart and renewal
//! routes; bundle `0.35.0` adds the user a run is mapped to and the signal and grace that stop it
//! (ADR 0059 decisions 5 and 6).

use std::collections::BTreeMap;

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

use crate::{
    AppliedNetwork, ErrorClass, ImageRef, Labels, MAX_EGRESS_APERTURES, MAX_WORKLOAD_ID_CHARS,
    MAX_WORKLOAD_STOP_GRACE_MS, WORKLOAD_BACKOFF_BASE_MS, WORKLOAD_BACKOFF_MAX_MS,
    WORKLOAD_CPU_OVER_CEILING, WORKLOAD_ID_PREFIX, WORKLOAD_LIMIT, WORKLOAD_NAME_TAKEN,
    WORKLOAD_NOT_FOUND, WORKLOAD_NOT_STOPPED, WORKLOAD_STOP_GRACE_MS, WORKLOAD_UNSERVED,
};

/// The most bytes of a workload name, which matches `^[a-z0-9][a-z0-9-]*$`.
pub const MAX_WORKLOAD_NAME_BYTES: usize = 63;
/// The most `argv` items of a workload, as an exec start takes them.
pub const MAX_WORKLOAD_ARGV_ITEMS: usize = 256;
/// The most bytes of one `argv` item, as an exec start takes it.
pub const MAX_WORKLOAD_ARGV_ITEM_BYTES: usize = 4_096;
/// The most entries of a workload's `env`.
pub const MAX_WORKLOAD_ENV_ITEMS: usize = 64;
/// The most bytes of one `env` value.
pub const MAX_WORKLOAD_ENV_VALUE_BYTES: usize = 4_096;
/// The most bytes of `cwd`.
pub const MAX_WORKLOAD_CWD_BYTES: usize = 4_095;

/// The restart policy of a workload (ADR 0056 decision 2). Under `on-failure` an end other than
/// exit status 0 is followed by a back-off and a new run; under `always` every end is, until a
/// stop. The daemon's own stop is never a failure.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum WorkloadRestart {
    #[serde(rename = "never")]
    Never,
    #[serde(rename = "on-failure")]
    OnFailure,
    #[serde(rename = "always")]
    Always,
}

impl WorkloadRestart {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Never => "never",
            Self::OnFailure => "on-failure",
            Self::Always => "always",
        }
    }
}

/// The bounds of every run of a workload (ADR 0056 decision 2, W9): no timeout and no cumulative
/// CPU budget. `cpu_millicores` is a rate, 1,000 being one core, and sets `cpu.max`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WorkloadLimits {
    pub processes: u32,
    pub memory_bytes: u64,
    pub cpu_millicores: u64,
}

/// The highest uid or gid a workload may name: `i32::MAX`. Bubblewrap reads `--uid` and `--gid`
/// as a signed int and refuses a larger id, so no run of one could start.
pub const MAX_WORKLOAD_USER_ID: u32 = 2_147_483_647;

/// A member that may be absent but is never `null`: the closed schema states each such member as
/// its own type, and `null` is none of them. Absent, the member takes its `default`.
fn present<'de, D, T>(deserializer: D) -> Result<Option<T>, D::Error>
where
    D: serde::Deserializer<'de>,
    T: Deserialize<'de>,
{
    T::deserialize(deserializer).map(Some)
}

/// The one uid and one gid a run sees (ADR 0059 decision 5, bundle `0.35.0`), each mapped to the
/// daemon's own in one line of length 1.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WorkloadUser {
    pub uid: u32,
    pub gid: u32,
}

/// The signal a stop of a workload delivers (ADR 0056 decision 5, bundle `0.35.0`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum WorkloadStopSignal {
    #[serde(rename = "SIGTERM")]
    Term,
    #[serde(rename = "SIGINT")]
    Int,
    #[serde(rename = "SIGQUIT")]
    Quit,
    #[serde(rename = "SIGHUP")]
    Hup,
    #[serde(rename = "SIGUSR1")]
    Usr1,
    #[serde(rename = "SIGUSR2")]
    Usr2,
}

impl WorkloadStopSignal {
    /// The six signals a stop may name, in the bundle's order.
    pub const ALL: [Self; 6] = [
        Self::Term,
        Self::Int,
        Self::Quit,
        Self::Hup,
        Self::Usr1,
        Self::Usr2,
    ];

    /// The signal's name on the wire.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Term => "SIGTERM",
            Self::Int => "SIGINT",
            Self::Quit => "SIGQUIT",
            Self::Hup => "SIGHUP",
            Self::Usr1 => "SIGUSR1",
            Self::Usr2 => "SIGUSR2",
        }
    }

    /// The signal's number on Linux.
    #[must_use]
    pub const fn number(self) -> i32 {
        match self {
            Self::Term => 15,
            Self::Int => 2,
            Self::Quit => 3,
            Self::Hup => 1,
            Self::Usr1 => 10,
            Self::Usr2 => 12,
        }
    }
}

/// A deploy's `stop` (bundle `0.35.0`): each member optional, a default in its place.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WorkloadStopSpec {
    /// The signal of every stop; `SIGTERM` when absent.
    #[serde(
        default,
        deserialize_with = "present",
        skip_serializing_if = "Option::is_none"
    )]
    pub signal: Option<WorkloadStopSignal>,
    /// How long a stop waits for the run's cgroup to empty before `cgroup.kill`, at most
    /// [`MAX_WORKLOAD_STOP_GRACE_MS`]; [`WORKLOAD_STOP_GRACE_MS`] when absent.
    #[serde(
        default,
        deserialize_with = "present",
        skip_serializing_if = "Option::is_none"
    )]
    pub grace_ms: Option<u64>,
}

/// The stop a run is given (ADR 0056 decision 5): the signal to every member of the run's cgroup
/// but the bubblewrap leader, then up to `grace_ms` for the cgroup to empty, then `cgroup.kill`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WorkloadStop {
    pub signal: WorkloadStopSignal,
    pub grace_ms: u64,
}

impl Default for WorkloadStop {
    /// `SIGTERM` and [`WORKLOAD_STOP_GRACE_MS`], what a spec without `stop` is stopped by.
    fn default() -> Self {
        Self {
            signal: WorkloadStopSignal::Term,
            grace_ms: WORKLOAD_STOP_GRACE_MS,
        }
    }
}

/// `workloads.deploy`'s input (ADR 0056 decision 2, first slice).
///
/// `env` is declared non-secret and is kept in the `workloads` table, because a relaunch after a
/// daemon restart needs it (W22). No answer and no event carries it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WorkloadDeployInput {
    pub name: String,
    pub image: ImageRef,
    pub argv: Vec<String>,
    /// An absolute path of the run's view; `/` when absent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cwd: Option<String>,
    pub env: BTreeMap<String, String>,
    pub restart: WorkloadRestart,
    pub limits: WorkloadLimits,
    pub labels: Labels,
    /// One aperture of the host by name, as an exec start's `sandbox.aperture`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub aperture: Option<String>,
    /// Two to [`MAX_EGRESS_APERTURES`] apertures by name, as an exec start's `sandbox.apertures`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub apertures: Vec<String>,
    /// The lease of the workload in milliseconds, [`crate::MIN_LEASE_TTL_MS`] to
    /// [`crate::MAX_LEASE_TTL_MS`] (bundle `0.34.0`): unrenewed, the daemon stops it once the
    /// lease ends. Absent, the workload holds no lease, and the request hashes as on `0.33.0`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lease_ttl: Option<u64>,
    /// The one uid and gid every run is mapped to (bundle `0.35.0`); absent, the daemon's own.
    #[serde(
        default,
        deserialize_with = "present",
        skip_serializing_if = "Option::is_none"
    )]
    pub user: Option<WorkloadUser>,
    /// The signal and the grace of every stop (bundle `0.35.0`); absent, `SIGTERM` and
    /// [`WORKLOAD_STOP_GRACE_MS`]. Without `user` and `stop` the request hashes as on `0.34.0`.
    #[serde(
        default,
        deserialize_with = "present",
        skip_serializing_if = "Option::is_none"
    )]
    pub stop: Option<WorkloadStopSpec>,
}

impl WorkloadDeployInput {
    /// The working directory of every run: `cwd`, or `/`.
    #[must_use]
    pub fn cwd_or_root(&self) -> &str {
        self.cwd.as_deref().unwrap_or("/")
    }

    /// The stop every stop of the workload takes: the spec's members, a default for each absent.
    #[must_use]
    pub fn stop_or_default(&self) -> WorkloadStop {
        let default = WorkloadStop::default();
        self.stop.map_or(default, |stop| WorkloadStop {
            signal: stop.signal.unwrap_or(default.signal),
            grace_ms: stop.grace_ms.unwrap_or(default.grace_ms),
        })
    }

    /// The apertures the deploy selects, in its order.
    #[must_use]
    pub fn aperture_names(&self) -> Vec<&str> {
        self.aperture
            .iter()
            .chain(self.apertures.iter())
            .map(String::as_str)
            .collect()
    }
}

/// Whether `name` is an environment variable name a workload may set.
#[must_use]
pub fn workload_env_name_is_valid(name: &str) -> bool {
    let mut bytes = name.bytes();
    bytes
        .next()
        .is_some_and(|first| first.is_ascii_alphabetic() || first == b'_')
        && bytes.all(|byte| byte.is_ascii_alphanumeric() || byte == b'_')
        && name.len() <= 128
}

/// The bounds of a deploy that its shape cannot state (decision 10 step 1): `Err` names the
/// member the `request.schema-invalid` answer is addressed at.
///
/// # Errors
///
/// The member out of bounds.
pub fn validate_workload_deploy(input: &WorkloadDeployInput) -> Result<(), &'static str> {
    let name = input.name.as_bytes();
    if name.is_empty()
        || name.len() > MAX_WORKLOAD_NAME_BYTES
        || !(name[0].is_ascii_lowercase() || name[0].is_ascii_digit())
        || !name
            .iter()
            .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || *byte == b'-')
    {
        return Err("name");
    }
    if !crate::valid_image_digest(&input.image.digest) {
        return Err("image.digest");
    }
    if input.argv.is_empty()
        || input.argv.len() > MAX_WORKLOAD_ARGV_ITEMS
        || input.argv.iter().any(|argument| {
            argument.is_empty()
                || argument.contains('\0')
                || argument.len() > MAX_WORKLOAD_ARGV_ITEM_BYTES
        })
    {
        return Err("argv");
    }
    if let Some(cwd) = &input.cwd
        && (!cwd.starts_with('/')
            || cwd.len() > MAX_WORKLOAD_CWD_BYTES
            || cwd.contains('\0')
            || cwd.split('/').any(|component| component == ".."))
    {
        return Err("cwd");
    }
    if input.env.len() > MAX_WORKLOAD_ENV_ITEMS
        || input.env.iter().any(|(name, value)| {
            !workload_env_name_is_valid(name)
                || value.contains('\0')
                || value.len() > MAX_WORKLOAD_ENV_VALUE_BYTES
        })
    {
        return Err("env");
    }
    let limits = input.limits;
    if limits.processes == 0 || limits.memory_bytes == 0 || limits.cpu_millicores == 0 {
        return Err("limits");
    }
    if input.labels.len() > crate::MAX_LABELS
        || input.labels.iter().any(|(key, value)| {
            key.is_empty()
                || key.chars().count() > crate::MAX_LABEL_KEY_CHARS
                || value.chars().count() > crate::MAX_LABEL_VALUE_CHARS
        })
    {
        return Err("labels");
    }
    if input.aperture.is_some() && !input.apertures.is_empty() {
        return Err("apertures");
    }
    if !input.apertures.is_empty() {
        let unique = input
            .apertures
            .iter()
            .collect::<std::collections::BTreeSet<_>>();
        if input.apertures.len() < 2
            || input.apertures.len() > usize::try_from(MAX_EGRESS_APERTURES).unwrap_or(usize::MAX)
            || unique.len() != input.apertures.len()
        {
            return Err("apertures");
        }
    }
    if input
        .aperture_names()
        .iter()
        .any(|name| name.is_empty() || name.len() > 64)
    {
        return Err("apertures");
    }
    if input
        .lease_ttl
        .is_some_and(|ttl| !(crate::MIN_LEASE_TTL_MS..=crate::MAX_LEASE_TTL_MS).contains(&ttl))
    {
        return Err("lease_ttl");
    }
    if let Some(user) = input.user {
        if user.uid > MAX_WORKLOAD_USER_ID {
            return Err("user.uid");
        }
        if user.gid > MAX_WORKLOAD_USER_ID {
            return Err("user.gid");
        }
    }
    if input
        .stop
        .and_then(|stop| stop.grace_ms)
        .is_some_and(|grace| grace > MAX_WORKLOAD_STOP_GRACE_MS)
    {
        return Err("stop.grace_ms");
    }
    Ok(())
}

/// Whether `id` is a workload id: `wl_` and ASCII letters and digits, at most
/// [`MAX_WORKLOAD_ID_CHARS`] characters (ADR 0056 decision 9).
#[must_use]
pub fn valid_workload_id(id: &str) -> bool {
    id.strip_prefix(WORKLOAD_ID_PREFIX).is_some_and(|rest| {
        !rest.is_empty() && rest.bytes().all(|byte| byte.is_ascii_alphanumeric())
    }) && id.len() <= MAX_WORKLOAD_ID_CHARS
}

/// The back-off after the `k`-th consecutive failure: `min(BASE x 2^k, MAX)` (ADR 0056 decision
/// 5, W4). This slice applies it to a cgroup removal that failed at reconcile (decision 8).
#[must_use]
pub fn workload_backoff_ms(k: u32) -> u64 {
    1_u64
        .checked_shl(k)
        .and_then(|factor| WORKLOAD_BACKOFF_BASE_MS.checked_mul(factor))
        .map_or(WORKLOAD_BACKOFF_MAX_MS, |delay| {
            delay.min(WORKLOAD_BACKOFF_MAX_MS)
        })
}

/// What the caller asked for (ADR 0056 decision 4).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum WorkloadDesired {
    Running,
    Stopped,
}

impl WorkloadDesired {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Running => "running",
            Self::Stopped => "stopped",
        }
    }
}

/// What the supervisor saw (ADR 0056 decision 5). `backoff` (bundle `0.34.0`) is the wait between
/// a run's end and the next run of its policy.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum WorkloadState {
    Starting,
    Running,
    Backoff,
    Stopping,
    Stopped,
    Exited,
    Failed,
}

impl WorkloadState {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Starting => "starting",
            Self::Running => "running",
            Self::Backoff => "backoff",
            Self::Stopping => "stopping",
            Self::Stopped => "stopped",
            Self::Exited => "exited",
            Self::Failed => "failed",
        }
    }

    /// The state a stored word names.
    #[must_use]
    pub fn parse(word: &str) -> Option<Self> {
        [
            Self::Starting,
            Self::Running,
            Self::Backoff,
            Self::Stopping,
            Self::Stopped,
            Self::Exited,
            Self::Failed,
        ]
        .into_iter()
        .find(|state| state.as_str() == word)
    }

    /// Whether no run of the workload is meant to exist: a start may follow and a delete is
    /// allowed (decision 5).
    #[must_use]
    pub const fn is_at_rest(self) -> bool {
        matches!(self, Self::Stopped | Self::Exited | Self::Failed)
    }
}

/// The supervisor's last observation; `null` on the record is "cannot answer", never "running".
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WorkloadObserved {
    pub state: WorkloadState,
    pub probed_at: DateTime<Utc>,
}

/// Why the last run ended (ADR 0056 decision 4). `lease-expired` (bundle `0.34.0`) is the
/// daemon's stop of a workload whose lease ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum WorkloadExitCause {
    Exit,
    Signal,
    Limit,
    Stop,
    DaemonRestart,
    StartFailed,
    LeaseExpired,
}

/// The last end of a run.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WorkloadLastExit {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub code: Option<i32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub signal: Option<String>,
    pub at: DateTime<Utc>,
    pub cause: WorkloadExitCause,
}

/// What a run was given (design 01 § 9: asked and applied): the image the run is bound on, its
/// run counter, its cgroup beneath the configured root and its network, and from bundle `0.35.0`
/// the user it is mapped to and the stop that ends it. A run started before `0.35.0` states
/// neither.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WorkloadApplied {
    pub image: ImageRef,
    pub run: u64,
    pub cgroup: String,
    pub network: AppliedNetwork,
    pub capability_snapshot: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub user: Option<WorkloadUser>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stop: Option<WorkloadStop>,
}

/// A workload record (ADR 0056 decision 4): the spec without `env`, and the status.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Workload {
    pub id: String,
    pub name: String,
    pub image: ImageRef,
    pub argv: Vec<String>,
    pub cwd: String,
    /// The names `env` sets, never a value.
    pub env_names: Vec<String>,
    pub restart: WorkloadRestart,
    pub limits: WorkloadLimits,
    pub labels: Labels,
    pub desired: WorkloadDesired,
    pub observed: Option<WorkloadObserved>,
    pub restarts: u64,
    pub last_exit: Option<WorkloadLastExit>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub applied: Option<WorkloadApplied>,
    pub created_at: DateTime<Utc>,
    /// The lease the deploy named, in milliseconds; absent when it named none (bundle `0.34.0`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lease_ttl: Option<u64>,
    /// When the lease ends unless renewed; absent without a lease.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lease_expires_at: Option<DateTime<Utc>>,
}

/// `GET /v1/workloads`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WorkloadList {
    pub items: Vec<Workload>,
}

/// `workloads.delete`'s answer: the workload is gone with its ring and its image hold.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WorkloadAbsence {
    pub workload: String,
    pub absent: bool,
    pub observed_at: DateTime<Utc>,
}

/// Which stream a log line came from.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum WorkloadLogStream {
    Stdout,
    Stderr,
}

/// One line of a workload's ring, cut at [`crate::MAX_WORKLOAD_LOG_LINE_BYTES`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WorkloadLogLine {
    pub stream: WorkloadLogStream,
    pub run: u64,
    pub text: String,
    pub truncated: bool,
}

/// `GET /v1/workloads/{id}/logs`: the newest lines of the ring, at most
/// [`crate::MAX_WORKLOAD_LOG_READ_BYTES`] of text; `discarded_bytes` counts what the ring or the
/// read bound left out.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WorkloadLogs {
    pub workload: String,
    pub lines: Vec<WorkloadLogLine>,
    pub discarded_bytes: u64,
}

/// The observation every `workload.*` event carries (ADR 0056 decision 9): state, `restarts` and
/// `last_exit`, plus the refusal code of a relaunch that ended `failed`. Never `env` and never a
/// log byte.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WorkloadTransition {
    pub workload: String,
    pub state: Option<WorkloadState>,
    pub restarts: u64,
    pub last_exit: Option<WorkloadLastExit>,
    pub refusal: Option<String>,
}

/// The `workload.*` variants of the closed event union. `workload.backoff` and
/// `workload.lease-expired` are bundle `0.34.0`'s.
pub const WORKLOAD_EVENT_TRANSITIONS: [&str; 9] = [
    "workload.deployed",
    "workload.running",
    "workload.backoff",
    "workload.exited",
    "workload.failed",
    "workload.stopping",
    "workload.stopped",
    "workload.lease-expired",
    "workload.deleted",
];

/// One workload refusal with its status and class (ADR 0056 decision 10).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct WorkloadRefusal {
    pub code: &'static str,
    pub status: u16,
    pub class: ErrorClass,
    pub message: &'static str,
}

/// The six refusals of the slice, in decision 10's order, then the two of an existing record.
pub const WORKLOAD_REFUSALS: [WorkloadRefusal; 6] = [
    WorkloadRefusal {
        code: WORKLOAD_UNSERVED,
        status: 501,
        class: ErrorClass::Unserved,
        message: "This host did not prove a supervised workload, so no workload is deployed.",
    },
    WorkloadRefusal {
        code: WORKLOAD_LIMIT,
        status: 429,
        class: ErrorClass::Exhausted,
        message: "The subject or the deployment holds the most workloads it may.",
    },
    WorkloadRefusal {
        code: WORKLOAD_CPU_OVER_CEILING,
        status: 422,
        class: ErrorClass::Refused,
        message: "cpu_millicores is above the host's exec CPU ceiling.",
    },
    WorkloadRefusal {
        code: WORKLOAD_NAME_TAKEN,
        status: 409,
        class: ErrorClass::Conflict,
        message: "A workload of the subject already has this name.",
    },
    WorkloadRefusal {
        code: WORKLOAD_NOT_FOUND,
        status: 404,
        class: ErrorClass::Refused,
        message: "No workload of this id is a record of the requesting subject.",
    },
    WorkloadRefusal {
        code: WORKLOAD_NOT_STOPPED,
        status: 409,
        class: ErrorClass::Conflict,
        message: "A workload is deleted only once it is stopped, exited or failed and no cgroup \
                  of it exists.",
    },
];

/// The row of a workload refusal `code`.
#[must_use]
pub fn workload_refusal(code: &str) -> Option<WorkloadRefusal> {
    WORKLOAD_REFUSALS
        .iter()
        .find(|refusal| refusal.code == code)
        .copied()
}
