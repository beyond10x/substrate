#![forbid(unsafe_code)]
#![allow(clippy::missing_errors_doc)] // The crate is an internal persistence boundary.

use parking_lot::{Mutex, RwLock};
use rusqlite::Connection;
use substrate_wire::{
    OPERATION_LEDGER_GLOBAL_MAX_BYTES, OPERATION_LEDGER_GLOBAL_MAX_ROWS,
    OPERATION_LEDGER_SUBJECT_MAX_BYTES, OPERATION_LEDGER_SUBJECT_MAX_ROWS,
};
use thiserror::Error;

mod backend;
mod events;
mod execs;
mod host_processes;
mod images;
mod leases;
mod operations;
mod process_events;
mod recovery;
mod result_bound;
mod schema;
mod sessions;
mod snapshots;
mod workloads;
mod workspaces;

#[cfg(test)]
mod tests;

pub use backend::{
    BackendObject, BackendObjectKind, BackendObjectName, BackendObjectRole, BackendReservation,
    BackendUidBinding,
};
pub use events::{CommitEffect, CommitEffectSink, EventCursorError};
pub use execs::{ExecRetireReservation, ExecWrite, StoredExec, WorkspaceExecState};
pub use host_processes::{
    DEFAULT_HOST_PROCESS_MAX_PAGE, DEFAULT_HOST_PROCESS_RETAIN_ENDED_COUNT,
    DEFAULT_HOST_PROCESS_RETAIN_ENDED_MS, DEFAULT_HOST_PROCESS_SUBJECT_MAX_LIVE,
    DEFAULT_MAX_PROCESS_TIMEOUT_MS, DueHostProcess, HOST_PROCESS_CONFINEMENT, HOST_PROCESS_PROFILE,
    HOST_PROCESS_RENEW_KIND, HOST_PROCESS_START_KIND, HOST_PROCESS_STOP_KIND,
    HOST_PROCESS_SUPERVISOR_ACTOR, HostProcessDeadline, HostProcessDeadlineSource, HostProcessEnd,
    HostProcessEndedBy, HostProcessExit, HostProcessFilter, HostProcessLease,
    HostProcessLeaseRequest, HostProcessLimits, HostProcessPage, HostProcessRecord,
    HostProcessRefusal, HostProcessRenewal, HostProcessStartReservation, HostProcessState,
    HostProcessStopReservation, HostProcessTransition, NewHostProcess,
};
pub use images::{ImageRecord, ImageUsage, StaleImage};
pub use leases::{ExpiredLease, LeaseClock, LeaseResource, NewLease};
pub use operations::{
    NewOperation, OperationCapacity, Reservation, ResourceCapacity, StoredAnswer,
};
pub use process_events::{ProcessStreamEvent, ProcessStreamEvents};
pub use recovery::{RecoveryExec, RecoveryWorkspace};
pub use result_bound::{
    RESULT_UNRECORDED_MESSAGE, RESULT_UNRECORDED_STATUS, members_within_bounds, result_unrecorded,
    widest_unrecorded_outcome_json_bytes,
};
pub use sessions::{
    NewSessionAuthority, SessionAttachmentClaim, SessionAuthorityLookup, SessionAuthorityMint,
    SessionRetireReservation,
};
pub use snapshots::SnapshotReadError;
pub use workloads::{WorkloadEvent, WorkloadRow, WorkloadStep};
pub use workspaces::{
    PendingWorkspaceDestroy, Tombstone, WorkspaceAdmission, WorkspaceAdoptReservation,
    WorkspaceDestroyReservation, WorkspaceObservationWrite, WorkspaceRootHolder, adopt_not_found,
};

/// The schema version this binary opens: stamped into the database's `user_version` once every
/// migration has run, and compared by the daemon's readiness check (ADR 0045).
///
/// 2 adds the `backend_objects` table (design 34 § 4); 3 adds the `images` table (ADR 0055); 4
/// adds the `workloads` and `image_holds` tables (ADR 0056).
pub const SCHEMA_VERSION: i64 = 4;

pub const DEFAULT_OPERATION_SUBJECT_MAX_ROWS: u64 = OPERATION_LEDGER_SUBJECT_MAX_ROWS;

pub const DEFAULT_OPERATION_SUBJECT_MAX_BYTES: u64 = OPERATION_LEDGER_SUBJECT_MAX_BYTES;

pub const DEFAULT_OPERATION_GLOBAL_MAX_ROWS: u64 = OPERATION_LEDGER_GLOBAL_MAX_ROWS;

