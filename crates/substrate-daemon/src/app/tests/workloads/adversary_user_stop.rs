//! Adversarial cases of bundle `0.35.0` (story `workload-spec-names-its-user-and-stop`): the stop
//! a spec names, on the lease expiry, which the daemon runs under its maintenance deadline.

use std::sync::atomic::AtomicBool;

use substrate_host::{
    DispatchOutcome, Driver, DriverError, ExecObservation, Listed, WorkloadRun,
    WorkspaceDestroyProgress,
};
use substrate_wire::{
    CapabilitySnapshot, ExecOutputQuery, ExecSignalInput, ExecStartInput, FileAbsence,
    FileObservation, FileReadQuery, FileReadResult, LeaseObservation, OutputSlice, WorkloadApplied,
    Workspace, WorkspaceCreateInput,
};

use super::*;

/// The in-memory workload driver, whose stop takes the spec's whole grace before it acts, as the
/// host driver's stop does for a program that has not left when its signal arrived: the host's
/// `stop_run` polls the cgroup until the grace ends and only then sends `cgroup.kill`.
struct GraceTaking {
    inner: Arc<dyn Driver>,
    /// Whether a stop waited its whole grace and then acted.
    completed: AtomicBool,
    /// The workloads whose stop waited its whole grace and then acted, in that order.
    ended: parking_lot::Mutex<Vec<String>>,
}

#[async_trait::async_trait]
impl Driver for GraceTaking {
    fn machine(&self) -> CapabilitySnapshot {
        self.inner.machine()
    }

    fn workload_cpu_ceiling_millicores(&self) -> Option<u64> {
        self.inner.workload_cpu_ceiling_millicores()
    }

    async fn workload_start(&self, run: &WorkloadRun) -> Result<WorkloadApplied, DriverError> {
        self.inner.workload_start(run).await
    }

    fn workload_relaunch(&self, run: WorkloadRun) {
        self.inner.workload_relaunch(run);
    }

    async fn workload_stop(
        &self,
        id: &str,
        stop: substrate_wire::WorkloadStop,
    ) -> Result<Option<WorkloadRunEnd>, DriverError> {
        tokio::time::sleep(std::time::Duration::from_millis(stop.grace_ms)).await;
        let ended = self.inner.workload_stop(id, stop).await;
        self.completed.store(true, Ordering::SeqCst);
        self.ended.lock().push(id.to_owned());
        ended
    }

    async fn workload_clear(&self, id: &str) -> Result<(), DriverError> {
        self.inner.workload_clear(id).await
    }

    fn workload_observe(&self, id: &str) -> WorkloadObservation {
        self.inner.workload_observe(id)
    }

    fn workload_cgroup_exists(&self, id: &str) -> bool {
        self.inner.workload_cgroup_exists(id)
    }

    fn workload_logs(&self, id: &str, max_bytes: u64) -> (Vec<WorkloadLogLine>, u64) {
        self.inner.workload_logs(id, max_bytes)
    }

    fn workload_forget(&self, id: &str) {
        self.inner.workload_forget(id);
    }

    async fn image_upload_begin(
        &self,
        upload: &str,
        kind: substrate_wire::ImageKind,
    ) -> Result<(), DriverError> {
        self.inner.image_upload_begin(upload, kind).await
    }

    async fn image_upload_append(
        &self,
        upload: &str,
        blob: Option<&str>,
        offset: u64,
        bytes: &[u8],
    ) -> Result<u64, DriverError> {
        self.inner
            .image_upload_append(upload, blob, offset, bytes)
            .await
    }

    async fn image_upload_complete(
        &self,
        upload: &str,
        digest: &str,
        size_bytes: u64,
    ) -> Result<substrate_host::ImageUnpacked, DriverError> {
        self.inner
            .image_upload_complete(upload, digest, size_bytes)
            .await
    }

    async fn image_delete(&self, digest: &str) -> Result<(), DriverError> {
        self.inner.image_delete(digest).await
    }

    async fn shutdown(&self) -> Result<(), DriverError> {
        self.inner.shutdown().await
    }

    fn workspace_root_identity(&self, id: &str) -> Result<String, DriverError> {
        self.inner.workspace_root_identity(id)
    }

    async fn create_workspace(
        &self,
        id: &str,
        root_name: &str,
        input: &WorkspaceCreateInput,
    ) -> DispatchOutcome<Workspace> {
        self.inner.create_workspace(id, root_name, input).await
    }

    async fn observe_workspace(
        &self,
        id: &str,
        root_name: &str,
        previous: &Workspace,
    ) -> Result<Workspace, DriverError> {
        self.inner.observe_workspace(id, root_name, previous).await
    }

