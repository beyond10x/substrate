//! The workload routes (ADR 0056) against a driver that runs workloads in memory
//! (`workload_driver`): the refusals of decision 10 in their order, the transitions of decision
//! 5 with their events, the reconcile pass of decision 8, the bounded log read and what the
//! ledger and the events never carry. Each refusal is compared with the wire crate's row, never
//! with a literal of this file.

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use axum::Extension;
use axum::body::{Body, to_bytes};
use axum::http::{Request, StatusCode};
use base64::Engine as _;
use serde_json::{Value, json};
use substrate_host::{WorkloadObservation, WorkloadRunEnd};
use substrate_store::{Scope, Store, WorkloadRow};
use substrate_wire::{
    IMAGE_ARCHIVE_UNSERVED, IMAGE_IN_USE, IMAGE_NOT_FOUND, MAX_WORKLOAD_LOG_READ_BYTES,
    MAX_WORKLOADS_PER_DEPLOYMENT, MAX_WORKLOADS_PER_SUBJECT, OperationState,
    WORKLOAD_CPU_OVER_CEILING, WORKLOAD_LIMIT, WORKLOAD_NAME_TAKEN, WORKLOAD_NOT_FOUND,
    WORKLOAD_NOT_STOPPED, WORKLOAD_UNSERVED, WorkloadDeployInput, WorkloadLogLine,
    WorkloadLogStream, image_refusal, workload_refusal,
};
use tower::ServiceExt as _;

use super::workload_driver::{WorkloadMemory, workload_app, workload_app_ahead, workload_app_over};
use crate::app::{App, Identity, router};

const DEPLOYMENT: &str = "dep_workloads";
const SUBJECT: &str = "local:1000";
const OTHER: &str = "local:1001";
/// The bytes of the one image every case deploys on; the driver publishes it as named.
const IMAGE_BYTES: &[u8] = b"a workload image";
/// A value of `env` no answer, ledger row or event may hold.
const SECRET_VALUE: &str = "env-value-never-in-an-event";
/// A line a program wrote, which no event may hold.
const LOG_TEXT: &str = "a-byte-the-program-wrote";

fn digest() -> String {
    format!("sha256:{}", "a".repeat(64))
}

fn operation_id() -> String {
    static NEXT: AtomicUsize = AtomicUsize::new(0);
    format!("op-workloads-{:05}", NEXT.fetch_add(1, Ordering::Relaxed))
}

fn scope(subject: &str) -> Scope {
    Scope {
        deployment: DEPLOYMENT.to_owned(),
        subject: subject.to_owned(),
    }
}

async fn call(
    app: &Arc<App>,
    subject: &str,
    method: &str,
    uri: &str,
    body: Option<Value>,
) -> (StatusCode, Value) {
    let request = Request::builder()
        .method(method)
        .uri(uri)
        .header("content-type", "application/json")
        .body(body.map_or_else(Body::empty, |value| {
            Body::from(serde_json::to_vec(&value).expect("request JSON"))
        }))
        .expect("request");
    let identity = Identity {
        subject: subject.to_owned(),
        actor: "workloads-test".to_owned(),
        principal: None,
    };
    let response = router(Arc::clone(app))
        .layer(Extension(identity))
        .oneshot(request)
        .await
        .expect("router response");
    let status = response.status();
    let body = to_bytes(response.into_body(), 4 * 1_048_576)
        .await
        .expect("response bytes");
    (
        status,
        serde_json::from_slice(&body).expect("response JSON"),
    )
}

async fn mutate(
    app: &Arc<App>,
    subject: &str,
    method: &str,
    uri: &str,
    operation: &str,
    input: Value,
) -> (StatusCode, Value) {
    call(
        app,
        subject,
        method,
        uri,
        Some(json!({"op": operation, "input": input})),
    )
    .await
}

/// An available record of the image for `subject`.
async fn upload(app: &Arc<App>, subject: &str) {
    let digest = digest();
    let created = mutate(
        app,
        subject,
        "POST",
        "/v1/images",
        &operation_id(),
        json!({"digest": digest, "size_bytes": IMAGE_BYTES.len()}),
    )
    .await;
    assert_eq!(created.0, StatusCode::CREATED, "{}", created.1);
    let chunk = mutate(
        app,
        subject,
        "POST",
        &format!("/v1/images/{digest}/chunks"),
        &operation_id(),
        json!({
            "offset": 0,
            "content": base64::engine::general_purpose::STANDARD.encode(IMAGE_BYTES)
        }),
    )
    .await;
    assert_eq!(chunk.0, StatusCode::OK, "{}", chunk.1);
    let complete = mutate(
        app,
        subject,
        "POST",
        &format!("/v1/images/{digest}/complete"),
        &operation_id(),
        json!({}),
    )
    .await;
    assert_eq!(complete.0, StatusCode::OK, "{}", complete.1);
}

/// The story's spec, named `name`.
fn spec(name: &str) -> Value {
    json!({
        "name": name,
        "image": {"digest": digest()},
        "argv": ["/bin/probe", "say", "hello"],
        "env": {"GREETING": SECRET_VALUE},
        "restart": "never",
        "limits": {"processes": 16, "memory_bytes": 67_108_864, "cpu_millicores": 500},
        "labels": {}
    })
}

async fn deploy(
    app: &Arc<App>,
    subject: &str,
    operation: &str,
    spec: Value,
) -> (StatusCode, Value) {
    mutate(app, subject, "POST", "/v1/workloads", operation, spec).await
}

/// A deploy of `name` that runs, and its id.
async fn deployed(app: &Arc<App>, name: &str) -> String {
    let answer = deploy(app, SUBJECT, &operation_id(), spec(name)).await;
    assert_eq!(answer.0, StatusCode::CREATED, "{}", answer.1);
    answer.1["result"]["id"]
        .as_str()
        .expect("a workload id")
        .to_owned()
}

async fn act(app: &Arc<App>, subject: &str, id: &str, action: &str) -> (StatusCode, Value) {
    mutate(
        app,
        subject,
        "POST",
        &format!("/v1/workloads/{id}/{action}"),
        &operation_id(),
        json!({}),
    )
    .await
}

async fn get(app: &Arc<App>, subject: &str, id: &str) -> (StatusCode, Value) {
    call(app, subject, "GET", &format!("/v1/workloads/{id}"), None).await
}

fn recorded(app: &App, subject: &str, operation: &str) -> OperationState {
    app.store
        .operation(&scope(subject), operation)
        .expect("row lookup")
        .expect("a recorded row")
        .state
}

/// The answer is the wire crate's workload row of `code` at `address`.
fn assert_workload_refusal(answer: &(StatusCode, Value), code: &str, address: &str) {
    let (status, body) = answer;
    let row = workload_refusal(code).expect("a row of the wire crate's table");
    assert_eq!(body["error"]["code"], code, "{body}");
    assert_eq!(status.as_u16(), row.status, "{body}");
    assert_eq!(body["error"]["message"], row.message, "{body}");
    assert_eq!(body["error"]["address"], address, "{body}");
}

