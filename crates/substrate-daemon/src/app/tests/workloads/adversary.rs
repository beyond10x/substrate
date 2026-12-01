//! Adversarial cases of bundle `0.34.0`'s workload slice: restart by policy, the restart route
//! and the lease, against the in-memory workload driver.

use super::*;

fn leased(name: &str, ttl_ms: u64) -> Value {
    let mut spec = spec(name);
    spec["lease_ttl"] = json!(ttl_ms);
    spec
}

fn events_of(store: &Store, id: &str) -> Vec<Value> {
    events(store, SUBJECT)
        .into_iter()
        .filter(|event| event["resource"] == id)
        .collect()
}

/// A start after the lease ended answers `running`; the lease that ended before that start must
/// not stop it again at the next round, or the workload can never run again (a renewal of it is
/// `lease.expired` once the time passed).
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn adversary_a_start_after_the_lease_ended_is_not_undone_by_that_lease() {
    let (_directory, app, _memory, _store, clock) = workload_app_ahead(DEPLOYMENT);
    upload(&app, SUBJECT).await;
    let (id, _) = deployed_as(&app, leased("leased", 1_000)).await;
    *clock.ahead.lock() = chrono::Duration::milliseconds(1_001);
    app.supervise_workloads().await;
    app.workload_expiries.settled().await;
    let expired = get(&app, SUBJECT, &id).await;
    assert_eq!(expired.1["result"]["last_exit"]["cause"], "lease-expired");
    let started = act(&app, SUBJECT, &id, "start").await;
    assert_eq!(started.0, StatusCode::OK, "{}", started.1);
    assert_eq!(started.1["result"]["observed"]["state"], "running");
    app.supervise_workloads().await;
    let read = get(&app, SUBJECT, &id).await;
    assert_eq!(
        read.1["result"]["observed"]["state"], "running",
        "the start's run was stopped by the lease that ended before it: {}",
        read.1
    );
}

/// The same through the restart route.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn adversary_a_restart_after_the_lease_ended_is_not_undone_by_that_lease() {
    let (_directory, app, _memory, _store, clock) = workload_app_ahead(DEPLOYMENT);
    upload(&app, SUBJECT).await;
    let (id, _) = deployed_as(&app, leased("leased", 1_000)).await;
    *clock.ahead.lock() = chrono::Duration::milliseconds(1_001);
    app.supervise_workloads().await;
    app.workload_expiries.settled().await;
    let restarted = act(&app, SUBJECT, &id, "restart").await;
    assert_eq!(restarted.0, StatusCode::OK, "{}", restarted.1);
    assert_eq!(restarted.1["result"]["observed"]["state"], "running");
    app.supervise_workloads().await;
    let read = get(&app, SUBJECT, &id).await;
    assert_eq!(
        read.1["result"]["observed"]["state"], "running",
        "the restart's run was stopped by the lease that ended before it: {}",
        read.1
    );
}

/// Each event carries the observation of its own transition (ADR 0056 decision 9). A round that
/// catches up a missed back-off writes `workload.backoff` and `workload.running`; the back-off
/// event must not read `running`.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn adversary_a_caught_up_backoff_event_observes_backoff() {
    let (_directory, app, memory, store) = workload_app(DEPLOYMENT, |_| {});
    upload(&app, SUBJECT).await;
    let (id, _) = deployed_as(&app, spec_under("quick", "always")).await;
    restarted(&app, &memory, &id, 2).await;
    let of_it = events_of(&store, &id);
    let backoff = of_it
        .iter()
        .find(|event| event["transition"] == "workload.backoff")
        .unwrap_or_else(|| panic!("no workload.backoff: {of_it:#?}"));
    assert_eq!(
        backoff["observation"]["state"], "backoff",
        "a workload.backoff event observing another state: {backoff:#}"
    );
}

