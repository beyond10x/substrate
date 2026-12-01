//! The workload client (ADR 0056 and ADR 0059, bundles `0.33.0` to `0.35.0`): a deploy built by
//! [`WorkloadBuilder`], a read and a list, a stop, a start, a restart, a lease renewal and a
//! delete, the log ring, and the `workload.*` events of one workload. Every mutation is keyed by an operation id and replays its stored outcome on a retry.

use std::collections::BTreeMap;

use crate::transport::{IdKind, id_segment};
use crate::{
    Client, SdkError, WorkloadEvent, WorkloadEventPage, WorkloadObservation, WorkloadRestart,
};

/// A deploy of one workload (ADR 0056 decision 2), from [`Client::workload`]. `image`, `argv` and
/// `limits` are required. A clone sends the same request, under the same operation id when one
/// was named.
#[derive(Clone)]
#[must_use]
pub struct WorkloadBuilder {
    client: Client,
    name: String,
    image: Option<String>,
    argv: Vec<String>,
    cwd: Option<String>,
    env: BTreeMap<String, String>,
    restart: WorkloadRestart,
    limits: Option<substrate_wire::WorkloadLimits>,
    labels: BTreeMap<String, String>,
    apertures: Vec<String>,
    lease: Option<std::time::Duration>,
    user: Option<substrate_wire::WorkloadUser>,
    stop: substrate_wire::WorkloadStopSpec,
    operation_id: Option<String>,
}

impl WorkloadBuilder {
    /// The digest of the image every run is bound on.
    pub fn image(mut self, digest: impl Into<String>) -> Self {
        self.image = Some(digest.into());
        self
    }

    /// The program and its arguments, as one list.
    pub fn argv(mut self, argv: impl IntoIterator<Item = impl Into<String>>) -> Self {
        self.argv = argv.into_iter().map(Into::into).collect();
        self
    }

    /// The absolute working directory of every run in the image's view; `/` when not named.
    pub fn cwd(mut self, path: impl Into<String>) -> Self {
        self.cwd = Some(path.into());
        self
    }

    /// One variable of the run's closed environment. `env` is not secret: the daemon keeps it
    /// for a relaunch and answers its names only.
    pub fn env(mut self, name: impl Into<String>, value: impl Into<String>) -> Self {
        self.env.insert(name.into(), value.into());
        self
    }

    /// The restart policy; [`WorkloadRestart::Never`] when not named.
    pub fn restart(mut self, restart: WorkloadRestart) -> Self {
        self.restart = restart;
        self
    }

    /// The bounds of every run: processes, memory and a CPU rate in millicores.
    pub fn limits(mut self, limits: substrate_wire::WorkloadLimits) -> Self {
        self.limits = Some(limits);
        self
    }

    pub fn label(mut self, key: impl Into<String>, value: impl Into<String>) -> Self {
        self.labels.insert(key.into(), value.into());
        self
    }

    /// One aperture of the host by name, appended to those named before. One aperture is sent
    /// as the wire's `aperture`, several as its `apertures` list.
    pub fn aperture(mut self, name: impl Into<String>) -> Self {
        self.apertures.push(name.into());
        self
    }

    /// The lease of the workload, whole milliseconds of 1,000 to 86,400,000: unless renewed
    /// ([`Client::renew_workload_lease`]), the daemon stops the workload once it ends. No lease
    /// when not named.
    pub fn lease(mut self, ttl: std::time::Duration) -> Self {
        self.lease = Some(ttl);
        self
    }

    /// The user every run is mapped to: that one uid and gid, each 0 to
    /// [`substrate_wire::MAX_WORKLOAD_USER_ID`], mapped to the daemon's own. The daemon's own
    /// ids when not named.
    pub fn user(mut self, uid: u32, gid: u32) -> Self {
        self.user = Some(substrate_wire::WorkloadUser { uid, gid });
        self
    }

    /// The signal every stop of the workload delivers first; `SIGTERM` when not named.
    pub fn stop_signal(mut self, signal: substrate_wire::WorkloadStopSignal) -> Self {
        self.stop.signal = Some(signal);
        self
    }

