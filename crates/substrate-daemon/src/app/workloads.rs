//! The workload routes (ADR 0056): a long-lived confined run of one program from one image, which
//! the daemon supervises on the host driver until it is stopped.
//!
//! The routes are under the `exec` scope of a hosted listener: a workload is the same authority
//! as an exec, run for longer.
//!
//! Every mutation is keyed and durable before the driver is reached (ADR 0005), and every refusal
//! of a deploy answers in the order of decision 10, before dispatch and recorded as refused. The
//! daemon owns the record, the desired state, the run counter and `restarts`; the driver owns the
//! runs, their cgroups and the ring of each workload, reached through the `Driver` port only
//! (invariant 4).
//!
//! The daemon's application code spawns no task. The driver's stop of a lease expiry, which may
//! wait a grace of up to `MAX_WORKLOAD_STOP_GRACE_MS`, is queued off the serial round for the
//! runtime's expiry step, which runs it as its own task with the workload marked in flight, at
//! most its grace plus the maintenance deadline ([`WorkloadExpiries`], [`WorkloadLocks`]). A relaunch after a daemon restart,
//! the end of a run and a restart by policy are recorded by the maintenance round
//! ([`App::supervise_workloads`]), which asks the driver what it observed of each workload and
//! writes each transition with its event. The first round, and the first workload route, run the
//! reconcile pass of decision 8 once.
//!
//! A restart by policy (bundle `0.34.0`) is not an operation: it writes the record and its events
//! `workload.backoff` and `workload.running`, caused by the operation that started the run, and
//! no ledger row. A lease that ends is: the round reserves a `workloads.stop` row under
//! [`WORKLOAD_SUPERVISOR_ACTOR`] before the driver's stop, and completes it with the record and
//! `workload.lease-expired`.

use std::collections::HashMap;
use std::collections::hash_map::DefaultHasher;
use std::future::Future;
use std::hash::{Hash as _, Hasher as _};
use std::sync::Arc;