    async fn read_workspace_path(
        &self,
        workspace_id: &str,
        root_name: &str,
        path: &str,
        query: &FileReadQuery,
    ) -> Result<Listed<FileReadResult>, DriverError> {
        self.inner
            .read_workspace_path(workspace_id, root_name, path, query)
            .await
    }

    async fn write_workspace_file(
        &self,
        workspace_id: &str,
        root_name: &str,
        path: &str,
        content: &[u8],
    ) -> Result<FileObservation, DriverError> {
        self.inner
            .write_workspace_file(workspace_id, root_name, path, content)
            .await
    }

    async fn delete_workspace_file(
        &self,
        workspace_id: &str,
        root_name: &str,
        path: &str,
    ) -> Result<FileAbsence, DriverError> {
        self.inner
            .delete_workspace_file(workspace_id, root_name, path)
            .await
    }

    async fn destroy_workspace(
        &self,
        workspace_id: &str,
        root_name: &str,
    ) -> Result<WorkspaceDestroyProgress, DriverError> {
        self.inner.destroy_workspace(workspace_id, root_name).await
    }

    async fn start_exec(
        &self,
        id: &str,
        workspace_root_name: &str,
        input: &ExecStartInput,
    ) -> DispatchOutcome<ExecObservation> {
        self.inner.start_exec(id, workspace_root_name, input).await
    }

    async fn observe_exec(&self, id: &str) -> Result<ExecObservation, DriverError> {
        self.inner.observe_exec(id).await
    }

    async fn output(&self, id: &str, query: &ExecOutputQuery) -> Result<OutputSlice, DriverError> {
        self.inner.output(id, query).await
    }

    async fn signal(
        &self,
        id: &str,
        input: &ExecSignalInput,
    ) -> Result<ExecObservation, DriverError> {
        self.inner.signal(id, input).await
    }

    fn completed_execs(&self) -> Vec<ExecObservation> {
        self.inner.completed_execs()
    }

    fn set_exec_lease(&self, id: &str, lease: Option<LeaseObservation>) {
        self.inner.set_exec_lease(id, lease);
    }

    fn acknowledge_exec(&self, persisted: &ExecObservation) {
        self.inner.acknowledge_exec(persisted);
    }

    fn discard_superseded_exec(&self, id: &str) {
        self.inner.discard_superseded_exec(id);
    }
}

/// The `0.35.0` compatibility document: "Every stop of the workload (the stop route, the stop of
/// the restart route, a lease expiry ...) delivers the signal ..., waits the grace for the cgroup
/// to empty, then kills it with cgroup.kill", for any grace of 0 to `MAX_WORKLOAD_STOP_GRACE_MS`
/// (300,000). A grace one second longer than the maintenance deadline must not be cut off there:
/// the expiry's stop waits it, and the workload ends `stopped` by its lease. The round itself
/// must not wait for that stop. The maintenance deadline is shortened to 200 ms, so the grace is
/// 1.2 s and the case about as long; it needs the multi-threaded runtime for the round's store
/// calls, which cannot pause the clock.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn adversary_a_lease_expiry_waits_a_grace_longer_than_the_maintenance_deadline() {
    let (_directory, inner, _memory, store, clock) = workload_app_ahead(DEPLOYMENT);
    let driver = Arc::new(GraceTaking {
        inner: Arc::clone(&inner.driver),
        completed: AtomicBool::new(false),
        ended: parking_lot::Mutex::default(),
    });
    let mut app = App::with_authority(
        store,
        Arc::clone(&driver) as Arc<dyn Driver>,
        DEPLOYMENT,
        Arc::clone(&clock) as Arc<dyn crate::app::Authority>,
    )
    .expect("application");
    Arc::get_mut(&mut app)
        .expect("the one handle of a new application")
        .maintenance_driver_timeout = std::time::Duration::from_millis(200);
    let grace = app.maintenance_driver_timeout + std::time::Duration::from_secs(1);
    let grace_ms = u64::try_from(grace.as_millis()).expect("a grace in u64 milliseconds");
    assert!(grace_ms <= substrate_wire::MAX_WORKLOAD_STOP_GRACE_MS);
    upload(&app, SUBJECT).await;
    let mut leased = spec("long-grace");
    leased["lease_ttl"] = json!(1_000);
    leased["stop"] = json!({ "signal": "SIGTERM", "grace_ms": grace_ms });
    let (id, _) = deployed_as(&app, leased).await;
    *clock.ahead.lock() = chrono::Duration::milliseconds(1_001);
    let round = std::time::Instant::now();
    app.supervise_workloads().await;
    let waited = round.elapsed();
    assert!(
        waited < grace,
        "the round waited {waited:?} for the expiry's stop of grace {grace:?}"
    );
    app.workload_expiries.settled().await;
    let read = get(&app, SUBJECT, &id).await;
    assert!(
        driver.completed.load(Ordering::SeqCst),
        "the lease expiry's stop was cut off before its grace of {grace_ms} ms ended: {}",
        read.1
    );
    assert_eq!(
        read.1["result"]["observed"]["state"], "stopped",
        "{}",
        read.1
    );
    assert_eq!(
        read.1["result"]["last_exit"]["cause"], "lease-expired",
        "{}",
        read.1
    );
}

