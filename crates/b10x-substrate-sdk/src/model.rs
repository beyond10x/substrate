use std::collections::BTreeMap;
use std::time::Duration;

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use serde_json::Value;

/// The daemon contract this SDK release understands.
pub const CONTRACT: &str = substrate_wire::ADVERTISED_CONTRACT_BUNDLE;
/// Digest of the immutable contract bundle this SDK release understands.
pub const CONTRACT_SHA256: &str = substrate_wire::ADVERTISED_CONTRACT_BUNDLE_SHA256;

/// Verified facts needed by the high-level SDK.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[non_exhaustive]
#[allow(
    clippy::struct_excessive_bools,
    reason = "these independent booleans are verified daemon capability facts"
)]
pub struct Machine {
    pub capability_snapshot: String,
    pub driver_version: String,
    pub configuration_generation: u64,
    pub probed_at: DateTime<Utc>,
    pub valid_until: Option<DateTime<Utc>>,
    /// The exact verified fact set. An absent fact remains `None`; it is never collapsed to false.
    pub facts: substrate_wire::CapabilityFacts,
    pub guarded_workspace_io: bool,
    pub exec_argv_only: bool,
    pub exec_no_egress: bool,
    pub exec_cgroup_limits: bool,
    pub exec_cgroup_kill: bool,
    pub events_pull: bool,
    pub events_stream: bool,
}

impl From<substrate_wire::CapabilitySnapshot> for Machine {
    fn from(value: substrate_wire::CapabilitySnapshot) -> Self {
        let facts = value.facts;
        let cgroup = facts.exec_cgroup_limits.as_ref();
        Self {
            capability_snapshot: value.snapshot,
            driver_version: value.driver_version,
            configuration_generation: value.config_generation,
            probed_at: value.probed_at,
            valid_until: value.valid_until,
            facts: facts.clone(),
            guarded_workspace_io: facts.workspace_guarded_io == Some(true),
            exec_argv_only: facts.exec_argv_only == Some(true),
            exec_no_egress: facts.exec_no_egress == Some(true),
            exec_cgroup_limits: cgroup
                .is_some_and(|value| value.cpu && value.memory && value.processes),
            exec_cgroup_kill: facts.exec_cgroup_kill == Some(true),
            events_pull: facts.events_pull == Some(true),
            events_stream: facts.events_stream == Some(true),
        }
    }
}

impl Machine {
    /// The confinement families the daemon serves, in ADR 0044 decision 1's order (design 30
    /// § 4.3). A family the daemon does not publish is not served; nothing names the adapter.
    #[must_use]
    pub fn served_families(&self) -> Vec<substrate_wire::ConfinementFamily> {
        substrate_wire::ConfinementFamily::ALL
            .into_iter()
            .filter(|family| self.facts.serves_family(*family))
            .collect()
    }

    /// The confinement properties the daemon proves, in the `Fact` order of
    /// `spec/confinement/` (design 30 § 4.3). An unpublished property is not proved.
    #[must_use]
    pub fn proved_properties(&self) -> Vec<substrate_wire::ConfinementProperty> {
        substrate_wire::ConfinementProperty::ALL
            .into_iter()
            .filter(|property| self.facts.proves(*property))
            .collect()
    }

    /// Whether the daemon proved an OCI image (ADR 0059 decision 9): the snapshot states the
    /// `image.oci` fact. Where it is false, an upload of an OCI layout is refused
    /// `image.oci-unserved`, or `image.archive-unserved` where no image store was proved.
    #[must_use]
    pub fn image_oci(&self) -> bool {
        self.facts.image_oci == Some(true)
    }