use axum::Extension;
use axum::body::Body;
use axum::extract::{Path, RawQuery, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::Response;
use serde::de::DeserializeOwned;
use substrate_host::{WorkloadObservation, WorkloadRun, WorkloadRunEnd};
use substrate_store::{NewOperation, Reservation, Scope, WorkloadEvent, WorkloadRow, WorkloadStep};
use substrate_wire::{
    EmptyInput, ErrorClass, LeaseRenewInput, Success, Workload, WorkloadAbsence,
    WorkloadDeployInput, WorkloadDesired, WorkloadExitCause, WorkloadLastExit, WorkloadList,
    WorkloadLogLine, WorkloadLogs, WorkloadObserved, WorkloadState,
};
use tokio::sync::{Mutex, OwnedMutexGuard};

use super::operations::{
    BoundMutation, begin, check_egress_aperture, decode_mutation, driver_error_detail,
    finish_driver_error, image_failure, refuse_before_dispatch_response,
};
use super::responses::{
    completed, failure, query_is_empty, request_id, schema_invalid, store_failure, success,
};
use super::service::{bounded_blocking, run_maintenance_driver};
use super::{App, Identity};

/// The lock stripes workload mutations of one id share.
const WORKLOAD_LOCK_STRIPES: usize = 64;

/// The actor of the operations the daemon originates for a workload whose lease ended.
pub(crate) const WORKLOAD_SUPERVISOR_ACTOR: &str = "workload-supervisor";

/// The locks of the workload routes: one stripe per workload id, held by a mutation and by the
/// round that records an observation, and one admission lock a deploy takes, so two deploys
/// cannot both pass the bounds or both take one name.
///
/// A stripe is shared by many workloads, so a lease expiry's stop, which may wait a grace of up
/// to `MAX_WORKLOAD_STOP_GRACE_MS`, holds none while the driver acts. It marks its one workload
/// in flight instead: a round skips a workload in flight, and [`WorkloadLocks::lock`] waits for
/// the mark of its own workload only, up to the stop's deadline.
pub(crate) struct WorkloadLocks {
    stripes: Vec<Arc<Mutex<()>>>,
    admission: Mutex<()>,
    in_flight: Arc<parking_lot::Mutex<HashMap<String, InFlight>>>,
}

/// A lease expiry's stop in flight: a lock held until it has recorded its end, and its deadline.
#[derive(Clone)]
struct InFlight {
    ended: Arc<Mutex<()>>,
    until: tokio::time::Instant,
}

/// The mark of one workload's expiry stop in flight; dropped, also with an aborted task, it
/// removes the mark and then wakes every route waiting on it.
pub(crate) struct InFlightMark {
    registry: Arc<parking_lot::Mutex<HashMap<String, InFlight>>>,
    id: String,
    _ended: OwnedMutexGuard<()>,
}

impl Drop for InFlightMark {
    fn drop(&mut self) {
        self.registry.lock().remove(&self.id);
    }
}

impl Default for WorkloadLocks {
    fn default() -> Self {
        Self::with_stripes(WORKLOAD_LOCK_STRIPES)
    }
}

impl WorkloadLocks {
    /// The locks with `stripes` stripes; a case sets one, so every workload shares it.
    pub(crate) fn with_stripes(stripes: usize) -> Self {
        Self {
            stripes: (0..stripes).map(|_| Arc::new(Mutex::new(()))).collect(),
            admission: Mutex::new(()),
            in_flight: Arc::default(),
        }
    }

    fn stripe(&self, id: &str) -> Arc<Mutex<()>> {
        let mut hasher = DefaultHasher::new();
        id.hash(&mut hasher);
        let index = usize::try_from(hasher.finish()).unwrap_or(usize::MAX) % self.stripes.len();
        Arc::clone(&self.stripes[index])
    }

    fn in_flight(&self, id: &str) -> Option<InFlight> {
        self.in_flight.lock().get(id).cloned()
    }

    /// Marks `id`'s expiry stop in flight until the mark is dropped, at most until `deadline`
    /// from now for a route that waits on it. Taken under the workload's stripe.
    fn mark_in_flight(&self, id: &str, deadline: std::time::Duration) -> InFlightMark {
        let ended = Arc::new(Mutex::new(()));
        let held = Arc::clone(&ended)
            .try_lock_owned()
            .expect("a new lock is free");
        let until = tokio::time::Instant::now() + deadline;
        self.in_flight
            .lock()
            .insert(id.to_owned(), InFlight { ended, until });
        InFlightMark {
            registry: Arc::clone(&self.in_flight),
            id: id.to_owned(),
            _ended: held,
        }
    }

    /// The stripe of `id`, once no expiry stop of `id` is in flight or the deadline of the one
    /// in flight has passed. A route waits here for its own workload's expiry, never holding the
    /// stripe meanwhile, so the other workloads of the stripe wait on nothing.
    async fn lock(&self, id: &str) -> OwnedMutexGuard<()> {
        loop {
            if let Some(flight) = self.in_flight(id) {
                let _ = tokio::time::timeout_at(flight.until, flight.ended.lock_owned()).await;
            }
            let guard = self.stripe(id).lock_owned().await;
            match self.in_flight(id) {
                Some(flight) if tokio::time::Instant::now() < flight.until => drop(guard),
                _ => return guard,
            }
        }
    }

    /// The stripe of `id` if it is free and no expiry stop of `id` is in flight: what a round
    /// takes, so it never settles or kills a workload whose expiry stop has not ended.
    fn try_lock(&self, id: &str) -> Option<OwnedMutexGuard<()>> {
        let guard = self.stripe(id).try_lock_owned().ok()?;
        self.in_flight(id).is_none().then_some(guard)
    }
}

/// One lease expiry's driver stop, queued for the runtime to run as its own task.
pub(crate) type ExpiryStopTask = std::pin::Pin<Box<dyn Future<Output = ()> + Send>>;

/// The driver stops of lease expiries the round queued (bundle `0.35.0`). The round runs none of
/// them: the runtime's expiry step takes each and runs it as a task it owns and aborts at
/// shutdown ([`App::next_workload_expiries`]). A stop marks its workload in flight from the round
/// that reserved the expiry until it has recorded the end, so no later round settles or kills
/// that workload while its stop waits the spec's grace, and a route on it waits for that end.
#[derive(Default)]
pub(crate) struct WorkloadExpiries {
    queued: parking_lot::Mutex<Vec<ExpiryStopTask>>,
    nudge: tokio::sync::Notify,
}

impl WorkloadExpiries {
    fn queue(&self, stop: impl Future<Output = ()> + Send + 'static) {
        self.queued.lock().push(Box::pin(stop));
        self.nudge.notify_one();
    }

    /// Runs every queued stop to its end, as the runtime's expiry step would.
    #[cfg(test)]
    pub(crate) async fn settled(&self) {
        let queued = std::mem::take(&mut *self.queued.lock());
        futures_util::future::join_all(queued).await;
    }
}

impl App {
    /// The lease expiry stops queued since the last call, waiting until there is one. The
    /// runtime's expiry step runs each as its own task. Cancel-safe: the stops are taken only in
    /// the poll that answers them.
    pub(crate) async fn next_workload_expiries(&self) -> Vec<ExpiryStopTask> {
        loop {
            let queued = std::mem::take(&mut *self.workload_expiries.queued.lock());
            if !queued.is_empty() {
                return queued;
            }
            self.workload_expiries.nudge.notified().await;
        }
    }
}

/// One lease expiry's driver stop, run off the round: the spec's stop under a deadline of its
/// grace plus the maintenance deadline, holding no stripe while the driver acts, then the end
/// recorded on the expiry's operation under the workload's stripe.
struct ExpiryStop {
    driver: Arc<dyn substrate_host::Driver>,
    store: Arc<substrate_store::Store>,
    slots: Arc<tokio::sync::Semaphore>,
    authority: Arc<dyn super::Authority>,
    stripe: Arc<Mutex<()>>,
    scope: Scope,
    op: String,
    workload: Workload,
    stop: substrate_wire::WorkloadStop,
    deadline: std::time::Duration,
}

impl ExpiryStop {
    async fn run(self, _mark: InFlightMark) {
        let id = self.workload.id.clone();
        let ended = tokio::time::timeout(self.deadline, self.driver.workload_stop(&id, self.stop))
            .await
            .unwrap_or_else(|_| Err(expiry_deadline_passed()));
        let (scope, op) = (&self.scope, self.op.as_str());
        let _guard = Arc::clone(&self.stripe).lock_owned().await;
        // A route waits for the mark only up to the deadline: one that went on after it may have
        // moved the record, which the end then leaves as it is.
        let current = bounded_blocking(&self.slots, || self.store.workload(scope, &id)).await;
        let still_the_expirys = matches!(
            &current,
            Ok(Some(row)) if row.cause == op
                && row.workload.desired == WorkloadDesired::Stopped
                && state_of(&row.workload) == Some(WorkloadState::Stopping)
        );
        let ended = if still_the_expirys {
            ended
        } else {
            ended.and(Err(expiry_deadline_passed()))
        };
        match ended {
            Ok(end) => {
                let ended = self.authority.now();
                let end = end.unwrap_or_default();
                let mut workload = self.workload;
                workload.observed = Some(observed(WorkloadState::Stopped, ended));
                workload.last_exit = Some(WorkloadLastExit {
                    code: end.code,
                    signal: end.signal,
                    at: ended,
                    cause: WorkloadExitCause::LeaseExpired,
                });
                let _ = bounded_blocking(&self.slots, || {
                    self.store.complete_workload(
                        scope,
                        op,
                        &ended.to_rfc3339(),
                        StatusCode::OK.as_u16(),
                        &workload,
                        None,
                        None,
                        &[event("workload.lease-expired", op)],
                    )
                })
                .await;
            }
            Err(error) => {
                // The record stays as it is: `stopping`, which a later round ends as the lease's
                // once no cgroup of the workload is left, or what a route made it.
                tracing::warn!(workload = %id, code = error.code, "workload lease expiry stop");
                let (status, detail) = driver_error_detail(op, &error);
                let at = self.authority.now().to_rfc3339();
                let _ = bounded_blocking(&self.slots, || {
                    self.store
                        .complete_error(scope, op, &at, status.as_u16(), Some(&id), &detail)
                })
                .await;
            }
        }
    }
}

/// The refusal of a lease expiry's stop that outlasted its deadline.
fn expiry_deadline_passed() -> substrate_host::DriverError {
    substrate_host::DriverError::failed(
        "maintenance.driver-timeout",
        "Maintenance driver operation exceeded its deadline.",
    )
}

/// A workload refusal as the wire crate's table states it: its status, class and fixed message.
pub(super) fn workload_failure(
    request_id: &str,
    operation: Option<&str>,
    code: &str,
    address: &str,
) -> Response {
    let row = substrate_wire::workload_refusal(code).expect("the wire crate publishes the row");
    failure(
        StatusCode::from_u16(row.status).unwrap_or(StatusCode::INTERNAL_SERVER_ERROR),
        request_id,
        operation,
        row.class,
        row.code,
        row.message,
        Some(address),
        false,
    )
}

fn not_found(request_id: &str, operation: Option<&str>) -> Response {
    workload_failure(
        request_id,
        operation,
        substrate_wire::WORKLOAD_NOT_FOUND,
        "workload",
    )
}

/// Records `response` as the refusal of `mutation` before any dispatch.
#[allow(clippy::too_many_arguments)] // The exact durable refusal tuple, as processes.rs records it.
async fn refuse<T>(
    app: &App,
    identity: &Identity,
    request_id: &str,
    operation_kind: &str,
    method: &str,
    address: &str,
    mutation: &BoundMutation<T>,
    response: Response,
) -> Response {
    refuse_before_dispatch_response(
        app,
        identity,
        request_id,
        operation_kind,
        method,
        address,
        mutation,
        response,
    )
    .await
}

/// The sandbox an exec naming the spec's apertures would carry, for the checks an exec start
/// and a workload deploy share.
fn sandbox_of(
    spec: &WorkloadDeployInput,
    snapshot: &str,
) -> Option<substrate_wire::ConfinementRequest> {
    let mut sandbox = serde_json::json!({
        "capability_snapshot": snapshot,
        "network": "none",
        "profile": "workspace",
        "require": true,
    });
    if let Some(aperture) = &spec.aperture {
        sandbox["network"] = serde_json::json!("aperture");
        sandbox["aperture"] = serde_json::json!(aperture);
    } else if !spec.apertures.is_empty() {
        sandbox["network"] = serde_json::json!("aperture");
        sandbox["apertures"] = serde_json::json!(spec.apertures);
    }
    serde_json::from_value(sandbox).ok()
}

/// The refusal of decision 10 steps 2 to 7 a deploy of `spec` earns, in that order, or `None`.
async fn deploy_refusal(
    app: &App,
    scope: &Scope,
    spec: &WorkloadDeployInput,
    operation: &str,
    request_id: &str,
) -> Option<Response> {
    let machine = app.driver.machine();
    let facts = &machine.facts;
    if facts.workload_supervised != Some(true) {
        return Some(workload_failure(
            request_id,
            Some(operation),
            substrate_wire::WORKLOAD_UNSERVED,
            "workload",
        ));
    }
    let (subject, deployment) = match app.store_io(|| app.store.workload_counts(scope)).await {
        Ok(counts) => counts,
        Err(error) => return Some(store_failure(request_id, Some(operation), &error)),
    };
    if subject >= substrate_wire::MAX_WORKLOADS_PER_SUBJECT
        || deployment >= substrate_wire::MAX_WORKLOADS_PER_DEPLOYMENT
    {
        return Some(workload_failure(
            request_id,
            Some(operation),
            substrate_wire::WORKLOAD_LIMIT,
            "workload",
        ));
    }
    let ceiling = app.driver.workload_cpu_ceiling_millicores();
    if ceiling.is_some_and(|ceiling| spec.limits.cpu_millicores > ceiling) {
        return Some(workload_failure(
            request_id,
            Some(operation),
            substrate_wire::WORKLOAD_CPU_OVER_CEILING,
            "limits.cpu_millicores",
        ));
    }
    match app
        .store_io(|| app.store.workload_named(scope, &spec.name))
        .await
    {
        Ok(None) => {}
        Ok(Some(_)) => {
            return Some(workload_failure(
                request_id,
                Some(operation),
                substrate_wire::WORKLOAD_NAME_TAKEN,
                "name",
            ));
        }
        Err(error) => return Some(store_failure(request_id, Some(operation), &error)),
    }
    if facts.image_archive.is_none() {
        return Some(image_failure(
            request_id,
            Some(operation),
            substrate_wire::IMAGE_ARCHIVE_UNSERVED,
            None,
            "image",
        ));
    }
    if let Err(response) =
        super::images::admit_start_image(app, scope, request_id, operation, Some(&spec.image)).await
    {
        return Some(response);
    }
    let Some(sandbox) = sandbox_of(spec, &machine.snapshot) else {
        return Some(schema_invalid(request_id, Some(operation), "apertures"));
    };
    check_egress_aperture(facts, &app.local_endpoints, &sandbox, operation, request_id).err()
}

/// The code of the predicate a relaunch of `spec` no longer meets (decision 8), or `None`.
fn relaunch_refusal(app: &App, spec: &WorkloadDeployInput) -> Option<&'static str> {
    let machine = app.driver.machine();
    let facts = &machine.facts;
    if facts.workload_supervised != Some(true) {
        return Some(substrate_wire::WORKLOAD_UNSERVED);
    }
    if facts.image_archive.is_none() {
        return Some(substrate_wire::IMAGE_ARCHIVE_UNSERVED);
    }
    let published = |name: &str| {
        facts
            .exec_egress_apertures
            .as_ref()
            .is_some_and(|apertures| apertures.iter().any(|fact| fact.name == name))
    };
    if spec.aperture_names().iter().any(|name| !published(name)) {
        return Some("exec.aperture-undeclared");
    }
    None
}

