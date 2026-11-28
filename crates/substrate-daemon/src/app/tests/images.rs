//! The image routes (ADR 0055 decisions 1, 2, 3 and 6) and the refusals of a start that names an
//! image (decisions 7 and 8), against a driver that receives images into memory (`image_app`) or
//! states a snapshot without the fact (`snapshot_app`). Each refusal is compared with the wire
//! crate's row, never with a literal of this file.

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use axum::Extension;
use axum::body::{Body, to_bytes};
use axum::http::{Request, StatusCode};
use base64::Engine as _;
use serde_json::{Value, json};
use sha2::Digest as _;
use substrate_store::Scope;
use substrate_wire::{
    CapabilitySnapshot, CgroupLimitFacts, IMAGE_ARCHIVE_LIMIT, IMAGE_ARCHIVE_UNSERVED,
    IMAGE_CHUNK_OUT_OF_ORDER, IMAGE_DIGEST_INVALID, IMAGE_DIGEST_MISMATCH, IMAGE_ENV_PWD_UNSERVED,
    IMAGE_EXEC_LISTS_UNSERVED, IMAGE_IN_USE, IMAGE_LIMIT, IMAGE_NOT_FOUND, IMAGE_SIZE_MISMATCH,
    MAX_RECEIVING_IMAGES_PER_SUBJECT, NamespaceFacts, OperationState, image_refusal,
};
use tower::ServiceExt as _;

use super::snapshot_driver::{image_app, snapshot_app};
use crate::app::{App, Identity, router};

const DEPLOYMENT: &str = "dep_images";
const SUBJECT: &str = "local:1000";
const OTHER: &str = "local:1001";

fn digest_of(bytes: &[u8]) -> String {
    format!("sha256:{}", hex::encode(sha2::Sha256::digest(bytes)))
}

fn operation_id() -> String {
    static NEXT: AtomicUsize = AtomicUsize::new(0);
    format!(
        "op-images-route-{:04}",
        NEXT.fetch_add(1, Ordering::Relaxed)
    )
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
        actor: "images-test".to_owned(),
        principal: None,
    };
    let response = router(Arc::clone(app))
        .layer(Extension(identity))
        .oneshot(request)
        .await
        .expect("router response");
    let status = response.status();
    let body = to_bytes(response.into_body(), 2_097_152)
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

async fn create(app: &Arc<App>, subject: &str, digest: &str, size: u64) -> (StatusCode, Value) {
    mutate(
        app,
        subject,
        "POST",
        "/v1/images",
        &operation_id(),
        json!({"digest": digest, "size_bytes": size}),
    )
    .await
}

async fn chunk(
    app: &Arc<App>,
    operation: &str,
    digest: &str,
    offset: u64,
    bytes: &[u8],
) -> (StatusCode, Value) {
    mutate(
        app,
        SUBJECT,
        "POST",
        &format!("/v1/images/{digest}/chunks"),
        operation,
        json!({
            "offset": offset,
            "content": base64::engine::general_purpose::STANDARD.encode(bytes)
        }),
    )
    .await
}

async fn complete(app: &Arc<App>, digest: &str) -> (StatusCode, Value) {
    mutate(
        app,
        SUBJECT,
        "POST",
        &format!("/v1/images/{digest}/complete"),
        &operation_id(),
        json!({}),
    )
    .await
}

async fn delete(app: &Arc<App>, operation: &str, digest: &str) -> (StatusCode, Value) {
    mutate(
        app,
        SUBJECT,
        "DELETE",
        &format!("/v1/images/{digest}"),
        operation,
        json!({}),
    )
    .await
}

fn recorded(app: &App, subject: &str, operation: &str) -> OperationState {
    app.store
        .operation(
            &Scope {
                deployment: DEPLOYMENT.to_owned(),
                subject: subject.to_owned(),
            },
            operation,
        )
        .expect("row lookup")
        .expect("a recorded row")
        .state
}