/// Every event of `subject`, serialized.
fn events(store: &Store, subject: &str) -> Vec<Value> {
    let page = store
        .events(&scope(subject), None, 1_000)
        .expect("the event store")
        .expect("a page");
    page.items
        .iter()
        .map(|event| serde_json::to_value(event).expect("event JSON"))
        .collect()
}

fn transitions_of(store: &Store, subject: &str, id: &str) -> Vec<String> {
    events(store, subject)
        .into_iter()
        .filter(|event| event["resource"] == id)
        .map(|event| {
            event["transition"]
                .as_str()
                .expect("a transition")
                .to_owned()
        })
        .collect()
}

/// A row as a deploy writes it before dispatch, `run` its counter.
fn row(id: &str, name: &str, run: u64, cause: &str) -> WorkloadRow {
    let spec: WorkloadDeployInput = serde_json::from_value(spec(name)).expect("the spec");
    let now = chrono::Utc::now();
    let mut workload: substrate_wire::Workload = serde_json::from_value(json!({
        "id": id,
        "name": name,
        "image": {"digest": digest()},
        "argv": spec.argv,
        "cwd": "/",
        "env_names": ["GREETING"],
        "restart": "never",
        "limits": {"processes": 16, "memory_bytes": 67_108_864, "cpu_millicores": 500},
        "labels": {},
        "desired": "running",
        "observed": {"state": "starting", "probed_at": now},
        "restarts": 0,
        "last_exit": null,
        "created_at": now
    }))
    .expect("a record");
    if run > 0 {
        workload.observed = Some(substrate_wire::WorkloadObserved {
            state: substrate_wire::WorkloadState::Running,
            probed_at: now,
        });
    }
    WorkloadRow {
        workload,
        spec,
        cause: cause.to_owned(),
        run,
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_deploy_runs_with_its_events_and_a_replay_answers_the_same_workload() {
    let (_directory, app, memory, store) = workload_app(DEPLOYMENT, |_| {});
    upload(&app, SUBJECT).await;
    let operation = operation_id();
    let first = deploy(&app, SUBJECT, &operation, spec("web")).await;
    assert_eq!(first.0, StatusCode::CREATED, "{}", first.1);
    let id = first.1["result"]["id"].as_str().expect("an id").to_owned();
    assert!(substrate_wire::valid_workload_id(&id), "{id}");
    assert_eq!(first.1["result"]["desired"], "running");
    assert_eq!(first.1["result"]["observed"]["state"], "running");
    assert_eq!(first.1["result"]["applied"]["run"], 1);
    assert_eq!(first.1["result"]["applied"]["image"]["digest"], digest());
    assert_eq!(first.1["result"]["env_names"], json!(["GREETING"]));
    assert_eq!(memory.calls(), [format!("start {id} 1")]);
    let replay = deploy(&app, SUBJECT, &operation, spec("web")).await;
    assert_eq!(replay.1["result"]["id"], id, "{}", replay.1);
    let listed = call(&app, SUBJECT, "GET", "/v1/workloads", None).await;
    assert_eq!(
        listed.1["result"]["items"].as_array().map(Vec::len),
        Some(1)
    );
    let deployed_events = events(&store, SUBJECT)
        .into_iter()
        .filter(|event| event["resource"] == id.as_str())
        .collect::<Vec<_>>();
    assert_eq!(
        deployed_events
            .iter()
            .map(|event| event["transition"].clone())
            .collect::<Vec<_>>(),
        [json!("workload.deployed"), json!("workload.running")]
    );
    for event in &deployed_events {
        assert_eq!(event["resource_kind"], "workload");
        assert_eq!(
            event["cause"],
            json!({"kind": "operation", "operation": operation})
        );
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_stop_a_start_and_a_delete_move_the_workload_with_their_events() {
    let (_directory, app, memory, store) = workload_app(DEPLOYMENT, |_| {});
    upload(&app, SUBJECT).await;
    let id = deployed(&app, "web").await;
    let refused = mutate(
        &app,
        SUBJECT,
        "DELETE",
        &format!("/v1/workloads/{id}"),
        &operation_id(),
        json!({}),
    )
    .await;
    assert_workload_refusal(&refused, WORKLOAD_NOT_STOPPED, "workload");
    assert_eq!(
        get(&app, SUBJECT, &id).await.1["result"]["observed"]["state"],
        "running"
    );
    let stopped = act(&app, SUBJECT, &id, "stop").await;
    assert_eq!(stopped.0, StatusCode::OK, "{}", stopped.1);
    assert_eq!(stopped.1["result"]["observed"]["state"], "stopped");
    assert_eq!(stopped.1["result"]["desired"], "stopped");
    assert_eq!(stopped.1["result"]["last_exit"]["cause"], "stop");
    let before = transitions_of(&store, SUBJECT, &id);
    assert_eq!(
        before[before.len() - 2..],
        ["workload.stopping", "workload.stopped"]
    );
    let again = act(&app, SUBJECT, &id, "stop").await;
    assert_eq!(again.1["result"], stopped.1["result"]);
    assert_eq!(transitions_of(&store, SUBJECT, &id), before);
    let started = act(&app, SUBJECT, &id, "start").await;
    assert_eq!(started.0, StatusCode::OK, "{}", started.1);
    assert_eq!(started.1["result"]["observed"]["state"], "running");
    assert_eq!(started.1["result"]["restarts"], 1);
    assert_eq!(started.1["result"]["applied"]["run"], 2);
    let running_again = act(&app, SUBJECT, &id, "start").await;
    assert_eq!(running_again.1["result"], started.1["result"]);
    act(&app, SUBJECT, &id, "stop").await;
    let deleted = mutate(
        &app,
        SUBJECT,
        "DELETE",
        &format!("/v1/workloads/{id}"),
        &operation_id(),
        json!({}),
    )
    .await;
    assert_eq!(deleted.0, StatusCode::OK, "{}", deleted.1);
    assert_eq!(deleted.1["result"]["absent"], true);
    assert_workload_refusal(
        &get(&app, SUBJECT, &id).await,
        WORKLOAD_NOT_FOUND,
        "workload",
    );
    let logs = call(
        &app,
        SUBJECT,
        "GET",
        &format!("/v1/workloads/{id}/logs"),
        None,
    )
    .await;
    assert_workload_refusal(&logs, WORKLOAD_NOT_FOUND, "workload");
    assert_eq!(
        transitions_of(&store, SUBJECT, &id)
            .last()
            .map(String::as_str),
        Some("workload.deleted")
    );
    assert!(memory.calls().contains(&format!("forget {id}")));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_end_under_never_is_exited_with_its_status_and_its_event() {
    let (_directory, app, memory, store) = workload_app(DEPLOYMENT, |_| {});
    upload(&app, SUBJECT).await;
    let id = deployed(&app, "once").await;
    memory.set_ended(
        &id,
        1,
        WorkloadRunEnd {
            code: Some(3),
            signal: None,
            limit: false,
        },
    );
    app.supervise_workloads().await;
    let read = get(&app, SUBJECT, &id).await;
    assert_eq!(read.1["result"]["observed"]["state"], "exited");
    assert_eq!(read.1["result"]["last_exit"]["code"], 3);
    assert_eq!(read.1["result"]["last_exit"]["cause"], "exit");
    assert_eq!(read.1["result"]["restarts"], 0);
    app.supervise_workloads().await;
    assert_eq!(
        transitions_of(&store, SUBJECT, &id),
        ["workload.deployed", "workload.running", "workload.exited"]
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_workload_log_read_answers_at_most_1_mib() {
    let (_directory, app, memory, _store) = workload_app(DEPLOYMENT, |_| {});
    upload(&app, SUBJECT).await;
    let id = deployed(&app, "chatty").await;
    let line = "x".repeat(16 * 1024);
    *memory.lines.lock() = (0..128)
        .map(|_| WorkloadLogLine {
            stream: WorkloadLogStream::Stdout,
            run: 1,
            text: line.clone(),
            truncated: false,
        })
        .collect();
    let read = call(
        &app,
        SUBJECT,
        "GET",
        &format!("/v1/workloads/{id}/logs"),
        None,
    )
    .await;
    assert_eq!(read.0, StatusCode::OK, "{}", read.1);
    let lines = read.1["result"]["lines"].as_array().expect("lines");
    let bytes: u64 = lines
        .iter()
        .map(|line| line["text"].as_str().map_or(0, str::len) as u64)
        .sum();
    assert!(bytes <= MAX_WORKLOAD_LOG_READ_BYTES, "{bytes}");
    assert_eq!(bytes, MAX_WORKLOAD_LOG_READ_BYTES);
    assert_eq!(read.1["result"]["discarded_bytes"], 64 * 16 * 1024);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn no_workload_event_carries_env_or_a_log_byte() {
    let (_directory, app, memory, store) = workload_app(DEPLOYMENT, |_| {});
    upload(&app, SUBJECT).await;
    let id = deployed(&app, "quiet").await;
    *memory.lines.lock() = vec![WorkloadLogLine {
        stream: WorkloadLogStream::Stdout,
        run: 1,
        text: LOG_TEXT.to_owned(),
        truncated: false,
    }];
    let logs = call(
        &app,
        SUBJECT,
        "GET",
        &format!("/v1/workloads/{id}/logs"),
        None,
    )
    .await;
    assert_eq!(logs.1["result"]["lines"][0]["text"], LOG_TEXT);
    act(&app, SUBJECT, &id, "stop").await;
    mutate(
        &app,
        SUBJECT,
        "DELETE",
        &format!("/v1/workloads/{id}"),
        &operation_id(),
        json!({}),
    )
    .await;
    let serialized = serde_json::to_string(&events(&store, SUBJECT)).expect("events JSON");
    assert!(serialized.contains("workload.deleted"));
    assert!(!serialized.contains(SECRET_VALUE), "{serialized}");
    assert!(!serialized.contains(LOG_TEXT), "{serialized}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_workload_env_is_not_in_the_ledger() {
    let (_directory, app, _memory, _store) = workload_app(DEPLOYMENT, |_| {});
    upload(&app, SUBJECT).await;
    let operation = operation_id();
    let answer = deploy(&app, SUBJECT, &operation, spec("web")).await;
    assert_eq!(answer.0, StatusCode::CREATED, "{}", answer.1);
    assert!(!answer.1.to_string().contains(SECRET_VALUE));
    let row = app
        .store
        .operation(&scope(SUBJECT), &operation)
        .expect("row lookup")
        .expect("a row");
    let ledger = format!("{row:?}");
    assert!(!ledger.contains(SECRET_VALUE), "{ledger}");
    let read = call(&app, SUBJECT, "GET", &format!("/v1/ops/{operation}"), None).await;
    assert!(!read.1.to_string().contains(SECRET_VALUE), "{}", read.1);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn another_subjects_workload_is_not_found() {
    let (_directory, app, _memory, _store) = workload_app(DEPLOYMENT, |_| {});
    upload(&app, SUBJECT).await;
    let id = deployed(&app, "mine").await;
    assert_workload_refusal(&get(&app, OTHER, &id).await, WORKLOAD_NOT_FOUND, "workload");
    for action in ["stop", "start"] {
        let operation = operation_id();
        let answer = mutate(
            &app,
            OTHER,
            "POST",
            &format!("/v1/workloads/{id}/{action}"),
            &operation,
            json!({}),
        )
        .await;
        assert_workload_refusal(&answer, WORKLOAD_NOT_FOUND, "workload");
        assert_eq!(recorded(&app, OTHER, &operation), OperationState::Refused);
    }
    let deleted = mutate(
        &app,
        OTHER,
        "DELETE",
        &format!("/v1/workloads/{id}"),
        &operation_id(),
        json!({}),
    )
    .await;
    assert_workload_refusal(&deleted, WORKLOAD_NOT_FOUND, "workload");
    let logs = call(
        &app,
        OTHER,
        "GET",
        &format!("/v1/workloads/{id}/logs"),
        None,
    )
    .await;
    assert_workload_refusal(&logs, WORKLOAD_NOT_FOUND, "workload");
    let listed = call(&app, OTHER, "GET", "/v1/workloads", None).await;
    assert_eq!(listed.1["result"]["items"], json!([]));
    assert_eq!(
        get(&app, SUBJECT, &id).await.1["result"]["observed"]["state"],
        "running"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn deleting_a_workload_removes_its_image_hold() {
    let (_directory, app, _memory, store) = workload_app(DEPLOYMENT, |_| {});
    upload(&app, SUBJECT).await;
    let id = deployed(&app, "held").await;
    assert_eq!(
        store.image_hold(&scope(SUBJECT), &id).expect("hold lookup"),
        Some(digest())
    );
    let in_use = mutate(
        &app,
        SUBJECT,
        "DELETE",
        &format!("/v1/images/{}", digest()),
        &operation_id(),
        json!({}),
    )
    .await;
    assert_eq!(in_use.1["error"]["code"], IMAGE_IN_USE, "{}", in_use.1);
    act(&app, SUBJECT, &id, "stop").await;
    let deleted = mutate(
        &app,
        SUBJECT,
        "DELETE",
        &format!("/v1/workloads/{id}"),
        &operation_id(),
        json!({}),
    )
    .await;
    assert_eq!(deleted.0, StatusCode::OK, "{}", deleted.1);
    assert_eq!(
        store.image_hold(&scope(SUBJECT), &id).expect("hold lookup"),
        None
    );
    assert_eq!(
        store
            .workload_image_holds(&scope(SUBJECT), &digest())
            .expect("holds"),
        0
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_33rd_workload_of_a_subject_is_a_workload_limit() {
    let (_directory, app, _memory, store) = workload_app(DEPLOYMENT, |_| {});
    upload(&app, SUBJECT).await;
    let at = chrono::Utc::now().to_rfc3339();
    for index in 0..MAX_WORKLOADS_PER_SUBJECT {
        let id = format!("wl_held{index}");
        store
            .insert_workload(
                &scope(SUBJECT),
                &row(&id, &format!("n{index}"), 0, "op"),
                &at,
            )
            .expect("a stored workload");
    }
    let operation = operation_id();
    let answer = deploy(&app, SUBJECT, &operation, spec("one-more")).await;
    assert_workload_refusal(&answer, WORKLOAD_LIMIT, "workload");
    assert_eq!(recorded(&app, SUBJECT, &operation), OperationState::Refused);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_129th_workload_of_a_deployment_is_a_workload_limit() {
    let (_directory, app, _memory, store) = workload_app(DEPLOYMENT, |_| {});
    upload(&app, SUBJECT).await;
    let at = chrono::Utc::now().to_rfc3339();
    for index in 0..MAX_WORKLOADS_PER_DEPLOYMENT {
        let subject = format!("local:{}", 2_000 + index / 16);
        store
            .insert_workload(
                &scope(&subject),
                &row(&format!("wl_d{index}"), &format!("n{index}"), 0, "op"),
                &at,
            )
            .expect("a stored workload");
    }
    let operation = operation_id();
    let answer = deploy(&app, SUBJECT, &operation, spec("one-more")).await;
    assert_workload_refusal(&answer, WORKLOAD_LIMIT, "workload");
    assert_eq!(recorded(&app, SUBJECT, &operation), OperationState::Refused);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn cpu_above_the_exec_cpu_cores_ceiling_is_refused() {
    let (_directory, app, memory, _store) = workload_app(DEPLOYMENT, |_| {});
    upload(&app, SUBJECT).await;
    let mut over = spec("hungry");
    over["limits"]["cpu_millicores"] = json!(1_001);
    let operation = operation_id();
    let answer = deploy(&app, SUBJECT, &operation, over).await;
    assert_workload_refusal(&answer, WORKLOAD_CPU_OVER_CEILING, "limits.cpu_millicores");
    assert_eq!(recorded(&app, SUBJECT, &operation), OperationState::Refused);
    assert!(memory.calls().is_empty());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_deploy_on_an_absent_image_is_image_not_found() {
    let (_directory, app, memory, _store) = workload_app(DEPLOYMENT, |_| {});
    let operation = operation_id();
    let answer = deploy(&app, SUBJECT, &operation, spec("imageless")).await;
    let row = image_refusal(IMAGE_NOT_FOUND).expect("the row");
    assert_eq!(answer.1["error"]["code"], IMAGE_NOT_FOUND, "{}", answer.1);
    assert_eq!(answer.0.as_u16(), row.status);
    assert_eq!(recorded(&app, SUBJECT, &operation), OperationState::Refused);
    assert!(memory.calls().is_empty());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_deploy_refusals_answer_in_decision_10_order() {
    // Steps 3 and 4: a subject at its bound deploying over the CPU ceiling is `workload.limit`.
    let (_directory, app, _memory, store) = workload_app(DEPLOYMENT, |_| {});
    upload(&app, SUBJECT).await;
    let at = chrono::Utc::now().to_rfc3339();
    for index in 0..MAX_WORKLOADS_PER_SUBJECT {
        store
            .insert_workload(
                &scope(SUBJECT),
                &row(&format!("wl_o{index}"), &format!("n{index}"), 0, "op"),
                &at,
            )
            .expect("a stored workload");
    }
    let mut over = spec("n0");
    over["limits"]["cpu_millicores"] = json!(2_000);
    let answer = deploy(&app, SUBJECT, &operation_id(), over.clone()).await;
    assert_workload_refusal(&answer, WORKLOAD_LIMIT, "workload");
    // Steps 4 and 5: over the ceiling with a name in use is `workload.cpu-over-ceiling`.
    let (_directory, app, _memory, _store) = workload_app(DEPLOYMENT, |_| {});
    upload(&app, SUBJECT).await;
    deployed(&app, "taken").await;
    let mut taken_and_over = spec("taken");
    taken_and_over["limits"]["cpu_millicores"] = json!(2_000);
    let answer = deploy(&app, SUBJECT, &operation_id(), taken_and_over).await;
    assert_workload_refusal(&answer, WORKLOAD_CPU_OVER_CEILING, "limits.cpu_millicores");
    // Steps 5 and 6: a name in use on an image the subject has no record of is
    // `workload.name-taken`.
    let mut taken_without_image = spec("taken");
    taken_without_image["image"]["digest"] = json!(format!("sha256:{}", "b".repeat(64)));
    let operation = operation_id();
    let answer = deploy(&app, SUBJECT, &operation, taken_without_image).await;
    assert_workload_refusal(&answer, WORKLOAD_NAME_TAKEN, "name");
    assert_eq!(recorded(&app, SUBJECT, &operation), OperationState::Refused);
    // Step 6 alone, then the aperture of step 7 behind it: an absent image first.
    let mut imageless_with_aperture = spec("fresh");
    imageless_with_aperture["image"]["digest"] = json!(format!("sha256:{}", "b".repeat(64)));
    imageless_with_aperture["aperture"] = json!("undeclared");
    let answer = deploy(&app, SUBJECT, &operation_id(), imageless_with_aperture).await;
    assert_eq!(answer.1["error"]["code"], IMAGE_NOT_FOUND, "{}", answer.1);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_deploy_without_the_fact_is_unserved_and_a_bad_shape_is_schema_invalid_first() {
    let (_directory, app, _memory, _store) = workload_app(DEPLOYMENT, |snapshot| {
        snapshot.facts.workload_supervised = None;
    });
    let operation = operation_id();
    let answer = deploy(&app, SUBJECT, &operation, spec("web")).await;
    assert_workload_refusal(&answer, WORKLOAD_UNSERVED, "workload");
    assert_eq!(recorded(&app, SUBJECT, &operation), OperationState::Refused);
    // Bundle 0.34.0 serves both members: a well-formed policy or lease is unserved here.
    let mut policy = spec("web");
    policy["restart"] = json!("on-failure");
    let mut lease = spec("web");
    lease["lease_ttl"] = json!(1_000);
    for served in [policy, lease] {
        let operation = operation_id();
        let answer = deploy(&app, SUBJECT, &operation, served).await;
        assert_workload_refusal(&answer, WORKLOAD_UNSERVED, "workload");
        assert_eq!(recorded(&app, SUBJECT, &operation), OperationState::Refused);
    }
    let mut timeout = spec("web");
    timeout["limits"]["timeout_ms"] = json!(1_000);
    let mut short_lease = spec("web");
    short_lease["lease_ttl"] = json!(999);
    let mut unknown_policy = spec("web");
    unknown_policy["restart"] = json!("sometimes");
    for shape in [timeout, short_lease, unknown_policy] {
        let answer = deploy(&app, SUBJECT, &operation_id(), shape).await;
        assert_eq!(answer.0, StatusCode::UNPROCESSABLE_ENTITY, "{}", answer.1);
        assert_eq!(
            answer.1["error"]["code"], "request.schema-invalid",
            "{}",
            answer.1
        );
    }
}

/// A store holding one running workload of run 1 and one stopped workload, as a daemon that was
/// killed leaves it, and the driver that ran them.
async fn killed_daemon() -> (
    tempfile::TempDir,
    Arc<Store>,
    Arc<WorkloadMemory>,
    String,
    String,
) {
    let (directory, app, memory, store) = workload_app(DEPLOYMENT, |_| {});
    upload(&app, SUBJECT).await;
    let running = deployed(&app, "again").await;
    let stopped = deployed(&app, "parked").await;
    act(&app, SUBJECT, &stopped, "stop").await;
    memory.calls.lock().clear();
    (directory, store, memory, running, stopped)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn reconcile_removes_the_old_cgroup_before_the_relaunch() {
    let (_directory, store, memory, running, stopped) = killed_daemon().await;
    let app = workload_app_over(Arc::clone(&store), Arc::clone(&memory), DEPLOYMENT);
    app.supervise_workloads().await;
    let calls = memory.calls();
    let clear = calls
        .iter()
        .position(|call| *call == format!("clear {running}"))
        .expect("the removal of the leftover cgroup");
    let relaunch = calls
        .iter()
        .position(|call| *call == format!("relaunch {running} 2"))
        .expect("the relaunch");
    assert!(clear < relaunch, "{calls:?}");
    assert!(memory.is_running(&running));
    let read = get(&app, SUBJECT, &running).await;
    assert_eq!(read.1["result"]["observed"]["state"], "running");
    assert_eq!(read.1["result"]["applied"]["run"], 2);
    assert_eq!(read.1["result"]["restarts"], 1);
    assert_eq!(read.1["result"]["last_exit"]["cause"], "daemon-restart");
    let of_it = events(&store, SUBJECT)
        .into_iter()
        .filter(|event| event["resource"] == running.as_str())
        .collect::<Vec<_>>();
    let relaunched = of_it.last().expect("an event of the relaunch");
    assert_eq!(relaunched["transition"], "workload.running");
    // Decision 7: the relaunch is no operation; its event names the deploy.
    assert_eq!(of_it[0]["transition"], "workload.deployed");
    assert_eq!(relaunched["cause"], of_it[0]["cause"]);
    let parked = get(&app, SUBJECT, &stopped).await;
    assert_eq!(parked.1["result"]["observed"]["state"], "stopped");
    assert_eq!(parked.1["result"]["restarts"], 0);
    assert!(
        !calls.contains(&format!("relaunch {stopped} 2")),
        "{calls:?}"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn reconcile_runs_before_the_workload_routes_answer() {
    let (_directory, store, memory, running, _stopped) = killed_daemon().await;
    // The driver of the second daemon has not relaunched anything yet: nothing it observes.
    memory.observations.lock().clear();
    let app = workload_app_over(Arc::clone(&store), Arc::clone(&memory), DEPLOYMENT);
    memory.observations.lock().clear();
    let read = get(&app, SUBJECT, &running).await;
    assert_eq!(
        read.1["result"]["observed"]["state"], "starting",
        "{}",
        read.1
    );
    let stored = store
        .workload(&scope(SUBJECT), &running)
        .expect("a lookup")
        .expect("the row");
    assert_eq!(stored.run, 2);
    assert!(memory.calls().contains(&format!("relaunch {running} 2")));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn reconcile_sets_observed_null_and_clears_probed_at_first() {
    let (_directory, store, memory, running, _stopped) = killed_daemon().await;
    memory.failing_clear.store(true, Ordering::SeqCst);
    let app = workload_app_over(Arc::clone(&store), Arc::clone(&memory), DEPLOYMENT);
    let read = get(&app, SUBJECT, &running).await;
    assert_eq!(read.1["result"]["observed"], Value::Null, "{}", read.1);
    // The driver spawns nothing while the cgroup stays: the round leaves it null.
    app.supervise_workloads().await;
    let read = get(&app, SUBJECT, &running).await;
    assert_eq!(read.1["result"]["observed"], Value::Null, "{}", read.1);
    assert!(!memory.is_running(&running));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_deploy_durable_but_never_dispatched_is_started_by_reconcile() {
    let (_directory, _app, memory, store) = workload_app(DEPLOYMENT, |_| {});
    let at = chrono::Utc::now().to_rfc3339();
    store
        .insert_workload(
            &scope(SUBJECT),
            &row("wl_undispatched", "late", 0, "op-late"),
            &at,
        )
        .expect("a stored workload");
    let app = workload_app_over(Arc::clone(&store), Arc::clone(&memory), DEPLOYMENT);
    app.supervise_workloads().await;
    assert!(
        memory
            .calls()
            .contains(&"relaunch wl_undispatched 1".to_owned())
    );
    let read = get(&app, SUBJECT, "wl_undispatched").await;
    assert_eq!(
        read.1["result"]["observed"]["state"], "running",
        "{}",
        read.1
    );
    assert_eq!(read.1["result"]["restarts"], 0);
    assert_eq!(read.1["result"]["last_exit"], Value::Null);
    assert_eq!(read.1["result"]["applied"]["run"], 1);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_relaunch_without_its_image_fact_ends_failed() {
    let (_directory, store, memory, running, _stopped) = killed_daemon().await;
    if let Some(snapshot) = memory.snapshot.lock().as_mut() {
        snapshot.facts.image_archive = None;
    }
    let app = workload_app_over(Arc::clone(&store), Arc::clone(&memory), DEPLOYMENT);
    let read = get(&app, SUBJECT, &running).await;
    assert_eq!(
        read.1["result"]["observed"]["state"], "failed",
        "{}",
        read.1
    );
    assert_eq!(read.1["result"]["last_exit"]["cause"], "start-failed");
    assert!(!memory.calls().contains(&format!("relaunch {running} 2")));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_refused_relaunch_names_its_code_in_the_failed_event() {
    let (_directory, store, memory, running, _stopped) = killed_daemon().await;
    if let Some(snapshot) = memory.snapshot.lock().as_mut() {
        snapshot.facts.image_archive = None;
    }
    let app = workload_app_over(Arc::clone(&store), Arc::clone(&memory), DEPLOYMENT);
    app.supervise_workloads().await;
    let failed = events(&store, SUBJECT)
        .into_iter()
        .find(|event| {
            event["resource"] == running.as_str() && event["transition"] == "workload.failed"
        })
        .expect("a workload.failed event");
    assert_eq!(failed["observation"]["refusal"], IMAGE_ARCHIVE_UNSERVED);
    assert_eq!(failed["observation"]["state"], "failed");
}

// ---------------------------------------------------------------------------------------------
// Restart by policy, the restart route and the lease (bundle 0.34.0)
// ---------------------------------------------------------------------------------------------

/// The story's spec, named `name`, under the restart policy `restart`.
fn spec_under(name: &str, restart: &str) -> Value {
    let mut spec = spec(name);
    spec["restart"] = json!(restart);
    spec
}

/// A deploy of `spec` that runs, and its id and its deploy's operation.
async fn deployed_as(app: &Arc<App>, spec: Value) -> (String, String) {
    let operation = operation_id();
    let answer = deploy(app, SUBJECT, &operation, spec).await;
    assert_eq!(answer.0, StatusCode::CREATED, "{}", answer.1);
    let id = answer.1["result"]["id"]
        .as_str()
        .expect("a workload id")
        .to_owned();
    (id, operation)
}

fn ledger_rows(store: &Store, subject: &str) -> u64 {
    store
        .ledger_rows(&scope(subject))
        .expect("the ledger count")
}

fn failed_end() -> WorkloadRunEnd {
    WorkloadRunEnd {
        code: Some(3),
        signal: None,
        limit: false,
    }
}

/// The driver ends run `run` of `id` with `end` and backs off; one round records it.
async fn backed_off(app: &App, memory: &WorkloadMemory, id: &str, run: u64, end: WorkloadRunEnd) {
    memory.observations.lock().insert(
        id.to_owned(),
        WorkloadObservation::Backoff {
            run,
            end,
            delay_ms: substrate_wire::WORKLOAD_BACKOFF_BASE_MS,
        },
    );
    app.supervise_workloads().await;
}

/// The driver runs run `run` of `id` after a back-off of the failed end of the run before it;
/// one round records it.
async fn restarted(app: &App, memory: &WorkloadMemory, id: &str, run: u64) {
    memory.observations.lock().insert(
        id.to_owned(),
        WorkloadObservation::Running {
            run,
            previous_end: Some(failed_end()),
            applied: substrate_wire::WorkloadApplied {
                image: substrate_wire::ImageRef { digest: digest() },
                run,
                cgroup: format!("substrate-{id}-{run}"),
                network: substrate_wire::AppliedNetwork::None,
                capability_snapshot: format!("sha256:{}", "7".repeat(64)),
                user: None,
                stop: None,
            },
        },
    );
    app.supervise_workloads().await;
}

/// Ten restarts by policy of an `on-failure` workload: each a failed end, a back-off and a run.
async fn ten_policy_restarts(app: &App, memory: &WorkloadMemory, id: &str) {
    for run in 1..=10 {
        backed_off(app, memory, id, run, failed_end()).await;
        restarted(app, memory, id, run + 1).await;
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_limit_end_under_on_failure_reads_backoff_with_cause_limit() {
    let (_directory, app, memory, store) = workload_app(DEPLOYMENT, |_| {});
    upload(&app, SUBJECT).await;
    let (id, _) = deployed_as(&app, spec_under("bounded", "on-failure")).await;
    let at_limit = WorkloadRunEnd {
        code: Some(0),
        signal: None,
        limit: true,
    };
    backed_off(&app, &memory, &id, 1, at_limit).await;
    let read = get(&app, SUBJECT, &id).await;
    assert_eq!(
        read.1["result"]["observed"]["state"], "backoff",
        "{}",
        read.1
    );
    assert_eq!(
        read.1["result"]["last_exit"]["cause"], "limit",
        "{}",
        read.1
    );
    assert_eq!(read.1["result"]["last_exit"]["code"], 0, "{}", read.1);
    assert_eq!(read.1["result"]["desired"], "running");
    assert_eq!(
        transitions_of(&store, SUBJECT, &id)
            .last()
            .map(String::as_str),
        Some("workload.backoff")
    );
}

/// A run the policy started and that ended before any round saw it running still ran: the round
/// that reads its back-off writes `workload.running` before it, so the event log holds a second
/// run after the first back-off (story § 1 item 3; the delegated case saw a run of `cat /absent`
/// end in about 0.2 s, shorter than a round).
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_run_no_round_saw_running_still_writes_workload_running() {
    let (_directory, app, memory, store) = workload_app(DEPLOYMENT, |_| {});
    upload(&app, SUBJECT).await;
    let (id, _) = deployed_as(&app, spec_under("crashing", "on-failure")).await;
    backed_off(&app, &memory, &id, 1, failed_end()).await;
    backed_off(&app, &memory, &id, 2, failed_end()).await;
    assert_eq!(
        transitions_of(&store, SUBJECT, &id),
        [
            "workload.deployed",
            "workload.running",
            "workload.backoff",
            "workload.running",
            "workload.backoff"
        ]
    );
    let read = get(&app, SUBJECT, &id).await;
    assert_eq!(read.1["result"]["restarts"], 1, "{}", read.1);
    assert_eq!(
        read.1["result"]["observed"]["state"], "backoff",
        "{}",
        read.1
    );
}

/// A round that missed both the back-off of run 1 and run 2 running, and reads run 2's back-off,
/// writes all three in order.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_round_that_missed_a_backoff_and_a_run_writes_both_before_the_next_backoff() {
    let (_directory, app, memory, store) = workload_app(DEPLOYMENT, |_| {});
    upload(&app, SUBJECT).await;
    let (id, _) = deployed_as(&app, spec_under("crashing", "on-failure")).await;
    backed_off(&app, &memory, &id, 2, failed_end()).await;
    assert_eq!(
        transitions_of(&store, SUBJECT, &id),
        [
            "workload.deployed",
            "workload.running",
            "workload.backoff",
            "workload.running",
            "workload.backoff"
        ]
    );
    let read = get(&app, SUBJECT, &id).await;
    assert_eq!(read.1["result"]["restarts"], 1, "{}", read.1);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_100th_consecutive_end_emits_workload_failed() {
    let (_directory, app, memory, store) = workload_app(DEPLOYMENT, |_| {});
    upload(&app, SUBJECT).await;
    let (id, _) = deployed_as(&app, spec_under("looping", "always")).await;
    for run in 1..100 {
        backed_off(&app, &memory, &id, run, failed_end()).await;
        restarted(&app, &memory, &id, run + 1).await;
    }
    memory.observations.lock().insert(
        id.clone(),
        WorkloadObservation::Exhausted {
            run: 100,
            end: failed_end(),
        },
    );
    app.supervise_workloads().await;
    app.supervise_workloads().await;
    let read = get(&app, SUBJECT, &id).await;
    assert_eq!(
        read.1["result"]["observed"]["state"], "failed",
        "{}",
        read.1
    );
    assert_eq!(read.1["result"]["restarts"], 99, "{}", read.1);
    assert_eq!(read.1["result"]["last_exit"]["cause"], "exit", "{}", read.1);
    let failed = events(&store, SUBJECT)
        .into_iter()
        .filter(|event| {
            event["resource"] == id.as_str() && event["transition"] == "workload.failed"
        })
        .collect::<Vec<_>>();
    assert_eq!(failed.len(), 1, "{failed:#?}");
    assert_eq!(failed[0]["observation"]["refusal"], Value::Null);
    assert_eq!(failed[0]["observation"]["restarts"], 99);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_crash_loop_writes_no_ledger_row() {
    let (_directory, app, memory, store) = workload_app(DEPLOYMENT, |_| {});
    upload(&app, SUBJECT).await;
    let (id, _) = deployed_as(&app, spec_under("crashing", "on-failure")).await;
    let after_deploy = ledger_rows(&store, SUBJECT);
    ten_policy_restarts(&app, &memory, &id).await;
    assert_eq!(ledger_rows(&store, SUBJECT), after_deploy);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn restarts_counts_each_policy_restart() {
    let (_directory, app, memory, _store) = workload_app(DEPLOYMENT, |_| {});
    upload(&app, SUBJECT).await;
    let (id, _) = deployed_as(&app, spec_under("crashing", "on-failure")).await;
    ten_policy_restarts(&app, &memory, &id).await;
    let read = get(&app, SUBJECT, &id).await;
    assert_eq!(read.1["result"]["restarts"], 10, "{}", read.1);
    assert_eq!(read.1["result"]["observed"]["state"], "running");
    assert_eq!(read.1["result"]["applied"]["run"], 11);
}

/// A round that misses the back-off still records it before the run that followed.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_run_seen_without_its_backoff_records_both() {
    let (_directory, app, memory, store) = workload_app(DEPLOYMENT, |_| {});
    upload(&app, SUBJECT).await;
    let (id, _) = deployed_as(&app, spec_under("quick", "always")).await;
    restarted(&app, &memory, &id, 2).await;
    let read = get(&app, SUBJECT, &id).await;
    assert_eq!(read.1["result"]["restarts"], 1, "{}", read.1);
    assert_eq!(read.1["result"]["last_exit"]["code"], 3, "{}", read.1);
    let transitions = transitions_of(&store, SUBJECT, &id);
    assert_eq!(
        transitions[transitions.len() - 2..],
        ["workload.backoff", "workload.running"]
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_policy_restart_event_names_the_deploy_as_its_cause() {
    let (_directory, app, memory, store) = workload_app(DEPLOYMENT, |_| {});
    upload(&app, SUBJECT).await;
    let (id, deployed_by) = deployed_as(&app, spec_under("crashing", "on-failure")).await;
    backed_off(&app, &memory, &id, 1, failed_end()).await;
    restarted(&app, &memory, &id, 2).await;
    let of_it = events(&store, SUBJECT)
        .into_iter()
        .filter(|event| event["resource"] == id.as_str())
        .collect::<Vec<_>>();
    let policy = of_it
        .iter()
        .skip_while(|event| event["transition"] != "workload.backoff")
        .collect::<Vec<_>>();
    assert_eq!(
        policy
            .iter()
            .map(|event| event["transition"].clone())
            .collect::<Vec<_>>(),
        [json!("workload.backoff"), json!("workload.running")]
    );
    for event in policy {
        assert_eq!(
            event["cause"],
            json!({"kind": "operation", "operation": deployed_by}),
            "{event}"
        );
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_restart_writes_one_ledger_row() {
    let (_directory, app, memory, store) = workload_app(DEPLOYMENT, |_| {});
    upload(&app, SUBJECT).await;
    let (id, _) = deployed_as(&app, spec("served")).await;
    let before = ledger_rows(&store, SUBJECT);
    let restarted = act(&app, SUBJECT, &id, "restart").await;
    assert_eq!(restarted.0, StatusCode::OK, "{}", restarted.1);
    assert_eq!(restarted.1["result"]["observed"]["state"], "running");
    assert_eq!(restarted.1["result"]["desired"], "running");
    assert_eq!(restarted.1["result"]["restarts"], 1);
    assert_eq!(restarted.1["result"]["applied"]["run"], 2);
    assert_eq!(ledger_rows(&store, SUBJECT), before + 1);
    let calls = memory.calls();
    assert_eq!(
        calls[calls.len() - 2..],
        [format!("stop {id}"), format!("start {id} 2")]
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_restart_whose_stop_fails_does_not_start() {
    let (_directory, app, memory, _store) = workload_app(DEPLOYMENT, |_| {});
    upload(&app, SUBJECT).await;
    let (id, _) = deployed_as(&app, spec("stubborn")).await;
    memory.failing_stop.store(true, Ordering::SeqCst);
    let operation = operation_id();
    let answer = mutate(
        &app,
        SUBJECT,
        "POST",
        &format!("/v1/workloads/{id}/restart"),
        &operation,
        json!({}),
    )
    .await;
    assert!(!answer.0.is_success(), "{}", answer.1);
    let calls = memory.calls();
    assert_eq!(calls.last(), Some(&format!("stop {id}")), "{calls:?}");
    assert!(!calls.contains(&format!("start {id} 2")), "{calls:?}");
    let read = get(&app, SUBJECT, &id).await;
    assert_eq!(read.1["result"]["restarts"], 0, "{}", read.1);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_restart_of_an_absent_workload_is_not_found() {
    let (_directory, app, memory, _store) = workload_app(DEPLOYMENT, |_| {});
    let operation = operation_id();
    let answer = act_as(&app, SUBJECT, "wl_absent", "restart", &operation).await;
    assert_workload_refusal(&answer, WORKLOAD_NOT_FOUND, "workload");
    assert_eq!(recorded(&app, SUBJECT, &operation), OperationState::Refused);
    upload(&app, SUBJECT).await;
    let id = deployed(&app, "mine").await;
    let answer = act_as(&app, OTHER, &id, "restart", &operation_id()).await;
    assert_workload_refusal(&answer, WORKLOAD_NOT_FOUND, "workload");
    assert!(!memory.calls().contains(&format!("stop {id}")));
}

async fn act_as(
    app: &Arc<App>,
    subject: &str,
    id: &str,
    action: &str,
    operation: &str,
) -> (StatusCode, Value) {
    mutate(
        app,
        subject,
        "POST",
        &format!("/v1/workloads/{id}/{action}"),
        operation,
        json!({}),
    )
    .await
}

async fn renew(
    app: &Arc<App>,
    subject: &str,
    id: &str,
    operation: &str,
    ttl_ms: u64,
) -> (StatusCode, Value) {
    mutate(
        app,
        subject,
        "POST",
        &format!("/v1/workloads/{id}/lease/renew"),
        operation,
        json!({"ttl_ms": ttl_ms}),
    )
    .await
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_renewal_of_an_absent_workload_is_not_found() {
    let (_directory, app, _memory, _store) = workload_app(DEPLOYMENT, |_| {});
    let operation = operation_id();
    let answer = renew(&app, SUBJECT, "wl_absent", &operation, 1_000).await;
    assert_workload_refusal(&answer, WORKLOAD_NOT_FOUND, "workload");
    assert_eq!(recorded(&app, SUBJECT, &operation), OperationState::Refused);
    upload(&app, SUBJECT).await;
    let mut leased = spec("mine");
    leased["lease_ttl"] = json!(60_000);
    let (id, _) = deployed_as(&app, leased).await;
    let answer = renew(&app, OTHER, &id, &operation_id(), 1_000).await;
    assert_workload_refusal(&answer, WORKLOAD_NOT_FOUND, "workload");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_renewal_moves_the_expiry_and_an_expired_lease_is_not_renewed() {
    let (_directory, app, _memory, _store, clock) = workload_app_ahead(DEPLOYMENT);
    upload(&app, SUBJECT).await;
    let mut leased = spec("leased");
    leased["lease_ttl"] = json!(2_000);
    let (id, _) = deployed_as(&app, leased).await;
    let deployed_until = get(&app, SUBJECT, &id).await.1["result"]["lease_expires_at"].clone();
    assert!(deployed_until.is_string(), "{deployed_until}");
    *clock.ahead.lock() = chrono::Duration::milliseconds(1_000);
    let renewed = renew(&app, SUBJECT, &id, &operation_id(), 2_000).await;
    assert_eq!(renewed.0, StatusCode::OK, "{}", renewed.1);
    assert!(
        renewed.1["result"]["lease_expires_at"].as_str() > deployed_until.as_str(),
        "{}",
        renewed.1
    );
    *clock.ahead.lock() = chrono::Duration::milliseconds(2_500);
    app.supervise_workloads().await;
    assert_eq!(
        get(&app, SUBJECT, &id).await.1["result"]["observed"]["state"],
        "running"
    );
    *clock.ahead.lock() = chrono::Duration::milliseconds(3_100);
    app.supervise_workloads().await;
    app.workload_expiries.settled().await;
    let read = get(&app, SUBJECT, &id).await;
    assert_eq!(
        read.1["result"]["observed"]["state"], "stopped",
        "{}",
        read.1
    );
    let late = renew(&app, SUBJECT, &id, &operation_id(), 2_000).await;
    assert_eq!(
        late.1["error"]["code"],
        substrate_wire::LEASE_EXPIRED,
        "{}",
        late.1
    );
    assert_eq!(late.0, StatusCode::CONFLICT);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_lease_expiry_is_an_operation_of_the_daemon() {
    let (_directory, app, memory, store, clock) = workload_app_ahead(DEPLOYMENT);
    upload(&app, SUBJECT).await;
    let mut leased = spec("leased");
    leased["lease_ttl"] = json!(1_000);
    let (id, deployed_by) = deployed_as(&app, leased).await;
    let rows_before = ledger_rows(&store, SUBJECT);
    // At the driver's stop, the expiry is already a row of the ledger under the daemon's actor.
    let seen = Arc::new(parking_lot::Mutex::new(None));
    let (hook_store, hook_seen) = (Arc::clone(&store), Arc::clone(&seen));
    *memory.on_stop.lock() = Some(Arc::new(move |_: &str| {
        *hook_seen.lock() = Some(hook_store.ledger_rows(&scope(SUBJECT)).expect("count"));
    }));
    *clock.ahead.lock() = chrono::Duration::milliseconds(1_001);
    app.supervise_workloads().await;
    app.workload_expiries.settled().await;
    assert_eq!(
        *seen.lock(),
        Some(rows_before + 1),
        "the row before the stop"
    );
    assert_eq!(ledger_rows(&store, SUBJECT), rows_before + 1);
    let read = get(&app, SUBJECT, &id).await;
    assert_eq!(
        read.1["result"]["observed"]["state"], "stopped",
        "{}",
        read.1
    );
    assert_eq!(read.1["result"]["desired"], "stopped");
    assert_eq!(read.1["result"]["last_exit"]["cause"], "lease-expired");
    let of_it = events(&store, SUBJECT)
        .into_iter()
        .filter(|event| event["resource"] == id.as_str())
        .collect::<Vec<_>>();
    let expired = of_it
        .iter()
        .find(|event| event["transition"] == "workload.lease-expired")
        .unwrap_or_else(|| panic!("no workload.lease-expired: {of_it:#?}"));
    let operation = expired["cause"]["operation"]
        .as_str()
        .expect("an operation cause")
        .to_owned();
    assert_ne!(operation, deployed_by);
    let row = app
        .store
        .operation(&scope(SUBJECT), &operation)
        .expect("row lookup")
        .expect("the expiry's row");
    assert_eq!(row.actor, crate::app::workloads::WORKLOAD_SUPERVISOR_ACTOR);
    assert_eq!(row.state, OperationState::Terminal);
    assert_eq!(row.operation_kind, "workloads.stop");
    assert!(memory.calls().contains(&format!("stop {id}")));
    // The record stays (W8), and a second round stops nothing again.
    app.supervise_workloads().await;
    assert_eq!(ledger_rows(&store, SUBJECT), rows_before + 1);
}

/// Story `workload-spec-names-its-user-and-stop` § 2 item 8: the driver's stop of a lease expiry
/// carries the signal and the grace the spec names, as every other stop of the workload does.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_lease_expiry_stops_by_the_spec() {
    let (_directory, app, memory, _store, clock) = workload_app_ahead(DEPLOYMENT);
    upload(&app, SUBJECT).await;
    let mut leased = spec("leased");
    leased["lease_ttl"] = json!(1_000);
    leased["stop"] = json!({ "signal": "SIGINT", "grace_ms": 2_000 });
    let (id, _) = deployed_as(&app, leased).await;
    assert!(memory.stops().is_empty(), "{:?}", memory.stops());
    *clock.ahead.lock() = chrono::Duration::milliseconds(1_001);
    app.supervise_workloads().await;
    app.workload_expiries.settled().await;
    let read = get(&app, SUBJECT, &id).await;
    assert_eq!(
        read.1["result"]["last_exit"]["cause"], "lease-expired",
        "{}",
        read.1
    );
    assert_eq!(
        memory.stops(),
        [(
            id,
            substrate_wire::WorkloadStop {
                signal: substrate_wire::WorkloadStopSignal::Int,
                grace_ms: 2_000,
            }
        )]
    );
}

mod adversary;
mod adversary_user_stop;