fn observed(state: WorkloadState, at: chrono::DateTime<chrono::Utc>) -> WorkloadObserved {
    WorkloadObserved {
        state,
        probed_at: at,
    }
}

fn state_of(workload: &Workload) -> Option<WorkloadState> {
    workload.observed.map(|observed| observed.state)
}

/// The events a round missed between `row`'s run, its record read `state`, and an observation of
/// the later run `run` the restart policy started: the back-off after the record's run unless
/// the record reads it already, then each later run's start, with a back-off between two of
/// them. A run that ended before any round saw it running still ran. Each event observes its own
/// state and the restart count at it: a back-off the count before the next run, a run the count
/// with it. Empty when `run` is not later than the record's. At most
/// [`substrate_wire::MAX_WORKLOAD_CONSECUTIVE_RESTARTS`] runs follow one start, so the list is
/// bounded.
fn missed_restarts(
    state: Option<WorkloadState>,
    row: &WorkloadRow,
    run: u64,
) -> Vec<WorkloadEvent<'_>> {
    let mut missed = Vec::new();
    if run <= row.run {
        return missed;
    }
    let step = |transition, state, restarts| WorkloadEvent {
        transition,
        operation: &row.cause,
        refusal: None,
        step: Some(WorkloadStep { state, restarts }),
    };
    let restarts = row.workload.restarts;
    if state != Some(WorkloadState::Backoff) {
        missed.push(step("workload.backoff", WorkloadState::Backoff, restarts));
    }
    for later in row.run + 1..=run {
        let with = restarts + (later - row.run);
        if later > row.run + 1 {
            missed.push(step("workload.backoff", WorkloadState::Backoff, with - 1));
        }
        missed.push(step("workload.running", WorkloadState::Running, with));
    }
    missed
}

/// The record a deploy of `spec` writes before dispatch: desired `running`, `starting`.
fn deployed(id: String, spec: &WorkloadDeployInput, at: chrono::DateTime<chrono::Utc>) -> Workload {
    Workload {
        id,
        name: spec.name.clone(),
        image: spec.image.clone(),
        argv: spec.argv.clone(),
        cwd: spec.cwd_or_root().to_owned(),
        env_names: spec.env.keys().cloned().collect(),
        restart: spec.restart,
        limits: spec.limits,
        labels: spec.labels.clone(),
        desired: WorkloadDesired::Running,
        observed: Some(observed(WorkloadState::Starting, at)),
        restarts: 0,
        last_exit: None,
        applied: None,
        created_at: at,
        lease_ttl: spec.lease_ttl,
        lease_expires_at: spec.lease_ttl.and_then(|ttl| lease_end(at, ttl)),
    }
}

/// A start or a restart of a workload deployed with `lease_ttl` takes a new lease at `at`: the
/// lease that ended before it does not stop the run it starts.
fn take_lease(workload: &mut Workload, at: chrono::DateTime<chrono::Utc>) {
    if let Some(ttl) = workload.lease_ttl {
        workload.lease_expires_at = lease_end(at, ttl);
    }
}

/// When a lease of `ttl_ms` taken at `at` ends.
fn lease_end(
    at: chrono::DateTime<chrono::Utc>,
    ttl_ms: u64,
) -> Option<chrono::DateTime<chrono::Utc>> {
    at.checked_add_signed(chrono::Duration::milliseconds(i64::try_from(ttl_ms).ok()?))
}

/// The end of a run as `last_exit`: a limit first, then a signal, else the exit status.
fn last_exit_of(end: &WorkloadRunEnd, at: chrono::DateTime<chrono::Utc>) -> WorkloadLastExit {
    let cause = if end.limit {
        WorkloadExitCause::Limit
    } else if end.signal.is_some() {
        WorkloadExitCause::Signal
    } else {
        WorkloadExitCause::Exit
    };
    WorkloadLastExit {
        code: end.code,
        signal: end.signal.clone(),
        at,
        cause,
    }
}

fn event<'a>(transition: &'static str, operation: &'a str) -> WorkloadEvent<'a> {
    WorkloadEvent {
        transition,
        operation,
        refusal: None,
        step: None,
    }
}

/// The newest lines within `max_bytes` of text, oldest first, and the bytes left out beside
/// `left`: the daemon's own bound on a read, whatever the driver answered.
fn bounded(lines: Vec<WorkloadLogLine>, left: u64, max_bytes: u64) -> (Vec<WorkloadLogLine>, u64) {
    let mut used = 0_u64;
    let mut dropped = 0_u64;
    let mut kept = Vec::new();
    for line in lines.into_iter().rev() {
        let length = line.text.len() as u64;
        if dropped > 0 || used.saturating_add(length) > max_bytes {
            dropped = dropped.saturating_add(length);
            continue;
        }
        used += length;
        kept.push(line);
    }
    kept.reverse();
    (kept, left.saturating_add(dropped))
}