    /// Whether the daemon deploys a workload (ADR 0056 decision 1): the snapshot states the
    /// `workload.supervised` fact. Where it is false, a deploy is refused `workload.unserved`.
    #[must_use]
    pub fn workload_supervised(&self) -> bool {
        self.facts.workload_supervised == Some(true)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[non_exhaustive]
pub enum WorkspaceState {
    Ready,
    Destroying,
    Destroyed,
    Expired,
    Unknown,
}

impl From<substrate_wire::WorkspaceState> for WorkspaceState {
    fn from(value: substrate_wire::WorkspaceState) -> Self {
        match value {
            substrate_wire::WorkspaceState::Ready => Self::Ready,
            substrate_wire::WorkspaceState::Destroying => Self::Destroying,
            substrate_wire::WorkspaceState::Destroyed => Self::Destroyed,
            substrate_wire::WorkspaceState::Expired => Self::Expired,
            substrate_wire::WorkspaceState::Unknown => Self::Unknown,
        }
    }
}

/// Whether `workspace.create` or `workspace.adopt` wrote the workspace (ADR 0035).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[non_exhaustive]
pub enum WorkspaceOrigin {
    /// Destroy removes the directory the daemon made.
    Created,
    /// Destroy forgets the record and leaves the operator's directory.
    Adopted,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[non_exhaustive]
pub struct Lease {
    pub state: substrate_wire::LeaseState,
    pub ttl: Duration,
    pub renew_by: DateTime<Utc>,
    pub authorizing_operation: String,
}

impl From<substrate_wire::LeaseObservation> for Lease {
    fn from(value: substrate_wire::LeaseObservation) -> Self {
        Self {
            state: value.state,
            ttl: Duration::from_millis(value.ttl_ms),
            renew_by: value.renew_by,
            authorizing_operation: value.authorizing_operation,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[non_exhaustive]
pub struct WorkspaceObservation {
    pub id: String,
    pub labels: BTreeMap<String, String>,
    pub observed_at: DateTime<Utc>,
    pub state: WorkspaceState,
    /// How the workspace came to exist (ADR 0035): destroy of an adopted one forgets it and leaves
    /// the operator's directory in place.
    pub origin: WorkspaceOrigin,
    /// The directory under the workspace root the workspace is served from.
    pub root_name: String,
    pub lease: Option<Lease>,
}

impl From<substrate_wire::Workspace> for WorkspaceObservation {
    fn from(value: substrate_wire::Workspace) -> Self {
        Self {
            id: value.id,
            labels: value.labels,
            observed_at: value.observed_at,
            state: value.state.into(),
            origin: if value.origin.is_adopted() {
                WorkspaceOrigin::Adopted
            } else {
                WorkspaceOrigin::Created
            },
            root_name: value.root_name.as_str().to_owned(),
            lease: value.lease.map(Into::into),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[non_exhaustive]
pub struct FileObservation {
    pub workspace: String,
    pub path: String,
    pub size: u64,
    pub sha256: String,
    pub atomic_replacement: bool,
    pub observed_at: DateTime<Utc>,
}

impl From<substrate_wire::FileObservation> for FileObservation {
    fn from(value: substrate_wire::FileObservation) -> Self {
        Self {
            workspace: value.workspace,
            path: value.path,
            size: value.size,
            sha256: value.sha256,
            atomic_replacement: value.atomic_replacement,
            observed_at: value.observed_at,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[non_exhaustive]
pub struct FileContents {
    pub workspace: String,
    pub path: String,
    pub offset: u64,
    pub bytes: Vec<u8>,
    pub eof: bool,
    pub observed_at: DateTime<Utc>,
}

/// One bounded v2 file slice with the digest of the complete file.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[non_exhaustive]
pub struct DigestedFileContents {
    pub workspace: String,
    pub path: String,
    pub size: u64,
    pub sha256: String,
    pub offset: u64,
    pub next_offset: u64,
    pub bytes: Vec<u8>,
    pub eof: bool,
    pub observed_at: DateTime<Utc>,
}

impl TryFrom<substrate_wire::DigestedFileSlice> for DigestedFileContents {
    type Error = crate::SdkError;

    fn try_from(value: substrate_wire::DigestedFileSlice) -> Result<Self, Self::Error> {
        Ok(Self {
            workspace: value.workspace,
            path: value.path,
            size: value.size,
            sha256: value.sha256,
            offset: value.offset,
            next_offset: value.next_offset,
            bytes: value
                .content
                .decode()
                .map_err(|error| crate::SdkError::Protocol(error.to_string()))?,
            eof: value.eof,
            observed_at: value.observed_at,
        })
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[non_exhaustive]
pub enum ExecState {
    Accepted,
    Running,
    Exited,
    Cancelled,
    Expired,
    Unknown,
}

impl ExecState {
    pub const fn terminal(self) -> bool {
        matches!(self, Self::Exited | Self::Cancelled | Self::Expired)
    }
}

impl From<substrate_wire::ExecState> for ExecState {
    fn from(value: substrate_wire::ExecState) -> Self {
        match value {
            substrate_wire::ExecState::Accepted => Self::Accepted,
            substrate_wire::ExecState::Running => Self::Running,
            substrate_wire::ExecState::Exited => Self::Exited,
            substrate_wire::ExecState::Cancelled => Self::Cancelled,
            substrate_wire::ExecState::Expired => Self::Expired,
            substrate_wire::ExecState::Unknown => Self::Unknown,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[non_exhaustive]
pub struct ExecExit {
    pub code: Option<u8>,
    pub signal: Option<Signal>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[non_exhaustive]
pub struct ExecObservation {
    pub unrecorded_output: Option<substrate_wire::UnrecordedOutput>,
    pub id: String,
    pub workspace: String,
    pub state: ExecState,
    pub observed_at: DateTime<Utc>,
    pub requested: substrate_wire::ConfinementRequest,
    pub applied: Option<substrate_wire::AppliedConfinement>,
    pub usage: Option<substrate_wire::ExecUsage>,
    pub exit: Option<ExecExit>,
    pub lease: Option<Lease>,
    pub refusal: Option<ObservedRefusal>,
}

/// One explicitly bounded page of captured output.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[non_exhaustive]
pub struct OutputPage {
    pub exec: String,
    pub stream: OutputStream,
    pub offset: u64,
    pub next_offset: u64,
    pub bytes: Vec<u8>,
    pub eof: bool,
    pub truncated: bool,
    pub observed_at: DateTime<Utc>,
}

impl From<substrate_wire::Exec> for ExecObservation {
    fn from(value: substrate_wire::Exec) -> Self {
        Self {
            unrecorded_output: value.unrecorded_output,
            id: value.id,
            workspace: value.workspace,
            state: value.state.into(),
            observed_at: value.observed_at,
            requested: value.requested,
            applied: value.applied,
            usage: value.usage,
            exit: value.exit.map(|exit| ExecExit {
                code: exit.code,
                signal: exit.signal.map(Into::into),
            }),
            lease: value.lease.map(Into::into),
            refusal: value.refusal.map(|refusal| ObservedRefusal {
                class: refusal.class.into(),
                code: refusal.code,
                message: refusal.message,
            }),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[non_exhaustive]
pub struct RunOutput {
    pub exec: ExecObservation,
    pub stdout: Vec<u8>,
    pub stderr: Vec<u8>,
    pub stdout_truncated: bool,
    pub stderr_truncated: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[non_exhaustive]
pub enum PipeSessionState {
    Accepted,
    Ready,
    Attached,
    Exited,
    Cancelled,
    Expired,
    Unknown,
}

impl From<substrate_wire::SessionState> for PipeSessionState {
    fn from(value: substrate_wire::SessionState) -> Self {
        match value {
            substrate_wire::SessionState::Accepted => Self::Accepted,
            substrate_wire::SessionState::Ready => Self::Ready,
            substrate_wire::SessionState::Attached => Self::Attached,
            substrate_wire::SessionState::Exited => Self::Exited,
            substrate_wire::SessionState::Cancelled => Self::Cancelled,
            substrate_wire::SessionState::Expired => Self::Expired,
            substrate_wire::SessionState::Unknown => Self::Unknown,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[non_exhaustive]
pub struct PipeSessionObservation {
    pub capture: substrate_wire::CaptureMode,
    pub id: String,
    pub exec_id: String,
    pub workspace: String,
    pub state: PipeSessionState,
    pub mode: substrate_wire::SessionMode,
    pub attachment: substrate_wire::SessionAttachmentState,
    pub observed_at: DateTime<Utc>,
    pub capability_snapshot: String,
    pub lease: Lease,
    pub input_limit_bytes: u64,
    pub frame_limit_bytes: u64,
    pub queued_frames: u32,
    pub exit: Option<ExecExit>,
}

impl From<substrate_wire::PipeSession> for PipeSessionObservation {
    fn from(value: substrate_wire::PipeSession) -> Self {
        Self {
            capture: value.capture,
            id: value.id,
            exec_id: value.exec,
            workspace: value.workspace,
            state: value.state.into(),
            mode: value.mode,
            attachment: value.attachment,
            observed_at: value.observed_at,
            capability_snapshot: value.capability_snapshot,
            lease: value.lease.into(),
            input_limit_bytes: value.limits.input_bytes,
            frame_limit_bytes: value.limits.frame_bytes,
            queued_frames: value.limits.queued_frames,
            exit: value.exit.map(|exit| ExecExit {
                code: exit.code,
                signal: exit.signal.map(Into::into),
            }),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[non_exhaustive]
pub enum PipeFrame {
    Output {
        sequence: u64,
        stream: OutputStream,
        bytes: Vec<u8>,
    },
    Truncated {
        sequence: u64,
        stream: OutputStream,
    },
    Exit {
        sequence: u64,
        state: ExecState,
        exit: Option<ExecExit>,
    },
    ProtocolError {
        sequence: u64,
        code: String,
        message: String,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum OutputStream {
    Stdout,
    Stderr,
}

impl From<substrate_wire::OutputStream> for OutputStream {
    fn from(value: substrate_wire::OutputStream) -> Self {
        match value {
            substrate_wire::OutputStream::Stdout => Self::Stdout,
            substrate_wire::OutputStream::Stderr => Self::Stderr,
        }
    }
}

impl From<OutputStream> for substrate_wire::OutputStream {
    fn from(value: OutputStream) -> Self {
        match value {
            OutputStream::Stdout => Self::Stdout,
            OutputStream::Stderr => Self::Stderr,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum Signal {
    Interrupt,
    Terminate,
    Kill,
}

impl From<Signal> for substrate_wire::Signal {
    fn from(value: Signal) -> Self {
        match value {
            Signal::Interrupt => Self::Int,
            Signal::Terminate => Self::Term,
            Signal::Kill => Self::Kill,
        }
    }
}

impl From<substrate_wire::Signal> for Signal {
    fn from(value: substrate_wire::Signal) -> Self {
        match value {
            substrate_wire::Signal::Int => Self::Interrupt,
            substrate_wire::Signal::Term => Self::Terminate,
            substrate_wire::Signal::Kill => Self::Kill,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum RefusalClass {
    Refused,
    Conflict,
    Unserved,
    Exhausted,
    Failed,
}

impl From<substrate_wire::ErrorClass> for RefusalClass {
    fn from(value: substrate_wire::ErrorClass) -> Self {
        match value {
            substrate_wire::ErrorClass::Refused => Self::Refused,
            substrate_wire::ErrorClass::Conflict => Self::Conflict,
            substrate_wire::ErrorClass::Unserved => Self::Unserved,
            substrate_wire::ErrorClass::Exhausted => Self::Exhausted,
            substrate_wire::ErrorClass::Failed => Self::Failed,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[non_exhaustive]
pub struct Refusal {
    pub class: RefusalClass,
    pub code: String,
    pub message: String,
    pub retriable: bool,
    pub address: Option<String>,
    pub operation_id: Option<String>,
    /// The HTTP status the refusal was answered with; `None` for a refusal read from the
    /// operation ledger, which stores no status.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub status: Option<u16>,
}

impl From<substrate_wire::ErrorDetail> for Refusal {
    fn from(value: substrate_wire::ErrorDetail) -> Self {
        Self {
            class: value.class.into(),
            code: value.code,
            message: value.message,
            retriable: value.retriable,
            address: value.address,
            operation_id: value.operation,
            status: None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[non_exhaustive]
pub struct ObservedRefusal {
    pub class: RefusalClass,
    pub code: String,
    pub message: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[non_exhaustive]
pub struct Event {
    pub generation: u64,
    pub sequence: u64,
    pub resource: String,
    pub resource_kind: String,
    pub transition: String,
    pub observed_at: DateTime<Utc>,
    pub principal: Option<String>,
    pub operation_id: Option<String>,
    pub observation: Value,
}

impl From<substrate_wire::Event> for Event {
    fn from(value: substrate_wire::Event) -> Self {
        let operation_id = match value.cause {
            substrate_wire::EventCause::Operation { operation } => Some(operation),
            substrate_wire::EventCause::Control { .. } => None,
        };
        Self {
            generation: value.generation,
            sequence: value.seq,
            resource: value.resource,
            resource_kind: value.resource_kind,
            transition: value.transition,
            observed_at: value.observed_at,
            principal: value.principal,
            operation_id,
            observation: value.observation,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[non_exhaustive]
pub struct EventPage {
    pub source_scope: String,
    pub generation: u64,
    pub events: Vec<Event>,
    pub next_cursor: String,
    pub through_sequence: u64,
    pub first_retained_sequence: Option<u64>,
}

impl From<substrate_wire::EventPage> for EventPage {
    fn from(value: substrate_wire::EventPage) -> Self {
        Self {
            source_scope: value.source_scope,
            generation: value.generation,
            events: value.items.into_iter().map(Into::into).collect(),
            next_cursor: value.next_cursor,
            through_sequence: value.through_seq,
            first_retained_sequence: value.first_retained_seq,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[non_exhaustive]
pub enum OperationState {
    Refused,
    Accepted,
    Unknown,
    Terminal,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[non_exhaustive]
pub struct Operation {
    pub id: String,
    pub kind: String,
    pub state: OperationState,
    pub resource: Option<String>,
    pub result: Option<Value>,
    pub refusal: Option<Refusal>,
}

/// One point-in-time resource measurement returned by `/v1/metrics`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "resource_kind", rename_all = "lowercase")]
pub enum MetricsObservation {
    Exec {
        exec: String,
        usage: substrate_wire::ExecUsage,
    },
    Workspace {
        workspace: String,
        storage: substrate_wire::StorageUsage,
    },
}

impl From<substrate_wire::MetricsObservation> for MetricsObservation {
    fn from(value: substrate_wire::MetricsObservation) -> Self {
        match value {
            substrate_wire::MetricsObservation::Exec { exec, usage } => Self::Exec { exec, usage },
            substrate_wire::MetricsObservation::Workspace { workspace, storage } => {
                Self::Workspace { workspace, storage }
            }
        }
    }
}

/// One latest-wins metrics stream sample.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[non_exhaustive]
pub struct MetricsSample {
    pub exec: String,
    pub usage: substrate_wire::ExecUsage,
}

impl From<substrate_wire::OperationRecord> for Operation {
    fn from(value: substrate_wire::OperationRecord) -> Self {
        let (result, refusal) = match value.outcome {
            Some(substrate_wire::OperationOutcome::Success { result }) => (Some(result), None),
            Some(substrate_wire::OperationOutcome::Error { error }) => (None, Some(error.into())),
            None => (None, None),
        };
        let state = match value.state {
            substrate_wire::OperationState::Refused => OperationState::Refused,
            substrate_wire::OperationState::Accepted => OperationState::Accepted,
            substrate_wire::OperationState::Unknown => OperationState::Unknown,
            substrate_wire::OperationState::Terminal => OperationState::Terminal,
        };
        Self {
            id: value.operation,
            kind: value.operation_kind,
            state,
            resource: value.resource,
            result,
            refusal,
        }
    }
}

/// Required bounds for one command or raw-pipe process.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExecutionPolicy {
    pub(crate) timeout: Duration,
    pub(crate) cpu_time: Duration,
    pub(crate) memory_bytes: u64,
    pub(crate) processes: u32,
    pub(crate) output_bytes: u64,
}

impl ExecutionPolicy {
    pub fn builder() -> ExecutionPolicyBuilder {
        ExecutionPolicyBuilder::default()
    }

    pub(crate) fn wire(&self) -> Result<substrate_wire::ExecLimits, &'static str> {
        Ok(substrate_wire::ExecLimits {
            timeout_ms: u64::try_from(self.timeout.as_millis())
                .map_err(|_| "timeout exceeds the wire range")?,
            output_bytes: self.output_bytes,
            processes: self.processes,
            memory_bytes: self.memory_bytes,
            cpu_millis: u64::try_from(self.cpu_time.as_millis())
                .map_err(|_| "CPU time exceeds the wire range")?,
        })
    }
}

#[derive(Debug, Default)]
#[must_use]
pub struct ExecutionPolicyBuilder {
    timeout: Option<Duration>,
    cpu_time: Option<Duration>,
    memory_bytes: Option<u64>,
    processes: Option<u32>,
    output_bytes: Option<u64>,
}

impl ExecutionPolicyBuilder {
    pub fn timeout(mut self, value: Duration) -> Self {
        self.timeout = Some(value);
        self
    }

    pub fn cpu_time(mut self, value: Duration) -> Self {
        self.cpu_time = Some(value);
        self
    }

    pub fn memory_bytes(mut self, value: u64) -> Self {
        self.memory_bytes = Some(value);
        self
    }

    pub fn processes(mut self, value: u32) -> Self {
        self.processes = Some(value);
        self
    }

    pub fn output_bytes(mut self, value: u64) -> Self {
        self.output_bytes = Some(value);
        self
    }

    pub fn build(self) -> Result<ExecutionPolicy, crate::SdkError> {
        let policy = ExecutionPolicy {
            timeout: self
                .timeout
                .ok_or(crate::SdkError::Builder { field: "timeout" })?,
            cpu_time: self
                .cpu_time
                .ok_or(crate::SdkError::Builder { field: "cpu_time" })?,
            memory_bytes: self.memory_bytes.ok_or(crate::SdkError::Builder {
                field: "memory_bytes",
            })?,
            processes: self
                .processes
                .ok_or(crate::SdkError::Builder { field: "processes" })?,
            output_bytes: self.output_bytes.ok_or(crate::SdkError::Builder {
                field: "output_bytes",
            })?,
        };
        if policy.timeout.is_zero()
            || policy.cpu_time.is_zero()
            || policy.timeout > crate::MAX_EXEC_DURATION
            || policy.cpu_time > crate::MAX_EXEC_DURATION
            || policy.memory_bytes < crate::MIN_EXEC_MEMORY_BYTES
            || policy.memory_bytes > crate::MAX_EXEC_MEMORY_BYTES
            || policy.processes == 0
            || policy.processes > crate::MAX_EXEC_PROCESSES
            || policy.output_bytes == 0
            || policy.output_bytes > crate::MAX_IO_BYTES
        {
            return Err(crate::SdkError::Protocol(
                "execution-policy value is outside its contract bound".to_owned(),
            ));
        }
        policy
            .wire()
            .map_err(|message| crate::SdkError::Protocol(message.to_owned()))?;
        Ok(policy)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BaselineEnvironment {
    Lang,
    Locale,
    Path,
    Terminal,
    TimeZone,
}

impl From<BaselineEnvironment> for substrate_wire::BaselineEnvironment {
    fn from(value: BaselineEnvironment) -> Self {
        match value {
            BaselineEnvironment::Lang => Self::Lang,
            BaselineEnvironment::Locale => Self::LcAll,
            BaselineEnvironment::Path => Self::Path,
            BaselineEnvironment::Terminal => Self::Term,
            BaselineEnvironment::TimeZone => Self::Tz,
        }
    }
}

#[derive(Debug, Deserialize)]
pub(crate) struct EventStreamFrame {
    pub kind: String,
    pub page: Option<substrate_wire::EventPage>,
    pub code: Option<String>,
    pub cursor: Option<String>,
}

#[cfg(feature = "linked-daemon")]
#[derive(Debug, Serialize)]
pub(crate) struct LinkedChildConfig {
    pub allow_unrecorded_sessions: bool,
    pub socket: String,
    pub state: String,
    pub workspaces: String,
    pub deployment: String,
    pub uid: u32,
    pub cgroup_root: Option<String>,
    pub bubblewrap: String,
    pub event_retention: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub image_store: Option<String>,
}

#[cfg(feature = "linked-daemon")]
impl<'de> Deserialize<'de> for LinkedChildConfig {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        #[derive(Deserialize)]
        struct Fields {
            #[serde(default)]
            allow_unrecorded_sessions: bool,
            socket: String,
            state: String,
            workspaces: String,
            deployment: String,
            uid: u32,
            cgroup_root: Option<String>,
            bubblewrap: String,
            event_retention: u64,
            #[serde(default)]
            image_store: Option<String>,
        }
        let fields = Fields::deserialize(deserializer)?;
        Ok(Self {
            allow_unrecorded_sessions: fields.allow_unrecorded_sessions,
            socket: fields.socket,
            state: fields.state,
            workspaces: fields.workspaces,
            deployment: fields.deployment,
            uid: fields.uid,
            cgroup_root: fields.cgroup_root,
            bubblewrap: fields.bubblewrap,
            event_retention: fields.event_retention,
            image_store: fields.image_store,
        })
    }
}

/// The restart policy of a workload (ADR 0056 decision 2). Bundle `0.33.0` serves `Never` alone;
/// a later bundle adds variants, so a match on it keeps a wildcard arm.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
#[non_exhaustive]
pub enum WorkloadRestart {
    /// The run is not started again when it ends.
    #[default]
    Never,
}

impl From<WorkloadRestart> for substrate_wire::WorkloadRestart {
    fn from(value: WorkloadRestart) -> Self {
        match value {
            WorkloadRestart::Never => Self::Never,
        }
    }
}

impl From<substrate_wire::WorkloadRestart> for WorkloadRestart {
    fn from(value: substrate_wire::WorkloadRestart) -> Self {
        match value {
            substrate_wire::WorkloadRestart::Never => Self::Never,
        }
    }
}

/// What the daemon's supervisor saw of a workload (ADR 0056 decision 5).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
#[non_exhaustive]
pub enum WorkloadState {
    Starting,
    Running,
    Stopping,
    Stopped,
    Exited,
    Failed,
}

impl From<substrate_wire::WorkloadState> for WorkloadState {
    fn from(value: substrate_wire::WorkloadState) -> Self {
        match value {
            substrate_wire::WorkloadState::Starting => Self::Starting,
            substrate_wire::WorkloadState::Running => Self::Running,
            substrate_wire::WorkloadState::Stopping => Self::Stopping,
            substrate_wire::WorkloadState::Stopped => Self::Stopped,
            substrate_wire::WorkloadState::Exited => Self::Exited,
            substrate_wire::WorkloadState::Failed => Self::Failed,
        }
    }
}

/// Why the last run of a workload ended (ADR 0056 decision 4).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
#[non_exhaustive]
pub enum WorkloadExitCause {
    Exit,
    Signal,
    Limit,
    Stop,
    DaemonRestart,
    StartFailed,
}

impl From<substrate_wire::WorkloadExitCause> for WorkloadExitCause {
    fn from(value: substrate_wire::WorkloadExitCause) -> Self {
        match value {
            substrate_wire::WorkloadExitCause::Exit => Self::Exit,
            substrate_wire::WorkloadExitCause::Signal => Self::Signal,
            substrate_wire::WorkloadExitCause::Limit => Self::Limit,
            substrate_wire::WorkloadExitCause::Stop => Self::Stop,
            substrate_wire::WorkloadExitCause::DaemonRestart => Self::DaemonRestart,
            substrate_wire::WorkloadExitCause::StartFailed => Self::StartFailed,
        }
    }
}

/// The last end of a workload's run.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[non_exhaustive]
pub struct WorkloadExit {
    pub code: Option<i32>,
    pub signal: Option<String>,
    pub at: DateTime<Utc>,
    pub cause: WorkloadExitCause,
}

impl From<substrate_wire::WorkloadLastExit> for WorkloadExit {
    fn from(value: substrate_wire::WorkloadLastExit) -> Self {
        Self {
            code: value.code,
            signal: value.signal,
            at: value.at,
            cause: value.cause.into(),
        }
    }
}

/// A workload record (ADR 0056 decision 4): its spec without `env` values, and its status.
/// `state` is `None` where the daemon cannot answer, never "running".
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[non_exhaustive]
pub struct WorkloadObservation {
    pub id: String,
    pub name: String,
    /// The digest of the image every run is bound on.
    pub image: String,
    pub argv: Vec<String>,
    pub cwd: String,
    /// The names `env` sets; the daemon answers no value.
    pub env_names: Vec<String>,
    pub restart: WorkloadRestart,
    pub limits: substrate_wire::WorkloadLimits,
    pub labels: BTreeMap<String, String>,
    pub desired: substrate_wire::WorkloadDesired,
    pub state: Option<WorkloadState>,
    pub probed_at: Option<DateTime<Utc>>,
    pub restarts: u64,
    pub last_exit: Option<WorkloadExit>,
    pub applied: Option<substrate_wire::WorkloadApplied>,
    pub created_at: DateTime<Utc>,
}

impl From<substrate_wire::Workload> for WorkloadObservation {
    fn from(value: substrate_wire::Workload) -> Self {
        Self {
            id: value.id,
            name: value.name,
            image: value.image.digest,
            argv: value.argv,
            cwd: value.cwd,
            env_names: value.env_names,
            restart: value.restart.into(),
            limits: value.limits,
            labels: value.labels,
            desired: value.desired,
            state: value.observed.map(|observed| observed.state.into()),
            probed_at: value.observed.map(|observed| observed.probed_at),
            restarts: value.restarts,
            last_exit: value.last_exit.map(Into::into),
            applied: value.applied,
            created_at: value.created_at,
        }
    }
}

/// One `workload.*` event of one workload (ADR 0056 decision 9). It carries no `env` and no log
/// byte.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[non_exhaustive]
pub struct WorkloadEvent {
    pub sequence: u64,
    pub workload: String,
    /// `workload.deployed`, `.running`, `.exited`, `.failed`, `.stopping`, `.stopped` or
    /// `.deleted` in bundle `0.33.0`.
    pub transition: String,
    pub observed_at: DateTime<Utc>,
    pub operation_id: Option<String>,
    pub state: Option<WorkloadState>,
    pub restarts: u64,
    pub last_exit: Option<WorkloadExit>,
    /// The refusal code of a relaunch that ended `failed`.
    pub refusal: Option<String>,
}

impl TryFrom<Event> for WorkloadEvent {
    type Error = crate::SdkError;

    fn try_from(value: Event) -> Result<Self, Self::Error> {
        let observation: substrate_wire::WorkloadTransition =
            serde_json::from_value(value.observation)
                .map_err(|error| crate::SdkError::Protocol(error.to_string()))?;
        Ok(Self {
            sequence: value.sequence,
            workload: value.resource,
            transition: value.transition,
            observed_at: value.observed_at,
            operation_id: value.operation_id,
            state: observation.state.map(Into::into),
            restarts: observation.restarts,
            last_exit: observation.last_exit.map(Into::into),
            refusal: observation.refusal,
        })
    }
}

/// The events of one workload on one page of the event feed, and the cursor that follows the
/// page whether or not it held one of them.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[non_exhaustive]
pub struct WorkloadEventPage {
    pub events: Vec<WorkloadEvent>,
    pub next_cursor: String,
}

#[cfg(test)]
mod tests {
    use super::Machine;
    use substrate_wire::{
        CapabilityFacts, CapabilitySnapshot, ConfinementFamily, ConfinementProperty, HostDriverKind,
    };

    fn machine(facts: CapabilityFacts) -> Machine {
        Machine::from(CapabilitySnapshot {
            snapshot: "sha256:00".to_owned(),
            driver: HostDriverKind::Host,
            driver_version: "0.0.0".to_owned(),
            config_generation: 1,
            probed_at: chrono::DateTime::UNIX_EPOCH,
            valid_until: None,
            facts,
            withheld: Vec::new(),
        })
    }

    /// Design 30 § 4.3: a published `true` is served or proved; an absent fact is neither, and
    /// the helpers keep the wire order rather than the order facts were set in.
    #[test]
    fn the_machine_names_the_served_families_and_proved_properties_in_wire_order() {
        assert!(
            machine(CapabilityFacts::default())
                .served_families()
                .is_empty()
        );
        assert!(
            machine(CapabilityFacts::default())
                .proved_properties()
                .is_empty()
        );
        let facts = CapabilityFacts {
            confinement_family_audit: Some(true),
            confinement_family_workspace: Some(true),
            confinement_family_limits: None,
            confinement_private_tmpdir: Some(true),
            confinement_whole_tree_kill: Some(true),
            ..CapabilityFacts::default()
        };
        let machine = machine(facts);
        assert_eq!(
            machine.served_families(),
            [ConfinementFamily::Workspace, ConfinementFamily::Audit]
        );
        assert_eq!(
            machine.proved_properties(),
            [
                ConfinementProperty::WholeTreeKill,
                ConfinementProperty::PrivateTmpdir
            ]
        );
    }
}
