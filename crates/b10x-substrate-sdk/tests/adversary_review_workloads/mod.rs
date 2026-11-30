//! Adversary pass on `story:sdk-drives-workload-routes`: the HTTP status a `Refusal` gained, read
//! on the two paths a caller reaches one refusal by. The daemon behind the relay is the shipped
//! one, started without the workload fact, so every deploy is its own `workload.unserved` (501)
//! and the ledger row is the daemon's own.

use b10x_substrate_sdk::{Client, Refusal, SdkError, WorkloadLimits};

use super::{Fault, lines, operation_id, refusal_of, relayed};

const DEPLOY: &str = "POST /v1/workloads HTTP/1.1";

async fn deploy(client: &Client, operation: &str) -> Result<(), SdkError> {
    client
        .workload("adv-status")
        .image(format!("sha256:{}", "a".repeat(64)))
        .argv(["/bin/probe", "say", "adversary"])
        .limits(WorkloadLimits {
            processes: 16,
            memory_bytes: 64 * 1024 * 1024,
            cpu_millicores: 500,
        })
        .operation_id(operation)
        .deploy()
        .await
        .map(drop)
}

fn unserved(refusal: &Refusal, what: &str) {
    assert_eq!(refusal.code, "workload.unserved", "{what}: {refusal:?}");
}

/// The commit states the status lets a caller tell `workload.unserved` (501) from a 4xx refusal.
/// A deploy whose answer is lost is the same daemon refusal, read back from the ledger; the wire
/// publishes its status per code (`substrate_wire::workload_refusal`). The caller's status must
/// not depend on whether the answer arrived.
#[tokio::test]
async fn a_lost_deploy_answer_keeps_the_status_of_its_refusal() {
    let fixture = relayed("adv_wl_lost_status").await;
    let relay = &fixture.relay;

    let direct = refusal_of(
        deploy(&fixture.client, &operation_id()).await,
        "a deploy without the workload fact",
    );
    unserved(&direct, "direct");
    assert_eq!(direct.status, Some(501), "the direct answer's status");
    relay.drain();

    let lost = operation_id();
    relay.fault(DEPLOY, Fault::LoseReply);
    let recovered = refusal_of(
        deploy(&fixture.client, &lost).await,
        "the stored refusal of a deploy whose answer is lost",
    );
    let requests = relay.drain();
    assert_eq!(
        lines(&requests),
        [DEPLOY.to_owned(), format!("GET /v1/ops/{lost} HTTP/1.1")],
        "the refusal came from the ledger"
    );
    unserved(&recovered, "recovered");
    assert_eq!(
        recovered.status, direct.status,
        "one refusal code of one route answers one status, whichever path delivered it: \
         direct {direct:?}, recovered {recovered:?}"
    );
}

/// One operation, one refusal: the deploy's direct refusal and the same operation's ledger row,
/// `Client::operation`, compared with the `PartialEq` a caller has. Every field the two carry
/// is the daemon's one record of that operation.
#[tokio::test]
async fn one_operation_reads_back_the_refusal_it_answered() {
    let fixture = relayed("adv_wl_one_refusal").await;
    let operation = operation_id();
    let direct = refusal_of(
        deploy(&fixture.client, &operation).await,
        "a deploy without the workload fact",
    );
    unserved(&direct, "direct");
    let record = fixture
        .client
        .operation(&operation)
        .await
        .expect("the ledger holds the refused deploy");
    let stored = record.refusal.expect("the ledger row is a refusal");
    unserved(&stored, "ledger");
    assert_eq!(
        stored, direct,
        "the same operation's refusal compares equal on both paths"
    );
}
