//! Security review cases of the image routes (ADR 0055 decisions 1, 2, 3, 6 and 7; design 04
//! § 9), against the in-memory image driver of `snapshot_driver`. Each case states one rule;
//! every case runs.
//!
//! The rules:
//!
//! - a record is its subject's: another subject's chunk, complete, delete and start answer the
//!   same `image.not-found` as for a digest nobody holds, and change nothing;
//! - a retried create, complete or delete with the same operation id answers the same and does
//!   not reach the driver again;
//! - no ledger row of an image operation carries archive bytes;
//! - a start runs only on an `available` record of its own subject;
//! - without the fact, a chunk and a complete are refused by name and recorded refused;
//! - the answer one subject gets does not depend on another subject's records or runs
//!   (design 04 § 9: a cross-subject resource is an indistinguishable not-found);
//! - a tree no available record names is removed, so `MAX_IMAGES` bounds the trees on disk.

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use axum::Extension;
use axum::body::{Body, to_bytes};
use axum::http::{Request, StatusCode};
use base64::Engine as _;
use serde_json::{Value, json};
use sha2::Digest as _;
use substrate_store::{NewOperation, Scope};
use substrate_wire::{
    CapabilitySnapshot, CgroupLimitFacts, IMAGE_ARCHIVE_UNSERVED, IMAGE_IN_USE, IMAGE_NOT_FOUND,
    IMAGE_STORE_FULL, MAX_IMAGE_RECORDS_PER_SUBJECT, MAX_IMAGES, NamespaceFacts, OperationState,
    RootName, Workspace, WorkspaceKind, WorkspaceOrigin, WorkspaceState,
};
use tower::ServiceExt as _;

use super::snapshot_driver::{ImageMemory, image_app, snapshot_app};
use crate::app::{App, Identity, router};

const DEPLOYMENT: &str = "dep_images_review";
const OWNER: &str = "local:2000";
const OTHER: &str = "local:2001";
const WORKSPACE: &str = "ws_images";

fn digest_of(bytes: &[u8]) -> String {
    format!("sha256:{}", hex::encode(sha2::Sha256::digest(bytes)))
}