/// `POST /v1/workloads`, `workloads.deploy`.
#[allow(clippy::too_many_lines)] // Admission, the record and dispatch stay auditable together.
pub(super) async fn workload_deploy(
    State(app): State<Arc<App>>,
    Extension(identity): Extension<Identity>,
    headers: HeaderMap,
    RawQuery(raw_query): RawQuery,
    body: Body,
) -> Response {
    const KIND: &str = "workloads.deploy";
    const ADDRESS: &str = "/v1/workloads";
    let request_id = request_id(&app, &headers);
    let mutation = match decode_mutation::<WorkloadDeployInput>(
        &app,
        &identity,
        KIND,
        "POST",
        ADDRESS,
        raw_query.as_deref(),
        body,
        &request_id,
    )
    .await
    {
        Ok(value) => value,
        Err(response) => return response,
    };
    let op = mutation.op.clone();
    if let Err(address) = substrate_wire::validate_workload_deploy(&mutation.input) {
        let response = schema_invalid(&request_id, Some(&op), address);
        return refuse(
            &app,
            &identity,
            &request_id,
            KIND,
            "POST",
            ADDRESS,
            &mutation,
            response,
        )
        .await;
    }
    app.reconcile_workloads().await;
    let scope = app.scope(&identity);
    let admission = app.workload_locks.admission.lock().await;
    if let Some(response) = deploy_refusal(&app, &scope, &mutation.input, &op, &request_id).await {
        return refuse(
            &app,
            &identity,
            &request_id,
            KIND,
            "POST",
            ADDRESS,
            &mutation,
            response,
        )
        .await;
    }
    if let Some(response) = begin(
        &app,
        &identity,
        &request_id,
        KIND,
        "POST",
        ADDRESS,
        &mutation,
        None,
        None,
    )
    .await
    {
        return response;
    }
    let spec = mutation.input.clone();
    let now = app.authority.now();
    let mut workload = deployed(app.authority.workload_id(), &spec, now);
    let _guard = app.workload_locks.lock(&workload.id).await;
    let row = WorkloadRow {
        workload: workload.clone(),
        spec: spec.clone(),
        cause: op.clone(),
        run: 0,
    };
    if let Err(error) = app
        .store_io(|| app.store.insert_workload(&scope, &row, &now.to_rfc3339()))
        .await
    {
        return store_failure(&request_id, Some(&op), &error);
    }
    drop(admission);
    let run = WorkloadRun {
        id: workload.id.clone(),
        run: 1,
        spec,
        capability_snapshot: app.driver.machine().snapshot,
    };
    match app.driver.workload_start(&run).await {
        Ok(applied) => {
            let at = app.authority.now();
            workload.observed = Some(observed(WorkloadState::Running, at));
            workload.applied = Some(applied);
            if let Err(error) = app
                .store_io(|| {
                    app.store.complete_workload(
                        &scope,
                        &op,
                        &at.to_rfc3339(),
                        StatusCode::CREATED.as_u16(),
                        &workload,
                        None,
                        Some(1),
                        &[event("workload.running", &op)],
                    )
                })
                .await
            {
                return store_failure(&request_id, Some(&op), &error);
            }
            completed(&app.store, StatusCode::CREATED, &request_id, &op, workload)
        }
        Err(error) => {
            let at = app.authority.now().to_rfc3339();
            if let Err(store_error) = app
                .store_io(|| app.store.remove_workload(&scope, &workload, &op, &at))
                .await
            {
                return store_failure(&request_id, Some(&op), &store_error);
            }
            finish_driver_error(&app, &scope, &request_id, &op, None, &error).await
        }
    }
}

/// The subject's row of `id`; `None` for an id of no workload of the subject, or not an id.
async fn row_of(
    app: &App,
    scope: &Scope,
    id: &str,
) -> Result<Option<WorkloadRow>, substrate_store::StoreError> {
    if !substrate_wire::valid_workload_id(id) {
        return Ok(None);
    }
    app.store_io(|| app.store.workload(scope, id)).await
}

/// `GET /v1/workloads/{id}`.
pub(super) async fn workload_get(
    State(app): State<Arc<App>>,
    Extension(identity): Extension<Identity>,
    headers: HeaderMap,
    Path(id): Path<String>,
    RawQuery(raw_query): RawQuery,
) -> Response {
    let request_id = request_id(&app, &headers);
    if !query_is_empty(raw_query.as_deref()) {
        return schema_invalid(&request_id, None, "query");
    }
    app.reconcile_workloads().await;
    match row_of(&app, &app.scope(&identity), &id).await {
        Ok(Some(row)) => success(StatusCode::OK, Success::observed(request_id, row.workload)),
        Ok(None) => not_found(&request_id, None),
        Err(error) => store_failure(&request_id, None, &error),
    }
}

/// `GET /v1/workloads`: every workload of the subject, oldest first.
pub(super) async fn workload_list(
    State(app): State<Arc<App>>,
    Extension(identity): Extension<Identity>,
    headers: HeaderMap,
    RawQuery(raw_query): RawQuery,
) -> Response {
    let request_id = request_id(&app, &headers);
    if !query_is_empty(raw_query.as_deref()) {
        return schema_invalid(&request_id, None, "query");
    }
    app.reconcile_workloads().await;
    let scope = app.scope(&identity);
    match app.store_io(|| app.store.workloads(&scope)).await {
        Ok(items) => success(
            StatusCode::OK,
            Success::observed(request_id, WorkloadList { items }),
        ),
        Err(error) => store_failure(&request_id, None, &error),
    }
}

/// `GET /v1/workloads/{id}/logs`: the newest lines of the ring, at most
/// `MAX_WORKLOAD_LOG_READ_BYTES` of text.
pub(super) async fn workload_logs(
    State(app): State<Arc<App>>,
    Extension(identity): Extension<Identity>,
    headers: HeaderMap,
    Path(id): Path<String>,
    RawQuery(raw_query): RawQuery,
) -> Response {
    let request_id = request_id(&app, &headers);
    if !query_is_empty(raw_query.as_deref()) {
        return schema_invalid(&request_id, None, "query");
    }
    app.reconcile_workloads().await;
    match row_of(&app, &app.scope(&identity), &id).await {
        Ok(Some(_)) => {}
        Ok(None) => return not_found(&request_id, None),
        Err(error) => return store_failure(&request_id, None, &error),
    }
    let max = substrate_wire::MAX_WORKLOAD_LOG_READ_BYTES;
    let (lines, left) = app.driver.workload_logs(&id, max);
    let (lines, discarded_bytes) = bounded(lines, left, max);
    success(
        StatusCode::OK,
        Success::observed(
            request_id,
            WorkloadLogs {
                workload: id,
                lines,
                discarded_bytes,
            },
        ),
    )
}

/// What a keyed workload mutation shares: its body decoded, the reconcile pass, the lock of
/// its id, the subject's row, `workload.not-found` recorded as refused, and the ledger row.
struct Admitted {
    scope: Scope,
    row: WorkloadRow,
    op: String,
    request_id: String,
    _guard: OwnedMutexGuard<()>,
}

#[allow(clippy::too_many_arguments)] // The route's envelope, carried to one admission.
async fn admit(
    app: &App,
    identity: &Identity,
    headers: &HeaderMap,
    kind: &str,
    method: &str,
    id: &str,
    raw_query: Option<&str>,
    body: Body,
    refusal: impl FnOnce(&App, &WorkloadRow) -> Option<&'static str>,
) -> Result<Admitted, Response> {
    admit_input::<EmptyInput>(
        app,
        identity,
        headers,
        kind,
        method,
        id,
        raw_query,
        body,
        |_| Ok(()),
        refusal,
    )
    .await
    .map(|(admitted, _)| admitted)
}

/// The refusal `code` of an existing record, recorded before dispatch: a workload refusal of the
/// wire crate's table, or `lease.expired` of a renewal.
fn record_refusal(request_id: &str, operation: &str, code: &str) -> Response {
    if code == substrate_wire::LEASE_EXPIRED {
        return failure(
            StatusCode::CONFLICT,
            request_id,
            Some(operation),
            ErrorClass::Conflict,
            substrate_wire::LEASE_EXPIRED,
            "An expired lease cannot be renewed.",
            Some("lease"),
            false,
        );
    }
    workload_failure(request_id, Some(operation), code, "workload")
}

