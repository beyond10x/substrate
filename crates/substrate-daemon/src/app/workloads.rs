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
//! The daemon's application code spawns no task. A relaunch after a daemon restart and the end of
//! a run are recorded by the maintenance round ([`App::supervise_workloads`]), which asks the
//! driver what it observed of each workload and writes each transition with its event. The first
//! round, and the first workload route, run the reconcile pass of decision 8 once.

use std::collections::hash_map::DefaultHasher;
use std::hash::{Hash as _, Hasher as _};
use std::sync::Arc;

use axum::Extension;
use axum::body::Body;
use axum::extract::{Path, RawQuery, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::Response;
use substrate_host::{WorkloadObservation, WorkloadRun, WorkloadRunEnd};
use substrate_store::{Scope, WorkloadEvent, WorkloadRow};
use substrate_wire::{
    EmptyInput, Success, Workload, WorkloadAbsence, WorkloadDeployInput, WorkloadDesired,
    WorkloadExitCause, WorkloadLastExit, WorkloadList, WorkloadLogLine, WorkloadLogs,
    WorkloadObserved, WorkloadState,
};
use tokio::sync::{Mutex, OwnedMutexGuard};

use super::operations::{
    BoundMutation, begin, check_egress_aperture, decode_mutation, finish_driver_error,
    image_failure, refuse_before_dispatch_response,
};
use super::responses::{
    completed, failure, query_is_empty, request_id, schema_invalid, store_failure, success,
};
use super::service::run_maintenance_driver;
use super::{App, Identity};

/// The lock stripes workload mutations of one id share.
const WORKLOAD_LOCK_STRIPES: usize = 64;

/// The locks of the workload routes: one stripe per workload id, held by a mutation and by the
/// round that records an observation, and one admission lock a deploy takes, so two deploys
/// cannot both pass the bounds or both take one name.
pub(crate) struct WorkloadLocks {
    stripes: Vec<Arc<Mutex<()>>>,
    admission: Mutex<()>,
}

impl Default for WorkloadLocks {
    fn default() -> Self {
        Self {
            stripes: (0..WORKLOAD_LOCK_STRIPES)
                .map(|_| Arc::new(Mutex::new(())))
                .collect(),
            admission: Mutex::new(()),
        }
    }
}

impl WorkloadLocks {
    fn stripe(&self, id: &str) -> Arc<Mutex<()>> {
        let mut hasher = DefaultHasher::new();
        id.hash(&mut hasher);
        let index = usize::try_from(hasher.finish()).unwrap_or(usize::MAX) % self.stripes.len();
        Arc::clone(&self.stripes[index])
    }

    async fn lock(&self, id: &str) -> OwnedMutexGuard<()> {
        self.stripe(id).lock_owned().await
    }

    fn try_lock(&self, id: &str) -> Option<OwnedMutexGuard<()>> {
        self.stripe(id).try_lock_owned().ok()
    }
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
    }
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
    let request_id = request_id(app, headers);
    let address = match kind {
        "workloads.delete" => format!("/v1/workloads/{id}"),
        _ => format!(
            "/v1/workloads/{id}/{}",
            kind.trim_start_matches("workloads.")
        ),
    };
    let mutation = decode_mutation::<EmptyInput>(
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
        let response = workload_failure(&request_id, Some(&op), code, "workload");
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
    Ok(Admitted {
        scope,
        row,
        op,
        request_id,
        _guard: guard,
    })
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
/// `stopping`, the driver's stop, `stopped`. From `exited` or `failed` straight to `stopped`;
/// a stopped workload answers its record unchanged.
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
    if matches!(state, Some(WorkloadState::Exited | WorkloadState::Failed)) {
        // No run exists; the driver's stop settles what it observes of the workload.
        let _ = app.driver.workload_stop(&id).await;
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
    match app.driver.workload_stop(&id).await {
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
    /// makes while a cgroup of the workload exists. Desired `stopped`: a leftover cgroup removed.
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
            let _guard = self.workload_locks.lock(&row.workload.id).await;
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
            let Some(_guard) = self.workload_locks.try_lock(&row.workload.id) else {
                continue;
            };
            // Read again under the lock: a route may have moved it since the listing.
            let Ok(Some(row)) = self
                .store_io(|| self.store.workload(&scope, &row.workload.id))
                .await
            else {
                continue;
            };
            self.supervise_one(&scope, row).await;
        }
    }

    async fn supervise_one(&self, scope: &Scope, row: WorkloadRow) {
        let mut workload = row.workload.clone();
        let state = state_of(&workload);
        let now = self.authority.now();
        let at = now.to_rfc3339();
        let mut written = Vec::new();
        if workload.desired == WorkloadDesired::Stopped {
            if self.driver.workload_cgroup_exists(&workload.id) {
                let _ = run_maintenance_driver(self.driver.workload_clear(&workload.id)).await;
                return;
            }
            // A stop whose driver call failed ends once no cgroup of the workload is left.
            if state == Some(WorkloadState::Stopping) {
                workload.observed = Some(observed(WorkloadState::Stopped, now));
                workload.last_exit = Some(WorkloadLastExit {
                    code: None,
                    signal: None,
                    at: now,
                    cause: WorkloadExitCause::Stop,
                });
                written.push(event("workload.stopped", &row.cause));
            }
        } else {
            match self.driver.workload_observe(&workload.id) {
                WorkloadObservation::Running { run, applied }
                    if run == row.run
                        && (state != Some(WorkloadState::Running)
                            || workload.applied.as_ref().map(|applied| applied.run)
                                != Some(run)) =>
                {
                    workload.observed = Some(observed(WorkloadState::Running, now));
                    workload.applied = Some(applied);
                    written.push(event("workload.running", &row.cause));
                }
                WorkloadObservation::Ended { run, end }
                    if run == row.run
                        && matches!(
                            state,
                            Some(WorkloadState::Running | WorkloadState::Starting)
                        ) =>
                {
                    workload.observed = Some(observed(WorkloadState::Exited, now));
                    workload.last_exit = Some(last_exit_of(&end, now));
                    written.push(event("workload.exited", &row.cause));
                }
                WorkloadObservation::Failed { run, code, .. }
                    if run == row.run && state != Some(WorkloadState::Failed) =>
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
                    });
                }
                _ => {}
            }
        }
        if written.is_empty() {
            return;
        }
        let _ = self
            .store_io(|| {
                self.store
                    .write_workload(scope, &workload, None, None, &written, &at)
            })
            .await;
    }
}