fn operation_id() -> String {
    static NEXT: AtomicUsize = AtomicUsize::new(0);
    format!(
        "op-images-review-{:05}",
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
        actor: "images-review".to_owned(),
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

async fn create_as(
    app: &Arc<App>,
    subject: &str,
    operation: &str,
    digest: &str,
    size: u64,
) -> (StatusCode, Value) {
    mutate(
        app,
        subject,
        "POST",
        "/v1/images",
        operation,
        json!({"digest": digest, "size_bytes": size}),
    )
    .await
}

async fn chunk_as(
    app: &Arc<App>,
    subject: &str,
    operation: &str,
    digest: &str,
    offset: u64,
    bytes: &[u8],
) -> (StatusCode, Value) {
    mutate(
        app,
        subject,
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

async fn complete_as(
    app: &Arc<App>,
    subject: &str,
    operation: &str,
    digest: &str,
) -> (StatusCode, Value) {
    mutate(
        app,
        subject,
        "POST",
        &format!("/v1/images/{digest}/complete"),
        operation,
        json!({}),
    )
    .await
}

async fn delete_as(
    app: &Arc<App>,
    subject: &str,
    operation: &str,
    digest: &str,
) -> (StatusCode, Value) {
    mutate(
        app,
        subject,
        "DELETE",
        &format!("/v1/images/{digest}"),
        operation,
        json!({}),
    )
    .await
}

/// Creates, uploads in one chunk and completes `bytes` as `subject`; the record is `available`.
async fn publish(app: &Arc<App>, subject: &str, bytes: &[u8]) -> String {
    let digest = digest_of(bytes);
    let created = create_as(app, subject, &operation_id(), &digest, bytes.len() as u64).await;
    assert_eq!(created.0, StatusCode::CREATED, "create: {}", created.1);
    let chunked = chunk_as(app, subject, &operation_id(), &digest, 0, bytes).await;
    assert_eq!(chunked.0, StatusCode::OK, "chunk: {}", chunked.1);
    let completed = complete_as(app, subject, &operation_id(), &digest).await;
    assert_eq!(completed.0, StatusCode::OK, "complete: {}", completed.1);
    assert_eq!(completed.1["result"]["state"], "available");
    digest
}

fn scope(subject: &str) -> Scope {
    Scope {
        deployment: DEPLOYMENT.to_owned(),
        subject: subject.to_owned(),
    }
}

fn recorded(app: &App, subject: &str, operation: &str) -> OperationState {
    app.store
        .operation(&scope(subject), operation)
        .expect("row lookup")
        .expect("a recorded row")
        .state
}

/// The error of an answer without its per-request members, for comparing two answers.
fn error_shape(answer: &(StatusCode, Value)) -> (u16, Value, Value, Value, Value) {
    let error = &answer.1["error"];
    (
        answer.0.as_u16(),
        error["code"].clone(),
        error["class"].clone(),
        error["message"].clone(),
        error["address"].clone(),
    )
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

/// A ready workspace of `subject`, written to the store as a completed create.
fn seed_workspace(app: &App, subject: &str) {
    let operation = NewOperation {
        scope: scope(subject),
        operation: format!("op-images-review-ws-{}", subject.replace(':', "-")),
        operation_kind: "workspace.create".to_owned(),
        request_hash: "c".repeat(64),
        accepted_at: app.authority.now().to_rfc3339(),
        capability_snapshot: Some(app.driver.machine().snapshot),
        actor: "images-review".to_owned(),
        principal: None,
        grant_ref: None,
        platform_principal: None,
        resource: Some(WORKSPACE.to_owned()),
    };
    app.store.reserve(&operation).expect("reserve workspace");
    let workspace = Workspace {
        id: WORKSPACE.to_owned(),
        kind: WorkspaceKind::Workspace,
        labels: std::collections::BTreeMap::new(),
        observed_at: app.authority.now(),
        state: WorkspaceState::Ready,
        origin: WorkspaceOrigin::Created,
        root_name: RootName::from(WORKSPACE),
        storage: None,
        lease: None,
    };
    app.store
        .complete_workspace(
            &operation.scope,
            &operation.operation,
            &app.authority.now().to_rfc3339(),
            201,
            WORKSPACE,
            &workspace,
        )
        .expect("complete workspace");
}

fn exec_input(app: &App, image: &str) -> Value {
    json!({
        "workspace": WORKSPACE,
        "argv": ["/usr/bin/true"],
        "env": {"allow": [], "set": {}},
        "limits": {
            "timeout_ms": 10_000,
            "output_bytes": 1_048_576,
            "processes": 8,
            "memory_bytes": 67_108_864,
            "cpu_millis": 1_000
        },
        "sandbox": {
            "require": true,
            "profile": "workspace",
            "network": "none",
            "capability_snapshot": app.driver.machine().snapshot
        },
        "wait": false,
        "image": {"digest": image}
    })
}

/// Invariant 1: another subject's chunk, complete and delete of a record answer exactly what a
/// digest nobody holds answers, and leave the owner's record as it was.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn another_subjects_mutations_answer_as_for_no_record_and_change_nothing() {
    let (_directory, app, memory) = image_app(DEPLOYMENT, |_| {});
    let bytes = b"the owner's archive, received in two chunks".to_vec();
    let digest = digest_of(&bytes);
    let nobody = format!("sha256:{}", "e".repeat(64));
    create_as(&app, OWNER, &operation_id(), &digest, bytes.len() as u64).await;
    chunk_as(&app, OWNER, &operation_id(), &digest, 0, &bytes[..8]).await;
    let before = call(&app, OWNER, "GET", &format!("/v1/images/{digest}"), None).await;
    assert_eq!(before.1["result"]["received_bytes"], 8, "{}", before.1);

    for (label, held, absent) in [
        (
            "chunk",
            chunk_as(&app, OTHER, &operation_id(), &digest, 8, &bytes[8..]).await,
            chunk_as(&app, OTHER, &operation_id(), &nobody, 8, &bytes[8..]).await,
        ),
        (
            "complete",
            complete_as(&app, OTHER, &operation_id(), &digest).await,
            complete_as(&app, OTHER, &operation_id(), &nobody).await,
        ),
        (
            "delete",
            delete_as(&app, OTHER, &operation_id(), &digest).await,
            delete_as(&app, OTHER, &operation_id(), &nobody).await,
        ),
        (
            "get",
            call(&app, OTHER, "GET", &format!("/v1/images/{digest}"), None).await,
            call(&app, OTHER, "GET", &format!("/v1/images/{nobody}"), None).await,
        ),
    ] {
        assert_eq!(
            held.1["error"]["code"], IMAGE_NOT_FOUND,
            "{label}: {}",
            held.1
        );
        assert_eq!(
            error_shape(&held),
            error_shape(&absent),
            "{label}: another subject's record answers as no record"
        );
    }
    let after = call(&app, OWNER, "GET", &format!("/v1/images/{digest}"), None).await;
    assert_eq!(after.1["result"], before.1["result"], "the owner's record");
    assert_eq!(
        memory.uploads.lock().len(),
        1,
        "the owner's upload is intact"
    );
    let listed = call(&app, OTHER, "GET", "/v1/images", None).await;
    assert_eq!(listed.1["result"]["items"], json!([]));
}

/// Invariant 3: a retried create, complete and delete with the same operation id answer as the
/// first did, and reach the driver once.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_retried_create_complete_or_delete_replays_by_its_operation_id() {
    let (_directory, app, memory) = image_app(DEPLOYMENT, |_| {});
    let bytes = b"an archive whose operations are retried".to_vec();
    let digest = digest_of(&bytes);
    let size = bytes.len() as u64;

    let create_op = operation_id();
    let created = create_as(&app, OWNER, &create_op, &digest, size).await;
    assert_eq!(created.0, StatusCode::CREATED, "{}", created.1);
    let again = create_as(&app, OWNER, &create_op, &digest, size).await;
    assert_eq!(
        (again.0, &again.1["result"]),
        (created.0, &created.1["result"])
    );
    assert_eq!(memory.uploads.lock().len(), 1, "one upload began");

    chunk_as(&app, OWNER, &operation_id(), &digest, 0, &bytes).await;
    let complete_op = operation_id();
    let completed = complete_as(&app, OWNER, &complete_op, &digest).await;
    assert_eq!(completed.0, StatusCode::OK, "{}", completed.1);
    let again = complete_as(&app, OWNER, &complete_op, &digest).await;
    assert_eq!(
        (again.0, &again.1["result"]),
        (completed.0, &completed.1["result"])
    );

    let delete_op = operation_id();
    let deleted = delete_as(&app, OWNER, &delete_op, &digest).await;
    assert_eq!(deleted.0, StatusCode::OK, "{}", deleted.1);
    assert!(!memory.trees.lock().contains(&digest));
    let again = delete_as(&app, OWNER, &delete_op, &digest).await;
    assert_eq!(
        (again.0, &again.1["result"]),
        (deleted.0, &deleted.1["result"])
    );
    // The same operation id with another input is a conflict, never a second create.
    let conflict = create_as(&app, OWNER, &create_op, &digest, size + 1).await;
    assert_eq!(conflict.0, StatusCode::CONFLICT, "{}", conflict.1);
}

/// Invariant 3: the ledger row of every image operation, accepted or refused, carries none of
/// the archive's bytes, raw or base64.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn no_ledger_row_of_an_image_operation_carries_archive_bytes() {
    let (_directory, app, _memory) = image_app(DEPLOYMENT, |_| {});
    let bytes = b"ARCHIVE-BYTES-MARKER-7d1e9c-a root filesystem, not for the ledger".to_vec();
    let digest = digest_of(&bytes);
    let encoded = base64::engine::general_purpose::STANDARD.encode(&bytes);
    let mut operations = Vec::new();
    for (operation, answer) in [
        {
            let op = operation_id();
            let answer = create_as(&app, OWNER, &op, &digest, bytes.len() as u64).await;
            (op, answer)
        },
        {
            // Past the declared size: refused before dispatch.
            let op = operation_id();
            let mut long = bytes.clone();
            long.extend_from_slice(b"-and more");
            let answer = chunk_as(&app, OWNER, &op, &digest, 0, &long).await;
            (op, answer)
        },
        {
            let op = operation_id();
            let answer = chunk_as(&app, OWNER, &op, &digest, 0, &bytes).await;
            (op, answer)
        },
        {
            let op = operation_id();
            let answer = complete_as(&app, OWNER, &op, &digest).await;
            (op, answer)
        },
    ] {
        operations.push((operation, answer));
    }
    for (operation, answer) in &operations {
        let row = app
            .store
            .operation(&scope(OWNER), operation)
            .expect("row lookup")
            .expect("a recorded row");
        let text = serde_json::to_string(&row).expect("row JSON");
        assert!(
            !text.contains("ARCHIVE-BYTES-MARKER") && !text.contains(&encoded[..40]),
            "{operation} ({}): {text}",
            answer.0
        );
    }
}

/// Invariant 5: a start runs only on an `available` record of its own subject. Another
/// subject's record, a `receiving` one of its own and none answer one `image.not-found`,
/// recorded refused, and nothing is dispatched; its own `available` record is dispatched.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_start_runs_only_on_an_available_record_of_its_own_subject() {
    let (_directory, app, memory) = image_app(DEPLOYMENT, serving);
    seed_workspace(&app, OWNER);
    let others = publish(&app, OTHER, b"another subject's published archive").await;
    let receiving_bytes = b"an archive the owner is still receiving".to_vec();
    let receiving = digest_of(&receiving_bytes);
    create_as(
        &app,
        OWNER,
        &operation_id(),
        &receiving,
        receiving_bytes.len() as u64,
    )
    .await;
    chunk_as(
        &app,
        OWNER,
        &operation_id(),
        &receiving,
        0,
        &receiving_bytes,
    )
    .await;
    let nobody = format!("sha256:{}", "f".repeat(64));

    let mut shapes = Vec::new();
    for image in [&others, &receiving, &nobody] {
        let operation = operation_id();
        let answer = mutate(
            &app,
            OWNER,
            "POST",
            "/v1/execs",
            &operation,
            exec_input(&app, image),
        )
        .await;
        assert_eq!(
            answer.1["error"]["code"], IMAGE_NOT_FOUND,
            "{image}: {}",
            answer.1
        );
        assert_eq!(answer.1["error"]["address"], "image", "{}", answer.1);
        assert_eq!(recorded(&app, OWNER, &operation), OperationState::Refused);
        shapes.push(error_shape(&answer));
    }
    assert!(
        shapes.windows(2).all(|pair| pair[0] == pair[1]),
        "{shapes:?}"
    );
    assert!(memory.dispatched.lock().is_empty(), "nothing dispatched");

    // The control: the owner's own available record passes admission and reaches the driver.
    let own = publish(&app, OWNER, b"the owner's published archive").await;
    let answer = mutate(
        &app,
        OWNER,
        "POST",
        "/v1/execs",
        &operation_id(),
        exec_input(&app, &own),
    )
    .await;
    assert_eq!(
        *memory.dispatched.lock(),
        vec![own.clone()],
        "the owner's start is dispatched on its image: {}",
        answer.1
    );
}

/// Invariant 6: without the fact a chunk and a complete are refused by name before dispatch and
/// recorded refused.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn without_the_fact_a_chunk_and_a_complete_are_unserved_and_recorded_refused() {
    let (_directory, app) = snapshot_app(DEPLOYMENT, |_| {});
    let digest = format!("sha256:{}", "d".repeat(64));
    let chunk_op = operation_id();
    let chunk = chunk_as(&app, OWNER, &chunk_op, &digest, 0, b"bytes").await;
    let complete_op = operation_id();
    let complete = complete_as(&app, OWNER, &complete_op, &digest).await;
    for (operation, answer) in [(&chunk_op, &chunk), (&complete_op, &complete)] {
        assert_eq!(
            answer.1["error"]["code"], IMAGE_ARCHIVE_UNSERVED,
            "{}",
            answer.1
        );
        assert_eq!(answer.0, StatusCode::NOT_IMPLEMENTED);
        assert_eq!(recorded(&app, OWNER, operation), OperationState::Refused);
    }
}

