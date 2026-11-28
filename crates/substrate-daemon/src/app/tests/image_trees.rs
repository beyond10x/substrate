//! The trees and the bounds of the image store (ADR 0055 decision 6 and its amendment of
//! 2026-11-28), against the in-memory image driver of `snapshot_driver`:
//!
//! - a tree goes once no available record names it and no run holds it; a run defers that to
//!   the maintenance round after it released the tree;
//! - the daemon's sweep removes every published tree no available record names, at most
//!   `ORPHAN_TREE_BATCH` a round, and a complete recounts a tree a crash left without a record;
//! - every record is charged on its own, against its subject's share and the store's bytes, and
//!   a subject holds at most `MAX_IMAGE_RECORDS_PER_SUBJECT` records.

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use axum::Extension;
use axum::body::{Body, to_bytes};
use axum::http::{Request, StatusCode};
use base64::Engine as _;
use serde_json::{Value, json};
use sha2::Digest as _;
use substrate_wire::{IMAGE_STORE_FULL, MAX_IMAGE_RECORDS_PER_SUBJECT, image_refusal};
use tower::ServiceExt as _;

use super::snapshot_driver::image_app;
use crate::app::{App, Identity, router};

const DEPLOYMENT: &str = "dep_image_trees";
const SUBJECT: &str = "local:1100";
const OTHER: &str = "local:1101";

fn digest_of(bytes: &[u8]) -> String {
    format!("sha256:{}", hex::encode(sha2::Sha256::digest(bytes)))
}

fn operation_id() -> String {
    static NEXT: AtomicUsize = AtomicUsize::new(0);
    format!("op-image-trees-{:05}", NEXT.fetch_add(1, Ordering::Relaxed))
}