pub const DEFAULT_OPERATION_GLOBAL_MAX_BYTES: u64 = OPERATION_LEDGER_GLOBAL_MAX_BYTES;

pub const DEFAULT_OPERATION_MAX_ROW_BYTES: u64 = 1024 * 1024;

pub const DEFAULT_OPERATION_TERMINAL_HEADROOM_BYTES: u64 = 512 * 1024;

/// The longest `terminal_at` a success completion within
/// [`StoreConfig::success_result_json_bytes`] may carry: an RFC 3339 instant with nanoseconds and
/// a numeric offset, `2026-11-23T12:34:56.123456789+00:00`.
pub const OPERATION_TERMINAL_AT_MAX_BYTES: u64 = 35;

/// What the row accounting charges for a recorded response status (`operation_row_bytes`).
const OPERATION_RESPONSE_STATUS_BYTES: u64 = 8;

/// The bytes of `{"kind":"success","result":}`, the outcome a success result is recorded inside.
const OPERATION_SUCCESS_OUTCOME_ENVELOPE_BYTES: u64 = 28;

pub const DEFAULT_SNAPSHOT_MAX_WORKSPACES: u64 = 1_024;

pub const DEFAULT_SNAPSHOT_MAX_EXECS: u64 = 2_048;

pub const DEFAULT_SNAPSHOT_MAX_PROVENANCE_EVENTS: u64 = 1_024;

pub const DEFAULT_SNAPSHOT_PRUNE_BATCH_SIZE: u64 = 32;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct StoreConfig {
    pub event_retention: u64,
    pub operation_subject_max_rows: u64,
    pub operation_subject_max_bytes: u64,
    pub operation_global_max_rows: u64,
    pub operation_global_max_bytes: u64,
    pub operation_max_row_bytes: u64,
    pub operation_terminal_headroom_bytes: u64,
    pub snapshot_max_workspaces: u64,
    pub snapshot_max_execs: u64,
    pub snapshot_max_provenance_events: u64,
    pub snapshot_prune_batch_size: u64,
}

impl Default for StoreConfig {
    fn default() -> Self {
        Self {
            event_retention: 10_000,
            operation_subject_max_rows: DEFAULT_OPERATION_SUBJECT_MAX_ROWS,
            operation_subject_max_bytes: DEFAULT_OPERATION_SUBJECT_MAX_BYTES,
            operation_global_max_rows: DEFAULT_OPERATION_GLOBAL_MAX_ROWS,
            operation_global_max_bytes: DEFAULT_OPERATION_GLOBAL_MAX_BYTES,
            operation_max_row_bytes: DEFAULT_OPERATION_MAX_ROW_BYTES,
            operation_terminal_headroom_bytes: DEFAULT_OPERATION_TERMINAL_HEADROOM_BYTES,
            snapshot_max_workspaces: DEFAULT_SNAPSHOT_MAX_WORKSPACES,
            snapshot_max_execs: DEFAULT_SNAPSHOT_MAX_EXECS,
            snapshot_max_provenance_events: DEFAULT_SNAPSHOT_MAX_PROVENANCE_EVENTS,
            snapshot_prune_batch_size: DEFAULT_SNAPSHOT_PRUNE_BATCH_SIZE,
        }
    }
}