/// [`admit`] of a mutation whose body is `T`: `bounds` answers the member a value out of its
/// bounds is `request.schema-invalid` at, before the record is read.
#[allow(clippy::too_many_arguments)] // The route's envelope, carried to one admission.
async fn admit_input<T: DeserializeOwned + Clone>(
    app: &App,
    identity: &Identity,
    headers: &HeaderMap,
    kind: &str,
    method: &str,
    id: &str,
    raw_query: Option<&str>,
    body: Body,
    bounds: impl FnOnce(&T) -> Result<(), &'static str>,
    refusal: impl FnOnce(&App, &WorkloadRow) -> Option<&'static str>,
) -> Result<(Admitted, T), Response> {
    let request_id = request_id(app, headers);
    let address = match kind {
        "workloads.delete" => format!("/v1/workloads/{id}"),
        _ => format!(
            "/v1/workloads/{id}/{}",
            kind.trim_start_matches("workloads.").replace('.', "/")
        ),
    };
    let mutation = decode_mutation::<T>(
        app,
        identity,
        kind,
        method,
        &address,
        raw_query,
        body,
        &request_id,
    )
    .await?;
    let op = mutation.op.clone();
    if let Err(member) = bounds(&mutation.input) {
        let response = schema_invalid(&request_id, Some(&op), member);
        return Err(refuse(
            app,
            identity,
            &request_id,
            kind,
            method,
            &address,
            &mutation,
            response,
        )
        .await);
    }
    app.reconcile_workloads().await;
    let scope = app.scope(identity);
    let guard = app.workload_locks.lock(id).await;
    let row = match row_of(app, &scope, id).await {
        Ok(Some(row)) => row,
        Ok(None) => {
            let response = not_found(&request_id, Some(&op));
            return Err(refuse(
                app,
                identity,
                &request_id,
                kind,
                method,
                &address,
                &mutation,
                response,
            )
            .await);
        }
        Err(error) => return Err(store_failure(&request_id, Some(&op), &error)),
    };
    if let Some(code) = refusal(app, &row) {
        let response = record_refusal(&request_id, &op, code);
        return Err(refuse(
            app,
            identity,
            &request_id,
            kind,
            method,
            &address,
            &mutation,
            response,
        )
        .await);
    }
    if let Some(response) = begin(
        app,
        identity,
        &request_id,
        kind,
        method,
        &address,
        &mutation,
        None,
        Some(id.to_owned()),
    )
    .await
    {
        return Err(response);
    }
    let input = mutation.input.clone();
    Ok((
        Admitted {
            scope,
            row,
            op,
            request_id,
            _guard: guard,
        },
        input,
    ))
}