async fn mutate(
    app: &Arc<App>,
    subject: &str,
    method: &str,
    uri: &str,
    input: Value,
) -> (StatusCode, Value) {
    let request = Request::builder()
        .method(method)
        .uri(uri)
        .header("content-type", "application/json")
        .body(Body::from(
            serde_json::to_vec(&json!({"op": operation_id(), "input": input})).expect("JSON"),
        ))
        .expect("request");
    let identity = Identity {
        subject: subject.to_owned(),
        actor: "image-trees-test".to_owned(),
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

async fn create(app: &Arc<App>, subject: &str, digest: &str, size: u64) -> (StatusCode, Value) {
    mutate(
        app,
        subject,
        "POST",
        "/v1/images",
        json!({"digest": digest, "size_bytes": size}),
    )
    .await
}

async fn delete(app: &Arc<App>, subject: &str, digest: &str) -> (StatusCode, Value) {
    mutate(
        app,
        subject,
        "DELETE",
        &format!("/v1/images/{digest}"),
        json!({}),
    )
    .await
}

/// Sends `bytes` in one chunk to the subject's receiving record of their digest and completes
/// it; answers the complete.
async fn send_and_complete(app: &Arc<App>, subject: &str, bytes: &[u8]) -> (StatusCode, Value) {
    let digest = digest_of(bytes);
    let chunked = mutate(
        app,
        subject,
        "POST",
        &format!("/v1/images/{digest}/chunks"),
        json!({
            "offset": 0,
            "content": base64::engine::general_purpose::STANDARD.encode(bytes)
        }),
    )
    .await;
    assert_eq!(chunked.0, StatusCode::OK, "chunk: {}", chunked.1);
    mutate(
        app,
        subject,
        "POST",
        &format!("/v1/images/{digest}/complete"),
        json!({}),
    )
    .await
}

/// Creates, sends and completes `bytes` as `subject`; answers the available record.
async fn publish(app: &Arc<App>, subject: &str, bytes: &[u8]) -> Value {
    let created = create(app, subject, &digest_of(bytes), bytes.len() as u64).await;
    assert_eq!(created.0, StatusCode::CREATED, "create: {}", created.1);
    let completed = send_and_complete(app, subject, bytes).await;
    assert_eq!(completed.0, StatusCode::OK, "complete: {}", completed.1);
    completed.1["result"].clone()
}

fn assert_store_full(answer: &(StatusCode, Value), context: &str) {
    let row = image_refusal(IMAGE_STORE_FULL).expect("the row");
    assert_eq!(
        answer.1["error"]["code"], IMAGE_STORE_FULL,
        "{context}: {}",
        answer.1
    );
    assert_eq!(answer.0.as_u16(), row.status, "{context}");
    assert_eq!(
        answer.1["error"]["message"],
        row.message.expect("a message"),
        "{context}"
    );
}

/// An image app whose store holds `bytes` of unpacked data.
fn bounded_app(
    bytes: u64,
) -> (
    tempfile::TempDir,
    Arc<App>,
    Arc<super::snapshot_driver::ImageMemory>,
) {
    let (directory, mut app, memory) = image_app(DEPLOYMENT, |_| {});
    Arc::get_mut(&mut app)
        .expect("the application is not shared yet")
        .image_store_bytes = bytes;
    (directory, app, memory)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_tree_a_run_keeps_past_its_last_record_goes_in_the_round_after_the_run_released_it() {
    let (_directory, app, memory) = image_app(DEPLOYMENT, |_| {});
    let bytes = b"an archive a run keeps".to_vec();
    let digest = digest_of(&bytes);
    let first = publish(&app, SUBJECT, &bytes).await;
    // A run the daemon does not count as the subject's holds the tree in the driver.
    memory.held.lock().insert(digest.clone());
    let deleted = delete(&app, SUBJECT, &digest).await;
    assert_eq!(deleted.0, StatusCode::OK, "the record goes: {}", deleted.1);
    assert!(
        memory.trees.lock().contains(&digest),
        "the run keeps the tree"
    );
    // A complete meanwhile reuses the kept tree and states what its unpack counted.
    let again = publish(&app, OTHER, &bytes).await;
    assert_eq!(again["entries"], first["entries"]);
    assert_eq!(again["unpacked_bytes"], first["unpacked_bytes"]);
    assert_eq!(delete(&app, OTHER, &digest).await.0, StatusCode::OK);
    app.sweep_image_trees().await;
    assert!(memory.trees.lock().contains(&digest), "still held");
    memory.held.lock().clear();
    app.sweep_image_trees().await;
    assert!(memory.trees.lock().is_empty(), "released, then swept");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_sweep_removes_every_tree_no_available_record_names_a_bounded_number_a_round() {
    let (_directory, app, memory) = image_app(DEPLOYMENT, |_| {});
    let named = publish(&app, SUBJECT, b"an archive a record names").await;
    let named = named["digest"].as_str().expect("digest").to_owned();
    // Trees a crash left between their publication and their records, one of them named by a
    // receiving record, which names no tree.
    let orphans: Vec<String> = (0..20)
        .map(|index| digest_of(format!("orphan {index}").as_bytes()))
        .collect();
    memory.trees.lock().extend(orphans.iter().cloned());
    assert_eq!(
        create(&app, OTHER, &orphans[0], 1).await.0,
        StatusCode::CREATED
    );
    app.sweep_image_trees().await;
    assert_eq!(memory.trees.lock().len(), 1 + 20 - 16, "16 a round");
    app.sweep_image_trees().await;
    assert_eq!(
        memory.trees.lock().iter().cloned().collect::<Vec<_>>(),
        vec![named],
        "every tree no available record names is gone"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_complete_recounts_a_tree_a_crash_left_without_a_record() {
    let (_directory, app, memory) = image_app(DEPLOYMENT, |_| {});
    let bytes = b"an archive published before a crash".to_vec();
    memory.trees.lock().insert(digest_of(&bytes));
    let record = publish(&app, SUBJECT, &bytes).await;
    assert_eq!(record["entries"], 2, "{record}");
    assert_eq!(record["unpacked_bytes"], 8, "{record}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn every_record_is_charged_its_own_bytes_against_its_share_and_the_store() {
    // A store of 64 bytes: a subject's share is 16.
    let (_directory, app, _memory) = bounded_app(64);
    let over = create(&app, SUBJECT, &format!("sha256:{}", "1".repeat(64)), 17).await;
    assert_store_full(&over, "past the share");
    // A receiving record is charged its declared size.
    let archive = b"sixteen bytes!!!".to_vec();
    assert_eq!(archive.len(), 16);
    assert_eq!(
        create(&app, SUBJECT, &digest_of(&archive), 16).await.0,
        StatusCode::CREATED
    );
    let beside = create(&app, SUBJECT, &format!("sha256:{}", "2".repeat(64)), 1).await;
    assert_store_full(&beside, "beside a receiving record of the whole share");
    // An available one its unpacked bytes, 8 in this driver.
    let completed = send_and_complete(&app, SUBJECT, &archive).await;
    assert_eq!(
        completed.1["result"]["unpacked_bytes"], 8,
        "{}",
        completed.1
    );
    assert_eq!(
        create(&app, SUBJECT, &format!("sha256:{}", "3".repeat(64)), 8)
            .await
            .0,
        StatusCode::CREATED
    );
    let full_share = create(&app, SUBJECT, &format!("sha256:{}", "4".repeat(64)), 1).await;
    assert_store_full(&full_share, "a full share");
    // Another subject's record of the same tree is charged as much again: 24 bytes so far.
    let shared = publish(&app, OTHER, &archive).await;
    assert_eq!(shared["unpacked_bytes"], 8);
    for (index, (subject, size)) in [("local:1102", 16), ("local:1103", 16), ("local:1104", 8)]
        .into_iter()
        .enumerate()
    {
        let answer = create(&app, subject, &format!("sha256:{index:064x}"), size).await;
        assert_eq!(answer.0, StatusCode::CREATED, "{subject}: {}", answer.1);
    }
    // The store's 64 bytes are charged: a create is refused whether or not a tree of its digest
    // exists, with one answer.
    let of_a_tree = create(&app, "local:1105", &digest_of(&archive), 16).await;
    let of_none = create(
        &app,
        "local:1105",
        &format!("sha256:{}", "6".repeat(64)),
        16,
    )
    .await;
    assert_store_full(&of_a_tree, "a digest with a tree");
    assert_store_full(&of_none, "a digest without one");
    for member in ["code", "class", "message", "address", "retriable"] {
        assert_eq!(
            of_a_tree.1["error"][member], of_none.1["error"][member],
            "{member}"
        );
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_subject_holds_at_most_its_bound_of_records() {
    let (_directory, app, _memory) = image_app(DEPLOYMENT, |_| {});
    for index in 0..MAX_IMAGE_RECORDS_PER_SUBJECT {
        publish(&app, SUBJECT, format!("record {index}").as_bytes()).await;
    }
    let beyond = create(&app, SUBJECT, &format!("sha256:{}", "7".repeat(64)), 4).await;
    assert_store_full(&beyond, "one record past the subject's bound");
    let other = create(&app, OTHER, &format!("sha256:{}", "7".repeat(64)), 4).await;
    assert_eq!(
        other.0,
        StatusCode::CREATED,
        "the bound is the subject's: {}",
        other.1
    );
}