impl StoreConfig {
    /// The largest success result, in bytes of compact JSON, that an accepted operation can
    /// always record as its terminal outcome.
    ///
    /// Acceptance reserves [`StoreConfig::operation_terminal_headroom_bytes`] for everything the
    /// terminal update adds to the row, and a completion that needs more is rolled back (ADR
    /// 0005). Besides the result, a success adds its `terminal_at`, its response status and the
    /// outcome's envelope. This is what is left for the result when the completion names the
    /// resource the acceptance named and its `terminal_at` is at most
    /// [`OPERATION_TERMINAL_AT_MAX_BYTES`] long. A caller holds a result to this before it
    /// completes, so the completion cannot fail for size.
    #[must_use]
    pub const fn success_result_json_bytes(&self) -> u64 {
        self.operation_terminal_headroom_bytes.saturating_sub(
            OPERATION_TERMINAL_AT_MAX_BYTES
                + OPERATION_RESPONSE_STATUS_BYTES
                + OPERATION_SUCCESS_OUTCOME_ENVELOPE_BYTES,
        )
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct Scope {
    pub deployment: String,
    pub subject: String,
}

pub struct Store {
    connection: Mutex<Connection>,
    event_retention: u64,
    config: StoreConfig,
    effect_sink: RwLock<Option<std::sync::Arc<dyn CommitEffectSink>>>,
    /// The daemon run each host-process record started from now on belongs to
    /// ([`Store::set_host_process_run`]); unset, a record carries none.
    host_process_run: RwLock<Option<String>>,
}

#[derive(Debug, Error)]
pub enum StoreError {
    #[error("terminal capture contradicts the durable selection")]
    CaptureViolation,
    #[error("operation {0} is not in an accepted state")]
    NotAccepted(String),
    #[error("stored JSON is invalid: {0}")]
    Json(#[from] serde_json::Error),
    #[error("state database failure: {0}")]
    Sql(#[from] rusqlite::Error),
    #[error("stored timestamp is invalid: {0}")]
    Time(#[from] chrono::ParseError),
    #[error("stored response status is outside the HTTP range")]
    StatusRange,
    #[error("lease is absent")]
    LeaseAbsent,
    #[error("lease is expired")]
    LeaseExpired,
    #[error("lease clock is unavailable")]
    LeaseClockUnavailable,
    #[error("lease authority does not match its operation")]
    LeaseAuthorityMismatch,
    #[error("workspace is not ready for this operation")]
    WorkspaceFrozen,
    #[error("stored integer is outside the supported range")]
    IntegerRange,
    #[error("event retention must be nonzero")]
    InvalidEventRetention,
    #[error("operation ledger configuration values must be nonzero and internally consistent")]
    InvalidStoreConfig,
    /// ADR 0053 decision 8: a store whose terminal headroom cannot hold a row that ends with
    /// `operation.result-unrecorded` does not open, since such a row could stay accepted.
    #[error(
        "operation terminal headroom of {configured} bytes is below the {required} bytes a row \
         needs to end with operation.result-unrecorded"
    )]
    OperationTerminalHeadroomBelowUnrecorded { configured: u64, required: u64 },
    /// ADR 0053 decision 8: an accepted operation's id is at most 128 characters of the wire's
    /// operation-id alphabet, which is ASCII, so as many bytes, and its row can end with the
    /// widest `operation.result-unrecorded` outcome. The wire's minimum of 16 characters is the
    /// wire's rule and not the store's.
    #[error(
        "operation id is not accepted: at most {max} characters, each an ASCII letter, a digit, \
         `_` or `-`"
    )]
    OperationIdInvalid { max: usize },
    /// ADR 0053 decision 8: an accepted operation names a resource of at most `max` bytes, the
    /// length of an identifier the daemon mints, which the least terminal headroom counts. It
    /// refuses an acceptance, and a terminal update, which rolls back and leaves the row as it
    /// was. A refused row is not held to it.
    #[error("operation resource of {bytes} bytes is longer than {max} bytes")]
    OperationResourceTooLong { bytes: usize, max: usize },
    #[error("operation ledger capacity is exhausted: {0:?}")]
    OperationCapacity(OperationCapacity),
    #[error("configured operation ledger capacity is below durable occupancy: {0:?}")]
    OperationOccupancy(OperationCapacity),
    #[error("operation {0} terminal representation exceeds its reserved headroom")]
    OperationTerminalHeadroom(String),
    #[error("configured current-resource capacity is below durable occupancy: {0:?}")]
    ResourceOccupancy(ResourceCapacity),
    #[error("legacy store exceeds the bounded automatic migration limit; run an offline migration")]
    OfflineMigrationRequired,
    #[error(
        "state database schema version {found} is newer than this binary's {supported}; refusing to open it"
    )]
    NewerSchema { found: i64, supported: i64 },
    #[error("snapshot retention or materialization limit is exhausted")]
    SnapshotLimit,
    #[error("event does not match the closed Substrate event union")]
    InvalidEventShape,
    #[error("stored session authority does not match its closed shape")]
    InvalidSessionAuthority,
    #[error("host process record invariant violated: {0}")]
    HostProcessInvariant(&'static str),
    #[error("backend object name {0} is already reserved in this deployment")]
    BackendNameHeld(String),
    #[error("stored backend object does not match its closed shape")]
    BackendObjectShape,
}

pub(crate) fn to_u64(value: i64) -> Result<u64, StoreError> {
    u64::try_from(value).map_err(|_| StoreError::IntegerRange)
}

pub(crate) fn to_i64(value: u64) -> Result<i64, StoreError> {
    i64::try_from(value).map_err(|_| StoreError::IntegerRange)
}