/// A run of `subject` holds the tree of `digest`: the daemon records the run as a start on the
/// image does before dispatch, and the driver answers that the run holds the tree and refuses to
/// remove it.
fn run_holds(app: &App, memory: &ImageMemory, subject: &str, digest: &str, run: &str) {
    app.image_trees.begin_run(subject, digest, run);
    memory.running.lock().insert(run.to_owned());
    memory.held.lock().insert(digest.to_owned());
}

/// The run of [`a_delete_of_an_image_its_own_run_holds_does_not_depend_on_another_subject`]:
/// the owner publishes, a run of the owner holds the tree (only the owner records the digest
/// when the hold begins), and, where `other_records` is set, another subject publishes the same
/// bytes after it. Answers the owner's delete.
async fn owner_deletes_while_its_run_holds(other_records: bool) -> (StatusCode, Value) {
    let (_directory, app, memory) = image_app(DEPLOYMENT, |_| {});
    let bytes = b"an archive the owner runs on".to_vec();
    let digest = publish(&app, OWNER, &bytes).await;
    run_holds(&app, &memory, OWNER, &digest, "exec_owner_run");
    if other_records {
        publish(&app, OTHER, &bytes).await;
    }
    delete_as(&app, OWNER, &operation_id(), &digest).await
}

/// Invariant 1 (design 04 § 9, ADR 0055 decision 6): the owner's delete of an image its own
/// live run holds is `image.in-use`, and the answer does not tell the owner whether another
/// subject records the same digest.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_delete_of_an_image_its_own_run_holds_does_not_depend_on_another_subject() {
    let alone = owner_deletes_while_its_run_holds(false).await;
    assert_eq!(alone.1["error"]["code"], IMAGE_IN_USE, "{}", alone.1);
    let shared = owner_deletes_while_its_run_holds(true).await;
    assert_eq!(
        (shared.0, shared.1["error"]["code"].clone()),
        (alone.0, alone.1["error"]["code"].clone()),
        "with another subject's record of the digest the owner's delete answers {}",
        shared.1
    );
}