/// A restart route that comes before any round saw a restart by policy: the driver's run 2 was
/// a start after the first, and the route's run is another, so `restarts` reads 2 and the new
/// run is run 3, not a second run 2.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn adversary_a_restart_route_counts_a_policy_restart_no_round_saw() {
    let (_directory, app, memory, _store) = workload_app(DEPLOYMENT, |_| {});
    upload(&app, SUBJECT).await;
    let (id, _) = deployed_as(&app, spec_under("crashing", "on-failure")).await;
    memory.observations.lock().insert(
        id.clone(),
        WorkloadObservation::Running {
            run: 2,
            previous_end: Some(failed_end()),
            applied: substrate_wire::WorkloadApplied {
                image: substrate_wire::ImageRef { digest: digest() },
                run: 2,
                cgroup: format!("substrate-{id}-2"),
                network: substrate_wire::AppliedNetwork::None,
                capability_snapshot: format!("sha256:{}", "7".repeat(64)),
                user: None,
                stop: None,
            },
        },
    );
    let answer = act(&app, SUBJECT, &id, "restart").await;
    assert_eq!(answer.0, StatusCode::OK, "{}", answer.1);
    assert_eq!(
        (
            answer.1["result"]["restarts"].clone(),
            answer.1["result"]["applied"]["run"].clone()
        ),
        (json!(2), json!(3)),
        "{}",
        answer.1
    );
}

/// A lease expiry whose driver stop failed ends later, once no cgroup is left; the record still
/// names the lease as the cause (ADR 0056 decision 7, story § 5 item 2), not a stop.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn adversary_a_lease_expiry_whose_stop_failed_still_ends_lease_expired() {
    let (_directory, app, memory, store, clock) = workload_app_ahead(DEPLOYMENT);
    upload(&app, SUBJECT).await;
    let (id, _) = deployed_as(&app, leased("leased", 1_000)).await;
    memory.failing_stop.store(true, Ordering::SeqCst);
    *clock.ahead.lock() = chrono::Duration::milliseconds(1_001);
    app.supervise_workloads().await;
    app.workload_expiries.settled().await;
    memory.failing_stop.store(false, Ordering::SeqCst);
    // The round removes the cgroup the failed stop left, and the next one ends the stop.
    app.supervise_workloads().await;
    app.supervise_workloads().await;
    let read = get(&app, SUBJECT, &id).await;
    assert_eq!(
        read.1["result"]["observed"]["state"], "stopped",
        "{}",
        read.1
    );
    let transitions = transitions_of(&store, SUBJECT, &id);
    assert_eq!(
        (
            read.1["result"]["last_exit"]["cause"].clone(),
            transitions.contains(&"workload.lease-expired".to_owned())
        ),
        (json!("lease-expired"), true),
        "record {} events {transitions:?}",
        read.1
    );
}

/// A workload whose lease ended while the daemon was down is not run again by the next
/// daemon's relaunch: its owner went away, so the lease ends it before any spawn.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn adversary_a_lease_that_ended_while_the_daemon_was_down_is_not_relaunched() {
    let (_directory, app, memory, store, clock) = workload_app_ahead(DEPLOYMENT);
    // The first daemon's clock reads two seconds behind the second's: its lease of 1,000 ms
    // ended a second before the second daemon starts.
    *clock.ahead.lock() = chrono::Duration::milliseconds(-2_000);
    upload(&app, SUBJECT).await;
    let (id, _) = deployed_as(&app, leased("leased", 1_000)).await;
    drop(app);
    // The first daemon died with its run.
    memory.observations.lock().clear();
    memory.cgroups.lock().clear();
    memory.calls.lock().clear();
    let next = workload_app_over(Arc::clone(&store), Arc::clone(&memory), DEPLOYMENT);
    next.supervise_workloads().await;
    let calls = memory.calls();
    assert!(
        !calls.iter().any(|call| call.starts_with("relaunch ")),
        "a run of {id} was relaunched after its lease ended: {calls:?}"
    );
}