/// The answer is the wire crate's row of `code` at `address`.
fn assert_refusal(answer: &(StatusCode, Value), code: &str, address: &str, context: &str) {
    let (status, body) = answer;
    let row = image_refusal(code).expect("a row of the wire crate's table");
    assert_eq!(body["error"]["code"], code, "{context}: {body}");
    assert_eq!(status.as_u16(), row.status, "{context}: {body}");
    assert_eq!(body["error"]["address"], address, "{context}: {body}");
    if let Some(message) = row.message {
        assert_eq!(body["error"]["message"], message, "{context}: {body}");
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_archive_received_in_order_becomes_an_available_record_of_its_digest() {
    let (_directory, app, memory) = image_app(DEPLOYMENT, |_| {});
    let bytes = b"a root filesystem archive of some bytes".to_vec();
    let digest = digest_of(&bytes);
    let size = bytes.len() as u64;
    let created = create(&app, SUBJECT, &digest, size).await;
    assert_eq!(created.0, StatusCode::CREATED, "{}", created.1);
    assert_eq!(created.1["result"]["state"], "receiving");
    assert_eq!(created.1["result"]["received_bytes"], 0);
    let (first, second) = bytes.split_at(10);
    let first_op = operation_id();
    let appended = chunk(&app, &first_op, &digest, 0, first).await;
    assert_eq!(appended.0, StatusCode::OK, "{}", appended.1);
    assert_eq!(appended.1["result"]["received_bytes"], 10);
    // A retried chunk replays by its operation id and appends nothing.
    let replayed = chunk(&app, &first_op, &digest, 0, first).await;
    assert_eq!(replayed.0, appended.0);
    assert_eq!(replayed.1["result"], appended.1["result"]);
    let out_of_order_op = operation_id();
    let out_of_order = chunk(&app, &out_of_order_op, &digest, 0, second).await;
    assert_refusal(
        &out_of_order,
        IMAGE_CHUNK_OUT_OF_ORDER,
        "offset",
        "offset 0 again",
    );
    assert_eq!(
        recorded(&app, SUBJECT, &out_of_order_op),
        OperationState::Refused
    );
    let appended = chunk(&app, &operation_id(), &digest, 10, second).await;
    assert_eq!(appended.1["result"]["received_bytes"], size);
    let completed = complete(&app, &digest).await;
    assert_eq!(completed.0, StatusCode::OK, "{}", completed.1);
    assert_eq!(completed.1["result"]["state"], "available");
    assert_eq!(completed.1["result"]["digest"], digest);
    assert_eq!(completed.1["result"]["entries"], 2);
    assert!(memory.trees.lock().contains(&digest));
    let read = call(&app, SUBJECT, "GET", &format!("/v1/images/{digest}"), None).await;
    assert_eq!(read.1["result"], completed.1["result"]);
    let listed = call(&app, SUBJECT, "GET", "/v1/images", None).await;
    assert_eq!(listed.1["result"]["items"], json!([completed.1["result"]]));
    // A record is the subject's: another subject reads the same refusal as for none.
    let other = call(&app, OTHER, "GET", &format!("/v1/images/{digest}"), None).await;
    assert_refusal(&other, IMAGE_NOT_FOUND, "digest", "another subject");
    let other_list = call(&app, OTHER, "GET", "/v1/images", None).await;
    assert_eq!(other_list.1["result"]["items"], json!([]));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn bytes_of_another_digest_are_refused_naming_the_observed_digest_and_leave_nothing() {
    let (_directory, app, memory) = image_app(DEPLOYMENT, |_| {});
    let bytes = b"the archive the create did not name".to_vec();
    let named = format!("sha256:{}", "0".repeat(64));
    create(&app, SUBJECT, &named, bytes.len() as u64).await;
    chunk(&app, &operation_id(), &named, 0, &bytes).await;
    let answer = complete(&app, &named).await;
    assert_refusal(&answer, IMAGE_DIGEST_MISMATCH, "digest", "mismatch");
    let message = answer.1["error"]["message"].as_str().expect("message");
    assert!(message.contains(&digest_of(&bytes)), "{message}");
    let read = call(&app, SUBJECT, "GET", &format!("/v1/images/{named}"), None).await;
    assert_refusal(&read, IMAGE_NOT_FOUND, "digest", "after the mismatch");
    assert!(memory.trees.lock().is_empty());
    assert!(memory.uploads.lock().is_empty());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_held_image_is_in_use_and_is_deleted_once_released() {
    let (_directory, app, memory) = image_app(DEPLOYMENT, |_| {});
    let bytes = b"held".to_vec();
    let digest = digest_of(&bytes);
    create(&app, SUBJECT, &digest, bytes.len() as u64).await;
    chunk(&app, &operation_id(), &digest, 0, &bytes).await;
    complete(&app, &digest).await;
    // A run of the subject was started on the image and holds its tree.
    app.image_trees.begin_run(SUBJECT, &digest, "exec_held");
    memory.running.lock().insert("exec_held".to_owned());
    memory.held.lock().insert(digest.clone());
    let held_op = operation_id();
    let held = delete(&app, &held_op, &digest).await;
    assert_refusal(&held, IMAGE_IN_USE, "image", "held");
    assert_eq!(recorded(&app, SUBJECT, &held_op), OperationState::Terminal);
    let read = call(&app, SUBJECT, "GET", &format!("/v1/images/{digest}"), None).await;
    assert_eq!(read.0, StatusCode::OK, "the record stays: {}", read.1);
    memory.running.lock().clear();
    memory.held.lock().clear();
    let deleted = delete(&app, &operation_id(), &digest).await;
    assert_eq!(deleted.0, StatusCode::OK, "{}", deleted.1);
    assert_eq!(deleted.1["result"]["absent"], true);
    assert!(!memory.trees.lock().contains(&digest));
    let read = call(&app, SUBJECT, "GET", &format!("/v1/images/{digest}"), None).await;
    assert_refusal(&read, IMAGE_NOT_FOUND, "digest", "after the delete");
    let again = delete(&app, &operation_id(), &digest).await;
    assert_refusal(&again, IMAGE_NOT_FOUND, "digest", "a second delete");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_create_is_refused_by_name_before_any_byte() {
    let (_directory, app, _memory) = image_app(DEPLOYMENT, |_| {});
    let digest = format!("sha256:{}", "a".repeat(64));
    let invalid = create(&app, SUBJECT, "sha256:ABC", 4).await;
    assert_refusal(&invalid, IMAGE_DIGEST_INVALID, "digest", "digest form");
    let zero = create(&app, SUBJECT, &digest, 0).await;
    assert_eq!(
        zero.1["error"]["code"], "request.schema-invalid",
        "{}",
        zero.1
    );
    assert_eq!(zero.1["error"]["address"], "size_bytes");
    let over = create(
        &app,
        SUBJECT,
        &digest,
        substrate_wire::MAX_IMAGE_ARCHIVE_BYTES + 1,
    )
    .await;
    assert_refusal(
        &over,
        IMAGE_ARCHIVE_LIMIT,
        "size_bytes",
        "over the archive bound",
    );
    for index in 0..MAX_RECEIVING_IMAGES_PER_SUBJECT {
        let answer = create(&app, SUBJECT, &format!("sha256:{index:064x}"), 4).await;
        assert_eq!(answer.0, StatusCode::CREATED, "{}", answer.1);
    }
    let beyond = create(&app, SUBJECT, &digest, 4).await;
    assert_refusal(&beyond, IMAGE_LIMIT, "digest", "a fifth receiving image");
    // The bound is the subject's.
    let other = create(&app, OTHER, &digest, 4).await;
    assert_eq!(other.0, StatusCode::CREATED, "{}", other.1);
    // A create of a digest the subject receives answers that record; another size is refused.
    let same = create(&app, SUBJECT, &format!("sha256:{:064x}", 0), 4).await;
    assert_eq!(same.0, StatusCode::CREATED, "{}", same.1);
    let resized = create(&app, SUBJECT, &format!("sha256:{:064x}", 0), 5).await;
    assert_refusal(&resized, IMAGE_SIZE_MISMATCH, "size_bytes", "another size");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_short_archive_is_a_size_mismatch_and_its_upload_continues() {
    let (_directory, app, _memory) = image_app(DEPLOYMENT, |_| {});
    let bytes = b"twelve bytes".to_vec();
    let digest = digest_of(&bytes);
    create(&app, SUBJECT, &digest, bytes.len() as u64).await;
    chunk(&app, &operation_id(), &digest, 0, &bytes[..5]).await;
    let short = complete(&app, &digest).await;
    assert_refusal(&short, IMAGE_SIZE_MISMATCH, "size_bytes", "short");
    let past = chunk(&app, &operation_id(), &digest, 5, b"far too many bytes").await;
    assert_refusal(&past, IMAGE_SIZE_MISMATCH, "content", "past the size");
    chunk(&app, &operation_id(), &digest, 5, &bytes[5..]).await;
    let completed = complete(&app, &digest).await;
    assert_eq!(
        completed.1["result"]["state"], "available",
        "{}",
        completed.1
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn without_the_fact_a_create_is_unserved_and_recorded_as_refused() {
    let (_directory, app) = snapshot_app(DEPLOYMENT, |_| {});
    let operation = operation_id();
    let answer = mutate(
        &app,
        SUBJECT,
        "POST",
        "/v1/images",
        &operation,
        json!({"digest": format!("sha256:{}", "b".repeat(64)), "size_bytes": 4}),
    )
    .await;
    assert_refusal(&answer, IMAGE_ARCHIVE_UNSERVED, "digest", "no fact");
    assert_eq!(recorded(&app, SUBJECT, &operation), OperationState::Refused);
    // The lexical rule is checked before the fact.
    let invalid = create(&app, SUBJECT, "sha256:", 4).await;
    assert_refusal(
        &invalid,
        IMAGE_DIGEST_INVALID,
        "digest",
        "no fact, bad digest",
    );
}

/// A snapshot that admits an exec start.
fn serving(snapshot: &mut CapabilitySnapshot) {
    let facts = &mut snapshot.facts;
    facts.exec_namespaces = Some(NamespaceFacts {
        user: true,
        mount: true,
        pid: true,
        ipc: true,
        uts: true,
        network: true,
    });
    facts.exec_cgroup_limits = Some(CgroupLimitFacts {
        processes: true,
        memory: true,
        cpu: true,
    });
    facts.exec_cgroup_kill = Some(true);
    facts.exec_no_egress = Some(true);
    facts.leases_explicit = Some(true);
    facts.exec_output_limit_bytes = Some(1_048_576);
}

fn exec_input(app: &App, image: &str, sandbox: &Value, set: &Value) -> Value {
    let mut confinement = json!({
        "require": true,
        "profile": "workspace",
        "network": "none",
        "capability_snapshot": app.driver.machine().snapshot
    });
    for (member, value) in sandbox.as_object().expect("an object") {
        confinement[member] = value.clone();
    }
    json!({
        "workspace": "ws_images",
        "argv": ["/usr/bin/true"],
        "env": {"allow": [], "set": set},
        "limits": {
            "timeout_ms": 10_000,
            "output_bytes": 1_048_576,
            "processes": 8,
            "memory_bytes": 67_108_864,
            "cpu_millis": 1_000
        },
        "sandbox": confinement,
        "wait": false,
        "lease_ttl_ms": 60_000,
        "image": {"digest": image}
    })
}

/// One start of [`a_start_naming_an_image_is_refused_in_the_drivers_order_before_dispatch`]: the app,
/// the digest, the sandbox and `env.set` members, the code and its address.
type StartCase<'a> = (&'a Arc<App>, &'a str, Value, Value, &'a str, &'a str);

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_start_naming_an_image_is_refused_in_the_drivers_order_before_dispatch() {
    let valid = format!("sha256:{}", "c".repeat(64));
    let (_directory, unserved) = snapshot_app(DEPLOYMENT, serving);
    let (_images, served, memory) = image_app(DEPLOYMENT, serving);
    let lists = json!({"exec_subpaths": ["/usr/bin"]});
    let pwd = json!({"PWD": "/workspace"});
    let cases: [StartCase<'_>; 5] = [
        (
            &unserved,
            "sha256:",
            json!({}),
            json!({}),
            IMAGE_DIGEST_INVALID,
            "image",
        ),
        (
            &unserved,
            &valid,
            json!({}),
            json!({}),
            IMAGE_ARCHIVE_UNSERVED,
            "image",
        ),
        (
            &served,
            &valid,
            lists.clone(),
            pwd.clone(),
            IMAGE_EXEC_LISTS_UNSERVED,
            "image",
        ),
        (
            &served,
            &valid,
            json!({}),
            pwd,
            IMAGE_ENV_PWD_UNSERVED,
            "env.set",
        ),
        (
            &unserved,
            "sha256:",
            lists,
            json!({}),
            IMAGE_DIGEST_INVALID,
            "image",
        ),
    ];
    for (app, image, sandbox, set, code, address) in cases {
        let operation = operation_id();
        let input = exec_input(app, image, &sandbox, &set);
        let answer = mutate(app, SUBJECT, "POST", "/v1/execs", &operation, input).await;
        assert_refusal(&answer, code, address, &format!("{image} {sandbox} {set}"));
        assert_eq!(recorded(app, SUBJECT, &operation), OperationState::Refused);
    }
    assert!(memory.dispatched.lock().is_empty());
}