/// Invariant 1 (design 04 § 9): a subject that has no run on an image is not refused
/// `image.in-use` because of a run another subject started.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_delete_is_not_refused_by_a_run_of_another_subject() {
    let (_directory, app, memory) = image_app(DEPLOYMENT, |_| {});
    let bytes = b"an archive two subjects published".to_vec();
    let digest = publish(&app, OWNER, &bytes).await;
    // The owner's run holds the tree: only the owner records the digest when the hold begins.
    run_holds(&app, &memory, OWNER, &digest, "exec_owner_run");
    publish(&app, OTHER, &bytes).await;
    // The other subject never started a run: its record goes.
    let others = delete_as(&app, OTHER, &operation_id(), &digest).await;
    assert_ne!(
        others.1["error"]["code"], IMAGE_IN_USE,
        "the other subject is told a run holds the image: {}",
        others.1
    );
    assert_eq!(others.0, StatusCode::OK, "{}", others.1);
    // The owner's own run refuses the owner's delete, and the tree stays with its record.
    let owners = delete_as(&app, OWNER, &operation_id(), &digest).await;
    assert_eq!(owners.1["error"]["code"], IMAGE_IN_USE, "{}", owners.1);
    assert!(memory.trees.lock().contains(&digest));
}

/// Invariant 1 (design 04 § 9): at a full store, a create answers the same whether or not
/// another subject records the digest, so a create is no oracle of another subject's images.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn at_a_full_store_a_create_does_not_tell_whether_another_subject_records_the_digest() {
    let (_directory, app, _memory) = image_app(DEPLOYMENT, |_| {});
    // Four subjects of MAX_IMAGE_RECORDS_PER_SUBJECT records fill the deployment's MAX_IMAGES.
    let fillers = MAX_IMAGES / MAX_IMAGE_RECORDS_PER_SUBJECT;
    let mut published = Vec::new();
    for filler in 0..fillers {
        let subject = format!("local:{}", 3000 + filler);
        for index in 0..MAX_IMAGE_RECORDS_PER_SUBJECT {
            let bytes = format!("archive {index} of filler {filler}");
            published.push(publish(&app, &subject, bytes.as_bytes()).await);
        }
    }
    let recorded_elsewhere = create_as(&app, OTHER, &operation_id(), &published[0], 17).await;
    let recorded_nowhere = create_as(
        &app,
        OTHER,
        &operation_id(),
        &format!("sha256:{}", "9".repeat(64)),
        17,
    )
    .await;
    assert_eq!(
        recorded_elsewhere.1["error"]["code"], IMAGE_STORE_FULL,
        "{}",
        recorded_elsewhere.1
    );
    assert_eq!(
        error_shape(&recorded_elsewhere),
        error_shape(&recorded_nowhere),
        "a digest another subject records: {}; a digest nobody records: {}",
        recorded_elsewhere.1,
        recorded_nowhere.1
    );
}