/// Completes `admitted` with `workload` and `events` at 200.
async fn finish(
    app: &App,
    admitted: &Admitted,
    workload: Workload,
    cause: Option<&str>,
    run: Option<u64>,
    events: &[WorkloadEvent<'_>],
) -> Response {
    let at = app.authority.now().to_rfc3339();
    if let Err(error) = app
        .store_io(|| {
            app.store.complete_workload(
                &admitted.scope,
                &admitted.op,
                &at,
                StatusCode::OK.as_u16(),
                &workload,
                cause,
                run,
                events,
            )
        })
        .await
    {
        return store_failure(&admitted.request_id, Some(&admitted.op), &error);
    }
    completed(
        &app.store,
        StatusCode::OK,
        &admitted.request_id,
        &admitted.op,
        workload,
    )
}

/// `POST /v1/workloads/{id}/stop`, `workloads.stop` (decision 5): desired `stopped`,
/// `stopping`, the driver's stop, `stopped`. From `exited`, `failed` or `backoff` straight to
/// `stopped`; a stopped workload answers its record unchanged.
pub(super) async fn workload_stop(
    State(app): State<Arc<App>>,
    Extension(identity): Extension<Identity>,
    headers: HeaderMap,
    Path(id): Path<String>,
    RawQuery(raw_query): RawQuery,
    body: Body,
) -> Response {
    let admitted = match admit(
        &app,
        &identity,
        &headers,
        "workloads.stop",
        "POST",
        &id,
        raw_query.as_deref(),
        body,
        |_, _| None,
    )
    .await
    {
        Ok(admitted) => admitted,
        Err(response) => return response,
    };
    let op = admitted.op.clone();
    let mut workload = admitted.row.workload.clone();
    let state = state_of(&workload);
    if workload.desired == WorkloadDesired::Stopped && state == Some(WorkloadState::Stopped) {
        return finish(&app, &admitted, workload, None, None, &[]).await;
    }
    workload.desired = WorkloadDesired::Stopped;
    if matches!(
        state,
        Some(WorkloadState::Exited | WorkloadState::Failed | WorkloadState::Backoff)
    ) {
        // No run exists (a back-off waits for none); the driver's stop settles what it observes of the workload.
        let _ = app
            .driver
            .workload_stop(&id, admitted.row.spec.stop_or_default())
            .await;
        workload.observed = Some(observed(WorkloadState::Stopped, app.authority.now()));
        return finish(
            &app,
            &admitted,
            workload,
            None,
            None,
            &[event("workload.stopped", &op)],
        )
        .await;
    }
    let now = app.authority.now();
    workload.observed = Some(observed(WorkloadState::Stopping, now));
    if let Err(error) = app
        .store_io(|| {
            app.store.write_workload(
                &admitted.scope,
                &workload,
                None,
                None,
                &[event("workload.stopping", &op)],
                &now.to_rfc3339(),
            )
        })
        .await
    {
        return store_failure(&admitted.request_id, Some(&op), &error);
    }
    match app
        .driver
        .workload_stop(&id, admitted.row.spec.stop_or_default())
        .await
    {
        Ok(end) => {
            let at = app.authority.now();
            workload.observed = Some(observed(WorkloadState::Stopped, at));
            let end = end.unwrap_or_default();
            workload.last_exit = Some(WorkloadLastExit {
                code: end.code,
                signal: end.signal,
                at,
                cause: WorkloadExitCause::Stop,
            });
            finish(
                &app,
                &admitted,
                workload,
                None,
                None,
                &[event("workload.stopped", &op)],
            )
            .await
        }
        Err(error) => {
            finish_driver_error(
                &app,
                &admitted.scope,
                &admitted.request_id,
                &op,
                Some(&id),
                &error,
            )
            .await
        }
    }
}

/// `POST /v1/workloads/{id}/start`, `workloads.start` (decision 5): from `stopped`, `exited` or
/// `failed`, desired `running`, a new run, `restarts` counting it; from any other state the
/// record unchanged.
pub(super) async fn workload_start(
    State(app): State<Arc<App>>,
    Extension(identity): Extension<Identity>,
    headers: HeaderMap,
    Path(id): Path<String>,
    RawQuery(raw_query): RawQuery,
    body: Body,
) -> Response {
    let admitted = match admit(
        &app,
        &identity,
        &headers,
        "workloads.start",
        "POST",
        &id,
        raw_query.as_deref(),
        body,
        |_, _| None,
    )
    .await
    {
        Ok(admitted) => admitted,
        Err(response) => return response,
    };
    let op = admitted.op.clone();
    let previous = admitted.row.clone();
    let mut workload = previous.workload.clone();
    if !state_of(&workload).is_some_and(WorkloadState::is_at_rest) {
        return finish(&app, &admitted, workload, None, None, &[]).await;
    }
    let run = previous.run + 1;
    if previous.run > 0 {
        workload.restarts += 1;
    }
    let now = app.authority.now();
    workload.desired = WorkloadDesired::Running;
    take_lease(&mut workload, now);
    workload.observed = Some(observed(WorkloadState::Starting, now));
    workload.applied = None;
    if let Err(error) = app
        .store_io(|| {
            app.store.write_workload(
                &admitted.scope,
                &workload,
                Some(&op),
                Some(run),
                &[],
                &now.to_rfc3339(),
            )
        })
        .await
    {
        return store_failure(&admitted.request_id, Some(&op), &error);
    }
    let dispatched = WorkloadRun {
        id: id.clone(),
        run,
        spec: previous.spec.clone(),
        capability_snapshot: app.driver.machine().snapshot,
    };
    match app.driver.workload_start(&dispatched).await {
        Ok(applied) => {
            workload.observed = Some(observed(WorkloadState::Running, app.authority.now()));
            workload.applied = Some(applied);
            finish(
                &app,
                &admitted,
                workload,
                Some(&op),
                Some(run),
                &[event("workload.running", &op)],
            )
            .await
        }
        Err(error) => {
            // Nothing ran: the record is what it was before this start.
            let at = app.authority.now().to_rfc3339();
            if let Err(store_error) = app
                .store_io(|| {
                    app.store.write_workload(
                        &admitted.scope,
                        &previous.workload,
                        Some(&previous.cause),
                        Some(previous.run),
                        &[],
                        &at,
                    )
                })
                .await
            {
                return store_failure(&admitted.request_id, Some(&op), &store_error);
            }
            finish_driver_error(
                &app,
                &admitted.scope,
                &admitted.request_id,
                &op,
                Some(&id),
                &error,
            )
            .await
        }
    }
}

/// `POST /v1/workloads/{id}/restart`, `workloads.restart` (bundle `0.34.0`): the driver's stop,
/// then a new run, under this one operation, `restarts` counting it, whatever the state. A stop
/// that fails starts nothing and leaves the record as it was; a start that fails after the stop
/// leaves the workload `stopped`.
#[allow(clippy::too_many_lines)] // The stop, the start and both of their failures, in order.
pub(super) async fn workload_restart(
    State(app): State<Arc<App>>,
    Extension(identity): Extension<Identity>,
    headers: HeaderMap,
    Path(id): Path<String>,
    RawQuery(raw_query): RawQuery,
    body: Body,
) -> Response {
    let admitted = match admit(
        &app,
        &identity,
        &headers,
        "workloads.restart",
        "POST",
        &id,
        raw_query.as_deref(),
        body,
        |_, _| None,
    )
    .await
    {
        Ok(admitted) => admitted,
        Err(response) => return response,
    };
    let op = admitted.op.clone();
    let previous = match caught_up(&app, &admitted).await {
        Ok(previous) => previous,
        Err(error) => return store_failure(&admitted.request_id, Some(&op), &error),
    };
    let mut workload = previous.workload.clone();
    let end = match app
        .driver
        .workload_stop(&id, previous.spec.stop_or_default())
        .await
    {
        Ok(end) => end,
        Err(error) => {
            return finish_driver_error(
                &app,
                &admitted.scope,
                &admitted.request_id,
                &op,
                Some(&id),
                &error,
            )
            .await;
        }
    };
    let now = app.authority.now();
    if let Some(end) = end {
        workload.last_exit = Some(WorkloadLastExit {
            code: end.code,
            signal: end.signal,
            at: now,
            cause: WorkloadExitCause::Stop,
        });
    }
    let run = previous.run + 1;
    if previous.run > 0 {
        workload.restarts += 1;
    }
    workload.desired = WorkloadDesired::Running;
    take_lease(&mut workload, now);
    workload.observed = Some(observed(WorkloadState::Starting, now));
    workload.applied = None;
    if let Err(error) = app
        .store_io(|| {
            app.store.write_workload(
                &admitted.scope,
                &workload,
                Some(&op),
                Some(run),
                &[],
                &now.to_rfc3339(),
            )
        })
        .await
    {
        return store_failure(&admitted.request_id, Some(&op), &error);
    }
    let dispatched = WorkloadRun {
        id: id.clone(),
        run,
        spec: previous.spec.clone(),
        capability_snapshot: app.driver.machine().snapshot,
    };
    match app.driver.workload_start(&dispatched).await {
        Ok(applied) => {
            workload.observed = Some(observed(WorkloadState::Running, app.authority.now()));
            workload.applied = Some(applied);
            finish(
                &app,
                &admitted,
                workload,
                Some(&op),
                Some(run),
                &[event("workload.running", &op)],
            )
            .await
        }
        Err(error) => {
            // The stop happened and nothing runs: the workload is stopped, its run not counted.
            let at = app.authority.now();
            let mut stopped = previous.workload.clone();
            stopped.desired = WorkloadDesired::Stopped;
            stopped.observed = Some(observed(WorkloadState::Stopped, at));
            stopped.applied = None;
            stopped.last_exit = workload.last_exit.clone().or(stopped.last_exit);
            if let Err(store_error) = app
                .store_io(|| {
                    app.store.write_workload(
                        &admitted.scope,
                        &stopped,
                        Some(&op),
                        Some(previous.run),
                        &[event("workload.stopped", &op)],
                        &at.to_rfc3339(),
                    )
                })
                .await
            {
                return store_failure(&admitted.request_id, Some(&op), &store_error);
            }
            finish_driver_error(
                &app,
                &admitted.scope,
                &admitted.request_id,
                &op,
                Some(&id),
                &error,
            )
            .await
        }
    }
}

/// The admitted row with what the driver observed since the last round written first: a
/// restart by policy no round saw counts before the route's own run, whose number follows the
/// driver's. A workload at desired `stopped` is its row unchanged.
async fn caught_up(
    app: &App,
    admitted: &Admitted,
) -> Result<WorkloadRow, substrate_store::StoreError> {
    let row = &admitted.row;
    if row.workload.desired != WorkloadDesired::Running {
        return Ok(row.clone());
    }
    let now = app.authority.now();
    let applied = apply_observation(row, app.driver.workload_observe(&row.workload.id), now);
    if applied.written.is_empty() {
        return Ok(row.clone());
    }
    let at = now.to_rfc3339();
    app.store_io(|| {
        app.store.write_workload(
            &admitted.scope,
            &applied.workload,
            None,
            applied.ran_to,
            &applied.written,
            &at,
        )
    })
    .await?;
    Ok(WorkloadRow {
        workload: applied.workload,
        spec: row.spec.clone(),
        cause: row.cause.clone(),
        run: applied.ran_to.unwrap_or(row.run),
    })
}

/// Whether `workload` holds a lease that has not ended at `now`: one was taken, it is not past,
/// and the workload is not stopped.
fn lease_is_live(workload: &Workload, now: chrono::DateTime<chrono::Utc>) -> bool {
    workload.desired == WorkloadDesired::Running
        && workload.lease_expires_at.is_some_and(|ends| ends > now)
}

/// `POST /v1/workloads/{id}/lease/renew`, `workloads.lease.renew` (bundle `0.34.0`): the lease
/// ends `ttl_ms` from now. A workload without a live lease (none taken, ended, or stopped) is
/// `lease.expired`, recorded as refused.
pub(super) async fn workload_lease_renew(
    State(app): State<Arc<App>>,
    Extension(identity): Extension<Identity>,
    headers: HeaderMap,
    Path(id): Path<String>,
    RawQuery(raw_query): RawQuery,
    body: Body,
) -> Response {
    let (admitted, input) = match admit_input::<LeaseRenewInput>(
        &app,
        &identity,
        &headers,
        "workloads.lease.renew",
        "POST",
        &id,
        raw_query.as_deref(),
        body,
        |input| {
            (substrate_wire::MIN_LEASE_TTL_MS..=substrate_wire::MAX_LEASE_TTL_MS)
                .contains(&input.ttl_ms)
                .then_some(())
                .ok_or("ttl_ms")
        },
        |app, row| {
            (!lease_is_live(&row.workload, app.authority.now()))
                .then_some(substrate_wire::LEASE_EXPIRED)
        },
    )
    .await
    {
        Ok(admitted) => admitted,
        Err(response) => return response,
    };
    let mut workload = admitted.row.workload.clone();
    workload.lease_expires_at = lease_end(app.authority.now(), input.ttl_ms);
    finish(&app, &admitted, workload, None, None, &[]).await
}

/// `DELETE /v1/workloads/{id}`, `workloads.delete` (decision 5, W8): allowed at rest with no
/// cgroup of the workload, else `workload.not-stopped`. The record, the ring and the image hold
/// go with it.
pub(super) async fn workload_delete(
    State(app): State<Arc<App>>,
    Extension(identity): Extension<Identity>,
    headers: HeaderMap,
    Path(id): Path<String>,
    RawQuery(raw_query): RawQuery,
    body: Body,
) -> Response {
    let admitted = match admit(
        &app,
        &identity,
        &headers,
        "workloads.delete",
        "DELETE",
        &id,
        raw_query.as_deref(),
        body,
        |app, row| {
            let at_rest = state_of(&row.workload).is_some_and(WorkloadState::is_at_rest);
            (!at_rest || app.driver.workload_cgroup_exists(&row.workload.id))
                .then_some(substrate_wire::WORKLOAD_NOT_STOPPED)
        },
    )
    .await
    {
        Ok(admitted) => admitted,
        Err(response) => return response,
    };
    let now = app.authority.now();
    let absence = WorkloadAbsence {
        workload: id.clone(),
        absent: true,
        observed_at: now,
    };
    if let Err(error) = app
        .store_io(|| {
            app.store.complete_workload_delete(
                &admitted.scope,
                &admitted.op,
                &now.to_rfc3339(),
                &admitted.row.workload,
                &absence,
            )
        })
        .await
    {
        return store_failure(&admitted.request_id, Some(&admitted.op), &error);
    }
    app.driver.workload_forget(&id);
    completed(
        &app.store,
        StatusCode::OK,
        &admitted.request_id,
        &admitted.op,
        absence,
    )
}

/// What the driver's observation of a workload at desired `running` writes: the record, the run
/// counter a restart by policy moved it to, and the events.
struct Applied<'a> {
    workload: Workload,
    ran_to: Option<u64>,
    written: Vec<WorkloadEvent<'a>>,
}