    /// How long a stop waits after its signal before `cgroup.kill`, whole milliseconds of 0 to
    /// [`substrate_wire::MAX_WORKLOAD_STOP_GRACE_MS`];
    /// [`substrate_wire::WORKLOAD_STOP_GRACE_MS`] when not named.
    pub fn stop_grace(mut self, grace: std::time::Duration) -> Self {
        self.stop.grace_ms = Some(whole_millis(grace));
        self
    }

    /// The operation id the deploy is sent under; a fresh one when not named.
    pub fn operation_id(mut self, operation_id: impl Into<String>) -> Self {
        self.operation_id = Some(operation_id.into());
        self
    }

    /// Sends the deploy. A deploy sent again under its operation id answers the workload of the
    /// first.
    ///
    /// # Errors
    ///
    /// [`SdkError::Builder`] before anything is sent when `image`, `argv` or `limits` is not
    /// named; the daemon's refusals otherwise.
    pub async fn deploy(self) -> Result<WorkloadObservation, SdkError> {
        let image = self.image.ok_or(SdkError::Builder { field: "image" })?;
        if self.argv.is_empty() {
            return Err(SdkError::Builder { field: "argv" });
        }
        let limits = self.limits.ok_or(SdkError::Builder { field: "limits" })?;
        let (aperture, apertures) = crate::aperture_selection(self.apertures);
        let input = substrate_wire::WorkloadDeployInput {
            name: self.name,
            image: substrate_wire::ImageRef { digest: image },
            argv: self.argv,
            cwd: self.cwd,
            env: self.env,
            restart: self.restart.into(),
            limits,
            labels: self.labels,
            aperture,
            apertures,
            lease_ttl: self.lease.map(whole_millis),
            user: self.user,
            stop: (self.stop != substrate_wire::WorkloadStopSpec::default()).then_some(self.stop),
        };
        let (_, workload): (_, substrate_wire::Workload) = self
            .client
            .mutation("POST", "/v1/workloads", &input, self.operation_id)
            .await?;
        Ok(workload.into())
    }
}

impl Client {
    /// A deploy of the workload `name`, unique among the subject's workloads.
    pub fn workload(&self, name: impl Into<String>) -> WorkloadBuilder {
        WorkloadBuilder {
            client: self.clone(),
            name: name.into(),
            image: None,
            argv: Vec::new(),
            cwd: None,
            env: BTreeMap::new(),
            restart: WorkloadRestart::default(),
            limits: None,
            labels: BTreeMap::new(),
            apertures: Vec::new(),
            lease: None,
            user: None,
            stop: substrate_wire::WorkloadStopSpec::default(),
            operation_id: None,
        }
    }

    /// The subject's workload `id`; another subject's is `workload.not-found`.
    pub async fn get_workload(&self, id: impl AsRef<str>) -> Result<WorkloadObservation, SdkError> {
        let path = format!(
            "/v1/workloads/{}",
            id_segment(IdKind::Workload, id.as_ref())?
        );
        let workload: substrate_wire::Workload = self.get(&path).await?;
        Ok(workload.into())
    }

    /// Every workload of the subject, oldest first.
    pub async fn list_workloads(&self) -> Result<Vec<WorkloadObservation>, SdkError> {
        let list: substrate_wire::WorkloadList = self.get("/v1/workloads").await?;
        Ok(list.items.into_iter().map(Into::into).collect())
    }

    /// Stops the workload `id`: desired `stopped`, its run signalled and its cgroup emptied. A
    /// stopped workload answers its record unchanged.
    pub async fn stop_workload(
        &self,
        id: impl AsRef<str>,
        operation_id: Option<String>,
    ) -> Result<WorkloadObservation, SdkError> {
        self.workload_verb(id.as_ref(), "stop", operation_id).await
    }

    /// Starts the stopped, exited or failed workload `id` as a new run; a workload in another
    /// state answers its record unchanged.
    pub async fn start_workload(
        &self,
        id: impl AsRef<str>,
        operation_id: Option<String>,
    ) -> Result<WorkloadObservation, SdkError> {
        self.workload_verb(id.as_ref(), "start", operation_id).await
    }