/// Invariant 2 (ADR 0055 decision 6, amendment of 2026-11-28): the tree of a digest goes when
/// the last available record of it goes, so the trees the store holds are bounded by
/// `MAX_IMAGES`. A `receiving` record of another subject, made with no byte of the archive,
/// names no tree and does not keep it past the owner's delete.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_tree_no_record_names_is_removed_and_max_images_bounds_the_trees() {
    let (_directory, app, memory) = image_app(DEPLOYMENT, |_| {});
    let rounds = MAX_IMAGES + 1;
    for index in 0..rounds {
        let bytes = format!("archive {index} of the owner").into_bytes();
        let digest = publish(&app, OWNER, &bytes).await;
        // Another subject names the digest; it sends no byte of the archive.
        let pinned = create_as(&app, OTHER, &operation_id(), &digest, 1).await;
        assert_eq!(pinned.0, StatusCode::CREATED, "{}", pinned.1);
        let owners = delete_as(&app, OWNER, &operation_id(), &digest).await;
        assert_eq!(owners.0, StatusCode::OK, "{}", owners.1);
        let others = delete_as(&app, OTHER, &operation_id(), &digest).await;
        assert_eq!(others.0, StatusCode::OK, "{}", others.1);
    }
    let owner_records = call(&app, OWNER, "GET", "/v1/images", None).await;
    let other_records = call(&app, OTHER, "GET", "/v1/images", None).await;
    assert_eq!(owner_records.1["result"]["items"], json!([]));
    assert_eq!(other_records.1["result"]["items"], json!([]));
    let trees = memory.trees.lock().len() as u64;
    assert!(
        trees == 0 && trees <= MAX_IMAGES,
        "no record names any digest, and the driver still holds {trees} trees \
         (MAX_IMAGES is {MAX_IMAGES})"
    );
}