/// The driver's observation of `row`, a workload at desired `running`, applied to its record.
/// The driver's runs since the record's are each one restart, which no operation caused; the
/// transitions no round saw are written first, each observing its own state.
#[allow(clippy::too_many_lines)] // One observation per arm, each with what it writes.
fn apply_observation(
    row: &WorkloadRow,
    observation: WorkloadObservation,
    now: chrono::DateTime<chrono::Utc>,
) -> Applied<'_> {
    let mut workload = row.workload.clone();
    let state = state_of(&workload);
    let mut written = Vec::new();
    let mut ran_to = None;
    let mut catch_up = |workload: &mut Workload, run: u64| {
        if run > row.run {
            workload.restarts += run - row.run;
            ran_to = Some(run);
        }
    };
    match observation {
        // A run the restart policy started: the back-off before it is recorded first when no
        // round saw it.
        WorkloadObservation::Running {
            run,
            previous_end,
            applied,
        } if run > row.run => {
            if let Some(end) = previous_end {
                workload.last_exit = Some(last_exit_of(&end, now));
                written.extend(missed_restarts(state, row, run));
            } else {
                written.push(event("workload.running", &row.cause));
            }
            catch_up(&mut workload, run);
            workload.observed = Some(observed(WorkloadState::Running, now));
            workload.applied = Some(applied);
        }
        WorkloadObservation::Running { run, applied, .. }
            if run == row.run
                && (state != Some(WorkloadState::Running)
                    || workload.applied.as_ref().map(|applied| applied.run) != Some(run)) =>
        {
            workload.observed = Some(observed(WorkloadState::Running, now));
            workload.applied = Some(applied);
            written.push(event("workload.running", &row.cause));
        }
        WorkloadObservation::Backoff { run, end, .. }
            if run > row.run || (run == row.run && state != Some(WorkloadState::Backoff)) =>
        {
            written.extend(missed_restarts(state, row, run));
            catch_up(&mut workload, run);
            workload.observed = Some(observed(WorkloadState::Backoff, now));
            workload.last_exit = Some(last_exit_of(&end, now));
            written.push(event("workload.backoff", &row.cause));
        }
        WorkloadObservation::Ended { run, end }
            if run > row.run
                || (run == row.run
                    && matches!(
                        state,
                        Some(
                            WorkloadState::Running
                                | WorkloadState::Starting
                                | WorkloadState::Backoff
                        )
                    )) =>
        {
            written.extend(missed_restarts(state, row, run));
            catch_up(&mut workload, run);
            workload.observed = Some(observed(WorkloadState::Exited, now));
            workload.last_exit = Some(last_exit_of(&end, now));
            written.push(event("workload.exited", &row.cause));
        }
        // The policy's last consecutive end: `failed`, no run follows until a start.
        WorkloadObservation::Exhausted { run, end }
            if run > row.run || (run == row.run && state != Some(WorkloadState::Failed)) =>
        {
            written.extend(missed_restarts(state, row, run));
            catch_up(&mut workload, run);
            workload.observed = Some(observed(WorkloadState::Failed, now));
            workload.last_exit = Some(last_exit_of(&end, now));
            written.push(event("workload.failed", &row.cause));
        }
        // A relaunch's spawn, or a policy restart's, was refused: nothing runs.
        WorkloadObservation::Failed { run, code, .. }
            if run >= row.run && state != Some(WorkloadState::Failed) =>
        {
            workload.observed = Some(observed(WorkloadState::Failed, now));
            workload.last_exit = Some(WorkloadLastExit {
                code: None,
                signal: None,
                at: now,
                cause: WorkloadExitCause::StartFailed,
            });
            workload.applied = None;
            written.push(WorkloadEvent {
                transition: "workload.failed",
                operation: &row.cause,
                refusal: Some(code),
                step: None,
            });
        }
        _ => {}
    }
    Applied {
        workload,
        ran_to,
        written,
    }
}

impl App {
    /// The reconcile pass of decision 8, once per daemon process, before any workload route
    /// answers and before the maintenance round records an observation.
    pub(super) async fn reconcile_workloads(&self) {
        self.workload_reconcile
            .get_or_init(|| self.reconcile_workloads_now())
            .await;
    }

    /// Decision 8, for each record an earlier daemon left. Desired `running`: `observed` null
    /// first, the predicates re-checked (one that fails ends the workload `failed`), every
    /// cgroup of the workload removed, and only then the relaunch, whose spawn the driver never
    /// makes while a cgroup of the workload exists. Desired `running` with a lease that ended
    /// while no daemon ran: the lease ends it, nothing is spawned. Desired `stopped`: a leftover
    /// cgroup removed.
    #[allow(clippy::too_many_lines)] // Decision 8 for each record, in its order, auditable in one place.
    async fn reconcile_workloads_now(&self) {
        let rows = match self
            .store_io(|| self.store.deployment_workloads(&self.deployment))
            .await
        {
            Ok(rows) => rows,
            Err(error) => {
                tracing::error!(%error, "workload reconcile could not read the records");
                return;
            }
        };
        let snapshot = self.driver.machine().snapshot;
        for (scope, row) in rows {
            let guard = self.workload_locks.lock(&row.workload.id).await;
            let mut workload = row.workload.clone();
            let now = self.authority.now();
            let at = now.to_rfc3339();
            if workload.desired == WorkloadDesired::Stopped {
                let _ = run_maintenance_driver(self.driver.workload_clear(&workload.id)).await;
                if state_of(&workload) != Some(WorkloadState::Stopped) {
                    workload.observed = Some(observed(WorkloadState::Stopped, now));
                    workload.last_exit = Some(WorkloadLastExit {
                        code: None,
                        signal: None,
                        at: now,
                        cause: WorkloadExitCause::Stop,
                    });
                    let _ = self
                        .store_io(|| {
                            self.store.write_workload(
                                &scope,
                                &workload,
                                None,
                                None,
                                &[event("workload.stopped", &row.cause)],
                                &at,
                            )
                        })
                        .await;
                }
                continue;
            }
            if workload.lease_expires_at.is_some_and(|ends| ends <= now) {
                // The lease ended while no daemon ran: its owner is gone, so the lease ends the
                // workload before anything is spawned again.
                let _ = run_maintenance_driver(self.driver.workload_clear(&workload.id)).await;
                self.expire_lease(&scope, row, now, guard).await;
                continue;
            }
            if state_of(&workload).is_some_and(WorkloadState::is_at_rest) {
                // An end the earlier daemon recorded is not undone by its restart.
                let _ = run_maintenance_driver(self.driver.workload_clear(&workload.id)).await;
                continue;
            }
            workload.observed = None;
            if self
                .store_io(|| {
                    self.store
                        .write_workload(&scope, &workload, None, None, &[], &at)
                })
                .await
                .is_err()
            {
                continue;
            }
            if let Some(code) = relaunch_refusal(self, &row.spec) {
                workload.observed = Some(observed(WorkloadState::Failed, now));
                workload.last_exit = Some(WorkloadLastExit {
                    code: None,
                    signal: None,
                    at: now,
                    cause: WorkloadExitCause::StartFailed,
                });
                workload.applied = None;
                let _ = self
                    .store_io(|| {
                        self.store.write_workload(
                            &scope,
                            &workload,
                            None,
                            None,
                            &[WorkloadEvent {
                                transition: "workload.failed",
                                operation: &row.cause,
                                refusal: Some(code),
                                step: None,
                            }],
                            &at,
                        )
                    })
                    .await;
                continue;
            }
            let cleared = run_maintenance_driver(self.driver.workload_clear(&workload.id))
                .await
                .is_ok();
            let run = row.run + 1;
            if row.run > 0 {
                workload.restarts += 1;
                workload.last_exit = Some(WorkloadLastExit {
                    code: None,
                    signal: None,
                    at: now,
                    cause: WorkloadExitCause::DaemonRestart,
                });
            }
            workload.applied = None;
            workload.observed = if cleared {
                Some(observed(WorkloadState::Starting, now))
            } else {
                None
            };
            if self
                .store_io(|| {
                    self.store
                        .write_workload(&scope, &workload, None, Some(run), &[], &at)
                })
                .await
                .is_err()
            {
                continue;
            }
            self.driver.workload_relaunch(WorkloadRun {
                id: workload.id.clone(),
                run,
                spec: row.spec.clone(),
                capability_snapshot: snapshot.clone(),
            });
        }
    }