    /// Restarts the workload `id` under one operation: its run stopped, then a new run started,
    /// `restarts` counting it. A stop that fails starts nothing.
    pub async fn restart_workload(
        &self,
        id: impl AsRef<str>,
        operation_id: Option<String>,
    ) -> Result<WorkloadObservation, SdkError> {
        self.workload_verb(id.as_ref(), "restart", operation_id)
            .await
    }

    /// Renews the lease of the workload `id` to end `ttl` from now (1,000 to 86,400,000 whole
    /// milliseconds). A workload without a live lease is `lease.expired`.
    pub async fn renew_workload_lease(
        &self,
        id: impl AsRef<str>,
        ttl: std::time::Duration,
        operation_id: Option<String>,
    ) -> Result<WorkloadObservation, SdkError> {
        let path = format!(
            "/v1/workloads/{}/lease/renew",
            id_segment(IdKind::Workload, id.as_ref())?
        );
        let input = substrate_wire::LeaseRenewInput {
            ttl_ms: whole_millis(ttl),
        };
        let (_, workload): (_, substrate_wire::Workload) =
            self.mutation("POST", &path, &input, operation_id).await?;
        Ok(workload.into())
    }

    /// Deletes the workload `id` with its log ring; a workload that may still have a process is
    /// `workload.not-stopped`.
    pub async fn delete_workload(
        &self,
        id: impl AsRef<str>,
        operation_id: Option<String>,
    ) -> Result<bool, SdkError> {
        let path = format!(
            "/v1/workloads/{}",
            id_segment(IdKind::Workload, id.as_ref())?
        );
        let (_, absent): (_, substrate_wire::WorkloadAbsence) = self
            .mutation(
                "DELETE",
                &path,
                &substrate_wire::EmptyInput {},
                operation_id,
            )
            .await?;
        Ok(absent.absent)
    }

    /// The newest lines of the workload's log ring, every run's stdout and stderr, at most
    /// [`substrate_wire::MAX_WORKLOAD_LOG_READ_BYTES`] of text.
    pub async fn workload_logs(
        &self,
        id: impl AsRef<str>,
    ) -> Result<substrate_wire::WorkloadLogs, SdkError> {
        let path = format!(
            "/v1/workloads/{}/logs",
            id_segment(IdKind::Workload, id.as_ref())?
        );
        self.get(&path).await
    }

    /// The `workload.*` events of the workload `id` on one page of at most `limit` events of the
    /// subject's feed, from its start or after `cursor`. A follower reads the next page after the
    /// page's `next_cursor`; a page without an event of the workload still answers how far the
    /// feed was read, its `through_sequence`.
    pub async fn workload_events(
        &self,
        id: impl AsRef<str>,
        cursor: Option<&str>,
        limit: u32,
    ) -> Result<WorkloadEventPage, SdkError> {
        let id = id.as_ref();
        let page = self.events(cursor, limit).await?;
        let events = page
            .events
            .into_iter()
            .filter(|event| event.resource_kind == "workload" && event.resource == id)
            .map(WorkloadEvent::try_from)
            .collect::<Result<_, _>>()?;
        Ok(WorkloadEventPage {
            events,
            next_cursor: page.next_cursor,
            through_sequence: page.through_sequence,
        })
    }

    async fn workload_verb(
        &self,
        id: &str,
        verb: &str,
        operation_id: Option<String>,
    ) -> Result<WorkloadObservation, SdkError> {
        let path = format!("/v1/workloads/{}/{verb}", id_segment(IdKind::Workload, id)?);
        let (_, workload): (_, substrate_wire::Workload) = self
            .mutation("POST", &path, &substrate_wire::EmptyInput {}, operation_id)
            .await?;
        Ok(workload.into())
    }
}

/// A lease or a grace in whole milliseconds; one beyond `u64` is sent as `u64::MAX`, which the
/// daemon refuses as out of bounds.
fn whole_millis(duration: std::time::Duration) -> u64 {
    u64::try_from(duration.as_millis()).unwrap_or(u64::MAX)
}