/// A lease expiry's stop holds no lock its workload shares with others while it waits its grace.
/// With one lock stripe every workload shares it: while one workload's expiry stop waits a grace
/// of 1.5 s, a read, a stop and a round of another workload answer within 100 ms, and a stop of
/// the expiring workload itself answers only once the expiry's stop has ended. The runtime's
/// expiry step is stood in for by polling the queued stops beside the routes.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_lease_expiry_in_flight_holds_up_no_other_workload_of_its_lock_stripe() {
    let (_directory, inner, _memory, store, clock) = workload_app_ahead(DEPLOYMENT);
    let driver = Arc::new(GraceTaking {
        inner: Arc::clone(&inner.driver),
        completed: AtomicBool::new(false),
        ended: parking_lot::Mutex::default(),
    });
    let mut app = App::with_authority(
        store,
        Arc::clone(&driver) as Arc<dyn Driver>,
        DEPLOYMENT,
        Arc::clone(&clock) as Arc<dyn crate::app::Authority>,
    )
    .expect("application");
    {
        let only = Arc::get_mut(&mut app).expect("the one handle of a new application");
        only.maintenance_driver_timeout = std::time::Duration::from_millis(200);
        only.workload_locks = crate::app::workloads::WorkloadLocks::with_stripes(1);
    }
    upload(&app, SUBJECT).await;
    let mut leased = spec("expiring");
    leased["lease_ttl"] = json!(1_000);
    leased["stop"] = json!({ "signal": "SIGTERM", "grace_ms": 1_500 });
    let (expiring, _) = deployed_as(&app, leased).await;
    let mut other = spec("other");
    other["stop"] = json!({ "signal": "SIGTERM", "grace_ms": 0 });
    let (other, _) = deployed_as(&app, other).await;
    *clock.ahead.lock() = chrono::Duration::milliseconds(1_001);
    app.supervise_workloads().await;
    let queued = app.next_workload_expiries().await;
    assert_eq!(queued.len(), 1, "one lease ended");
    let mut stops = std::pin::pin!(futures_util::future::join_all(queued));
    // The expiry's stop is in the driver's grace before the other workload is touched.
    tokio::select! {
        _ = &mut stops => panic!("the expiry's stop ended before its grace"),
        () = tokio::time::sleep(std::time::Duration::from_millis(50)) => {}
    }
    let started = std::time::Instant::now();
    let (read, stopped) = tokio::select! {
        answered = async {
            let read = get(&app, SUBJECT, &other).await;
            let stopped = act(&app, SUBJECT, &other, "stop").await;
            app.supervise_workloads().await;
            (read, stopped)
        } => answered,
        _ = &mut stops => panic!("the expiry's stop ended before the other workload answered"),
    };
    let waited = started.elapsed();
    assert_eq!(read.0, StatusCode::OK, "{}", read.1);
    assert_eq!(stopped.0, StatusCode::OK, "{}", stopped.1);
    assert!(
        waited < std::time::Duration::from_millis(100),
        "the other workload of the stripe waited {waited:?} on the expiry's stop"
    );
    assert_eq!(
        driver.ended.lock().as_slice(),
        std::slice::from_ref(&other),
        "the expiry's stop ended early"
    );
    let ((own, ended_first), _) = tokio::join!(
        async {
            let own = act(&app, SUBJECT, &expiring, "stop").await;
            (own, driver.ended.lock().contains(&expiring))
        },
        &mut stops,
    );
    assert!(
        ended_first,
        "a stop of the expiring workload answered before its expiry's stop ended: {}",
        own.1
    );
    let read = get(&app, SUBJECT, &expiring).await;
    assert_eq!(
        read.1["result"]["observed"]["state"], "stopped",
        "{}",
        read.1
    );
    assert_eq!(
        read.1["result"]["last_exit"]["cause"], "lease-expired",
        "{}",
        read.1
    );
}