    /// One maintenance round: the reconcile pass first, then what the driver observed of each
    /// workload, written with its event. A workload a route holds is left to the next round.
    pub(super) async fn supervise_workloads(&self) {
        self.reconcile_workloads().await;
        let Ok(rows) = self
            .store_io(|| self.store.deployment_workloads(&self.deployment))
            .await
        else {
            return;
        };
        for (scope, row) in rows {
            let Some(guard) = self.workload_locks.try_lock(&row.workload.id) else {
                continue;
            };
            // Read again under the lock: a route may have moved it since the listing.
            let Ok(Some(row)) = self
                .store_io(|| self.store.workload(&scope, &row.workload.id))
                .await
            else {
                continue;
            };
            self.supervise_one(&scope, row, guard).await;
        }
    }

    async fn supervise_one(&self, scope: &Scope, row: WorkloadRow, guard: OwnedMutexGuard<()>) {
        let now = self.authority.now();
        if row.workload.desired == WorkloadDesired::Running
            && row
                .workload
                .lease_expires_at
                .is_some_and(|ends| ends <= now)
        {
            self.expire_lease(scope, row, now, guard).await;
            return;
        }
        if row.workload.desired == WorkloadDesired::Stopped {
            self.settle_stop(scope, &row, now).await;
            return;
        }
        let applied = apply_observation(&row, self.driver.workload_observe(&row.workload.id), now);
        if applied.written.is_empty() {
            return;
        }
        let at = now.to_rfc3339();
        let _ = self
            .store_io(|| {
                self.store.write_workload(
                    scope,
                    &applied.workload,
                    None,
                    applied.ran_to,
                    &applied.written,
                    &at,
                )
            })
            .await;
    }

    /// Desired `stopped`: a leftover cgroup of the workload is removed, and a stop whose driver
    /// call failed ends once none is left. A stop the daemon made because the lease ended ends
    /// as the lease's, with cause `lease-expired` and `workload.lease-expired`.
    async fn settle_stop(
        &self,
        scope: &Scope,
        row: &WorkloadRow,
        now: chrono::DateTime<chrono::Utc>,
    ) {
        let id = &row.workload.id;
        if self.driver.workload_cgroup_exists(id) {
            let _ = run_maintenance_driver(self.driver.workload_clear(id)).await;
            return;
        }
        if state_of(&row.workload) != Some(WorkloadState::Stopping) {
            return;
        }
        let by_lease = self.is_lease_expiry(scope, &row.cause).await;
        let (cause, transition) = if by_lease {
            (WorkloadExitCause::LeaseExpired, "workload.lease-expired")
        } else {
            (WorkloadExitCause::Stop, "workload.stopped")
        };
        let mut workload = row.workload.clone();
        workload.observed = Some(observed(WorkloadState::Stopped, now));
        workload.last_exit = Some(WorkloadLastExit {
            code: None,
            signal: None,
            at: now,
            cause,
        });
        let at = now.to_rfc3339();
        let _ = self
            .store_io(|| {
                self.store.write_workload(
                    scope,
                    &workload,
                    None,
                    None,
                    &[event(transition, &row.cause)],
                    &at,
                )
            })
            .await;
    }

    /// Whether `operation` is a stop the daemon reserved because a lease ended.
    async fn is_lease_expiry(&self, scope: &Scope, operation: &str) -> bool {
        matches!(
            self.store_io(|| self.store.operation(scope, operation)).await,
            Ok(Some(record))
                if record.actor == WORKLOAD_SUPERVISOR_ACTOR
                    && record.operation_kind == "workloads.stop"
        )
    }

    /// The daemon's stop of a workload whose lease ended (bundle `0.34.0`): a `workloads.stop`
    /// row under [`WORKLOAD_SUPERVISOR_ACTOR`] is durable, and the record `stopping` with desired
    /// `stopped`, before the driver acts; the row completes with the record `stopped`, cause
    /// `lease-expired`, and `workload.lease-expired`. A stop the driver could not make leaves the
    /// record `stopping`, which a later round ends as the lease's once no cgroup of the
    /// workload is left.
    async fn expire_lease(
        &self,
        scope: &Scope,
        row: WorkloadRow,
        now: chrono::DateTime<chrono::Utc>,
        guard: OwnedMutexGuard<()>,
    ) {
        let id = row.workload.id.clone();
        let Some(new) = expiry_operation(scope, &id, now) else {
            return;
        };
        if !matches!(
            self.store_io(|| self.store.reserve(&new)).await,
            Ok(Reservation::Accepted)
        ) {
            return;
        }
        let op = new.operation.clone();
        let at = now.to_rfc3339();
        let mut workload = row.workload.clone();
        workload.desired = WorkloadDesired::Stopped;
        workload.observed = Some(observed(WorkloadState::Stopping, now));
        // The expiry is the workload's cause from here on: a round that ends a stop the driver
        // could not make reads it, and ends the workload as the lease's.
        if self
            .store_io(|| {
                self.store.write_workload(
                    scope,
                    &workload,
                    Some(&op),
                    None,
                    &[event("workload.stopping", &op)],
                    &at,
                )
            })
            .await
            .is_err()
        {
            return;
        }
        // The stop may wait a grace of up to `MAX_WORKLOAD_STOP_GRACE_MS`: it is queued for the
        // runtime's expiry step, which runs it as its own task. The workload is marked in flight
        // under its stripe and the stripe let go: the round goes on, no later round settles or
        // kills the workload before the stop has ended, a route on it waits for the end up to
        // the deadline, and the other workloads of the stripe wait on nothing.
        let stop = row.spec.stop_or_default();
        let deadline =
            std::time::Duration::from_millis(stop.grace_ms) + self.maintenance_driver_timeout;
        let mark = self.workload_locks.mark_in_flight(&id, deadline);
        drop(guard);
        let expiry = ExpiryStop {
            driver: Arc::clone(&self.driver),
            store: Arc::clone(&self.store),
            slots: Arc::clone(&self.blocking_store_slots),
            authority: Arc::clone(&self.authority),
            stripe: self.workload_locks.stripe(&id),
            scope: scope.clone(),
            op,
            workload,
            stop,
            deadline,
        };
        self.workload_expiries.queue(expiry.run(mark));
    }
}

/// The row the daemon reserves for the stop of a workload whose lease ended: its own actor, the
/// kind of a stop, and the request hash of a stop's empty body.
fn expiry_operation(
    scope: &Scope,
    id: &str,
    now: chrono::DateTime<chrono::Utc>,
) -> Option<NewOperation> {
    let address = format!("/v1/workloads/{id}/stop");
    let request_hash =
        substrate_wire::canonical_request_hash_v2("POST", &address, &serde_json::json!({}), None)
            .ok()?;
    Some(NewOperation {
        scope: scope.clone(),
        operation: format!("op_supervisor_{}", ulid::Ulid::generate()),
        operation_kind: "workloads.stop".to_owned(),
        request_hash,
        accepted_at: now.to_rfc3339(),
        capability_snapshot: None,
        actor: WORKLOAD_SUPERVISOR_ACTOR.to_owned(),
        principal: None,
        grant_ref: None,
        platform_principal: None,
        resource: Some(id.to_owned()),
    })
}
