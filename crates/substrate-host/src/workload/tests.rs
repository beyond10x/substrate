//! The workload supervisor's own cases (ADR 0056 decisions 1, 5, 6, 8 and 9): the stop grace,
//! the relaunch after a daemon restart and the ring, on tokio's paused clock and on in-memory
//! fakes of a run's cgroup, each well under a second of wall time.
#![cfg(target_os = "linux")]

use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use parking_lot::Mutex;
use substrate_wire::{
    AppliedNetwork, ImageRef, MAX_WORKLOAD_CONSECUTIVE_RESTARTS, WORKLOAD_BACKOFF_BASE_MS,
    WORKLOAD_BACKOFF_MAX_MS, WORKLOAD_STABLE_MS, WORKLOAD_STOP_GRACE_MS, WorkloadApplied,
    WorkloadLogStream, WorkloadStop, WorkloadStopSignal,
};
use tokio::time::Instant;

use super::log::{MAX_WORKLOAD_LOG_BYTES, MAX_WORKLOAD_LOG_LINE_BYTES, WorkloadLog};
use super::{
    RunBackend, RunControl, Spawned, WorkloadObservation, WorkloadRun, WorkloadRunEnd,
    WorkloadSupervisor, stop_run, supervised_fact,
};
use crate::DriverError;

/// One call a fake made, and when, on the paused clock, from the fake's creation.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Call {
    Term(WorkloadStopSignal),
    Kill,
    Empty(bool),
    Remove,
}

struct FakeRun {
    started: Instant,
    calls: Mutex<Vec<(Call, Duration)>>,
    /// Whether the cgroup empties on `SIGTERM`; otherwise only `cgroup.kill` empties it.
    leaves_on_term: bool,
    empty: Mutex<bool>,
    end: tokio::sync::watch::Sender<Option<WorkloadRunEnd>>,
    /// The backend's cgroups and this run's name among them, which a removal takes out.
    cgroup: Option<(Arc<Mutex<Vec<String>>>, String)>,
}

impl FakeRun {
    fn new(leaves_on_term: bool) -> Arc<Self> {
        Self::in_cgroup(leaves_on_term, None)
    }

    fn in_cgroup(
        leaves_on_term: bool,
        cgroup: Option<(Arc<Mutex<Vec<String>>>, String)>,
    ) -> Arc<Self> {
        Arc::new(Self {
            started: Instant::now(),
            calls: Mutex::new(Vec::new()),
            leaves_on_term,
            empty: Mutex::new(false),
            end: tokio::sync::watch::channel(None).0,
            cgroup,
        })
    }

    fn record(&self, call: Call) {
        self.calls.lock().push((call, self.started.elapsed()));
    }

    fn calls(&self) -> Vec<(Call, Duration)> {
        self.calls.lock().clone()
    }

    fn exit(&self, code: i32) {
        self.end_with(WorkloadRunEnd {
            code: Some(code),
            signal: None,
            limit: false,
        });
    }

    fn end_with(&self, end: WorkloadRunEnd) {
        *self.empty.lock() = true;
        self.end.send_replace(Some(end));
    }
}

#[async_trait]
impl RunControl for FakeRun {
    fn applied(&self) -> WorkloadApplied {
        WorkloadApplied {
            image: ImageRef {
                digest: format!("sha256:{}", "a".repeat(64)),
            },
            run: 1,
            cgroup: "substrate-wl_1-1".to_owned(),
            network: AppliedNetwork::None,
            capability_snapshot: format!("sha256:{}", "7".repeat(64)),
            user: None,
            stop: None,
        }
    }

    fn terminate(&self, signal: WorkloadStopSignal) -> Result<(), DriverError> {
        self.record(Call::Term(signal));
        if self.leaves_on_term {
            self.exit(143);
        }
        Ok(())
    }

    fn kill(&self) -> Result<(), DriverError> {
        self.record(Call::Kill);
        self.exit(137);
        Ok(())
    }

    fn is_empty(&self) -> Result<bool, DriverError> {
        let empty = *self.empty.lock();
        self.record(Call::Empty(empty));
        Ok(empty)
    }

    fn remove(&self) -> Result<(), DriverError> {
        self.record(Call::Remove);
        if let Some((cgroups, name)) = &self.cgroup {
            cgroups.lock().retain(|cgroup| cgroup != name);
        }
        Ok(())
    }

    async fn ended(&self) -> WorkloadRunEnd {
        let mut receiver = self.end.subscribe();
        loop {
            if let Some(end) = receiver.borrow_and_update().clone() {
                return end;
            }
            if receiver.changed().await.is_err() {
                return WorkloadRunEnd::default();
            }
        }
    }
}

/// A backend whose cgroups and removals the case sets, recording each removal and spawn.
#[derive(Default)]
struct FakeBackend {
    /// The cgroups of the workload that exist.
    cgroups: Arc<Mutex<Vec<String>>>,
    /// How many removals fail before one succeeds; `u32::MAX` never succeeds.
    failing_removals: Mutex<u32>,
    clears: Mutex<Vec<Instant>>,
    spawns: Mutex<Vec<(u64, Instant)>>,
    runs: Mutex<Vec<Arc<FakeRun>>>,
    /// How each run ends on its own, after how long: one entry per spawn, then `ends_after`.
    scripted: Mutex<std::collections::VecDeque<(Duration, WorkloadRunEnd)>>,
    /// How every run past the scripted ones ends on its own; `None` runs until stopped.
    ends_after: Mutex<Option<(Duration, WorkloadRunEnd)>>,
}

/// An end with exit status `code`.
fn status(code: i32) -> WorkloadRunEnd {
    WorkloadRunEnd {
        code: Some(code),
        signal: None,
        limit: false,
    }
}

#[async_trait]
impl RunBackend for FakeBackend {
    fn cgroups(&self, _id: &str) -> Result<Vec<String>, DriverError> {
        Ok(self.cgroups.lock().clone())
    }

    async fn clear(&self, _id: &str) -> Result<(), DriverError> {
        self.clears.lock().push(Instant::now());
        let mut failing = self.failing_removals.lock();
        if *failing > 0 {
            *failing = failing.saturating_sub(1);
            return Err(DriverError::failed(
                "workload.cgroup-not-removed",
                "the fake keeps its cgroup",
            ));
        }
        self.cgroups.lock().clear();
        Ok(())
    }

    async fn spawn(
        &self,
        run: &WorkloadRun,
        _log: Arc<Mutex<WorkloadLog>>,
    ) -> Result<Spawned, DriverError> {
        assert!(
            self.cgroups.lock().is_empty(),
            "a run was spawned while a cgroup of its workload exists"
        );
        self.spawns.lock().push((run.run, Instant::now()));
        let name = format!("substrate-{}-{}", run.id, run.run);
        let fake = FakeRun::in_cgroup(true, Some((Arc::clone(&self.cgroups), name.clone())));
        self.runs.lock().push(Arc::clone(&fake));
        self.cgroups.lock().push(name);
        let scripted = self.scripted.lock().pop_front();
        if let Some((after, end)) = scripted.or_else(|| self.ends_after.lock().clone()) {
            let ending = Arc::clone(&fake);
            tokio::spawn(async move {
                tokio::time::sleep(after).await;
                ending.end_with(end);
            });
        }
        Ok(fake)
    }
}

fn run(number: u64) -> WorkloadRun {
    run_under(number, "never")
}

/// Run `number` of the story's spec under the restart policy `restart`.
fn run_under(number: u64, restart: &str) -> WorkloadRun {
    WorkloadRun {
        id: "wl_1".to_owned(),
        run: number,
        spec: serde_json::from_value(serde_json::json!({
            "name": "web",
            "image": {"digest": format!("sha256:{}", "a".repeat(64))},
            "argv": ["/bin/probe", "say", "hello"],
            "env": {"GREETING": "hi"},
            "restart": restart,
            "limits": {"processes": 16, "memory_bytes": 67_108_864, "cpu_millicores": 500},
            "labels": {}
        }))
        .expect("the story's spec"),
        capability_snapshot: format!("sha256:{}", "7".repeat(64)),
    }
}

/// A supervisor over a fresh backend, and the backend.
fn supervised() -> (Arc<FakeBackend>, WorkloadSupervisor) {
    let backend = Arc::new(FakeBackend::default());
    let supervisor = WorkloadSupervisor::new(Arc::clone(&backend) as Arc<dyn RunBackend>);
    (backend, supervisor)
}

/// The wait before each restart: from the end of one run to the spawn of the next, every run
/// having lasted the time `durations` names for it (zero past its end).
fn waits(backend: &FakeBackend, durations: &[Duration]) -> Vec<u64> {
    let spawns = backend.spawns.lock().clone();
    spawns
        .windows(2)
        .enumerate()
        .map(|(index, pair)| {
            let ran = durations.get(index).copied().unwrap_or_default();
            let wait = (pair[1].1 - pair[0].1)
                .checked_sub(ran)
                .expect("the next run spawned after this one ended");
            u64::try_from(wait.as_millis()).expect("a wait in ms")
        })
        .collect()
}

/// Ends the newest run with `end`, lets the supervisor see it, and answers its observation.
async fn end_newest(
    backend: &FakeBackend,
    supervisor: &WorkloadSupervisor,
    end: WorkloadRunEnd,
) -> WorkloadObservation {
    let newest = Arc::clone(backend.runs.lock().last().expect("a run"));
    newest.end_with(end);
    settle().await;
    tokio::time::sleep(Duration::from_millis(1)).await;
    settle().await;
    supervisor.observe("wl_1")
}

/// Lets every task the supervisor spawned run until it waits on the clock again.
async fn settle() {
    for _ in 0..16 {
        tokio::task::yield_now().await;
    }
}

#[test]
fn a_failed_image_view_probe_publishes_no_workload_fact() {
    let directory = tempfile::tempdir().expect("a directory");
    let mut config = crate::HostConfig::minimum(directory.path().join("workspaces"));
    config.image_store = Some(directory.path().join("images"));
    // A bubblewrap that does not exist: the throwaway image-view run cannot succeed.
    config.bubblewrap = directory.path().join("no-bubblewrap");
    let images = crate::open_images(&config, true);
    assert!(images.is_none(), "the image view was not proved");
    assert_eq!(supervised_fact(true, images.is_some()), None);
    // Neither proof stands in for the other.
    assert_eq!(supervised_fact(false, true), None);
    assert_eq!(supervised_fact(true, true), Some(true));
}

#[tokio::test(start_paused = true)]
async fn a_stop_kills_the_cgroup_only_after_workload_stop_grace_ms() {
    let occupied = FakeRun::new(false);
    stop_run(occupied.as_ref(), WorkloadStop::default())
        .await
        .expect("the stop ends");
    let calls = occupied.calls();
    let grace = Duration::from_millis(WORKLOAD_STOP_GRACE_MS);
    assert_eq!(
        calls.first(),
        Some(&(Call::Term(WorkloadStopSignal::Term), Duration::ZERO)),
        "{calls:?}"
    );
    let kills = calls
        .iter()
        .filter(|(call, _)| *call == Call::Kill)
        .collect::<Vec<_>>();
    assert_eq!(kills.len(), 1, "{calls:?}");
    let killed_at = kills[0].1;
    assert!(
        killed_at >= grace,
        "cgroup.kill at {killed_at:?}, before the grace"
    );
    assert!(
        killed_at < grace + Duration::from_millis(100),
        "cgroup.kill at {killed_at:?}, long after the grace"
    );
    let kill = calls.iter().position(|(call, _)| *call == Call::Kill);
    let emptiness = calls
        .iter()
        .position(|(call, _)| *call == Call::Empty(true));
    let removal = calls.iter().position(|(call, _)| *call == Call::Remove);
    assert!(kill < emptiness, "{calls:?}");
    assert!(
        emptiness < removal,
        "emptiness is observed before the stop ends: {calls:?}"
    );
    assert!(emptiness.is_some() && removal.is_some(), "{calls:?}");
}

#[tokio::test(start_paused = true)]
async fn a_stop_of_a_run_that_leaves_on_sigterm_never_kills() {
    let polite = FakeRun::new(true);
    stop_run(polite.as_ref(), WorkloadStop::default())
        .await
        .expect("the stop ends");
    assert!(
        !polite.calls().iter().any(|(call, _)| *call == Call::Kill),
        "{:?}",
        polite.calls()
    );
}

#[tokio::test(start_paused = true)]
async fn a_relaunch_never_spawns_while_a_cgroup_of_the_workload_exists() {
    let backend = Arc::new(FakeBackend::default());
    backend.cgroups.lock().push("substrate-wl_1-1".to_owned());
    *backend.failing_removals.lock() = u32::MAX;
    let supervisor = WorkloadSupervisor::new(Arc::clone(&backend) as Arc<dyn RunBackend>);
    assert!(
        supervisor.start(&run(2)).await.is_err(),
        "a start is refused"
    );
    supervisor.relaunch(run(2));
    tokio::time::sleep(Duration::from_mins(10)).await;
    settle().await;
    assert!(
        backend.spawns.lock().is_empty(),
        "no spawn while the cgroup exists"
    );
    assert!(backend.clears.lock().len() > 3, "the removal is retried");
}

#[tokio::test(start_paused = true)]
async fn a_relaunch_keeps_observed_null_while_removal_fails() {
    let backend = Arc::new(FakeBackend::default());
    backend.cgroups.lock().push("substrate-wl_1-1".to_owned());
    *backend.failing_removals.lock() = u32::MAX;
    let supervisor = WorkloadSupervisor::new(Arc::clone(&backend) as Arc<dyn RunBackend>);
    supervisor.relaunch(run(2));
    for _ in 0..5 {
        tokio::time::sleep(Duration::from_secs(30)).await;
        settle().await;
        assert_eq!(supervisor.observe("wl_1"), WorkloadObservation::Unknown);
    }
}

#[tokio::test(start_paused = true)]
async fn a_failed_removal_is_retried_after_workload_backoff_base_ms() {
    let backend = Arc::new(FakeBackend::default());
    backend.cgroups.lock().push("substrate-wl_1-1".to_owned());
    *backend.failing_removals.lock() = 1;
    let supervisor = WorkloadSupervisor::new(Arc::clone(&backend) as Arc<dyn RunBackend>);
    let started = Instant::now();
    supervisor.relaunch(run(2));
    settle().await;
    assert_eq!(backend.clears.lock().len(), 1);
    assert!(backend.spawns.lock().is_empty());
    tokio::time::sleep(Duration::from_millis(WORKLOAD_BACKOFF_BASE_MS - 1)).await;
    settle().await;
    assert_eq!(
        backend.clears.lock().len(),
        1,
        "not retried before the back-off"
    );
    tokio::time::sleep(Duration::from_millis(1)).await;
    settle().await;
    let clears = backend.clears.lock().clone();
    assert_eq!(clears.len(), 2);
    assert_eq!(
        clears[1] - started,
        Duration::from_millis(WORKLOAD_BACKOFF_BASE_MS)
    );
    let spawns = backend.spawns.lock().clone();
    assert_eq!(spawns.len(), 1);
    assert_eq!(spawns[0].0, 2);
    assert!(matches!(
        supervisor.observe("wl_1"),
        WorkloadObservation::Running { run: 2, .. }
    ));
}

#[tokio::test(start_paused = true)]
async fn a_run_that_ends_is_observed_ended_with_its_cgroup_removed() {
    let backend = Arc::new(FakeBackend::default());
    let supervisor = WorkloadSupervisor::new(Arc::clone(&backend) as Arc<dyn RunBackend>);
    supervisor.start(&run(1)).await.expect("the run starts");
    assert!(matches!(
        supervisor.observe("wl_1"),
        WorkloadObservation::Running { run: 1, .. }
    ));
    let fake = Arc::clone(&backend.runs.lock()[0]);
    fake.exit(3);
    tokio::time::sleep(Duration::from_millis(50)).await;
    settle().await;
    assert_eq!(
        supervisor.observe("wl_1"),
        WorkloadObservation::Ended {
            run: 1,
            end: WorkloadRunEnd {
                code: Some(3),
                signal: None,
                limit: false
            }
        }
    );
    assert!(fake.calls().iter().any(|(call, _)| *call == Call::Remove));
}

#[tokio::test(start_paused = true)]
async fn a_stopped_run_is_observed_stopped_and_not_ended() {
    let backend = Arc::new(FakeBackend::default());
    let supervisor = WorkloadSupervisor::new(Arc::clone(&backend) as Arc<dyn RunBackend>);
    supervisor.start(&run(1)).await.expect("the run starts");
    let end = supervisor
        .stop("wl_1", WorkloadStop::default())
        .await
        .expect("the stop ends");
    assert_eq!(end.map(|end| end.code), Some(Some(143)));
    tokio::time::sleep(Duration::from_millis(50)).await;
    settle().await;
    assert_eq!(supervisor.observe("wl_1"), WorkloadObservation::Stopped);
    assert_eq!(
        supervisor
            .stop("wl_1", WorkloadStop::default())
            .await
            .expect("a second stop"),
        None
    );
}

// ---------------------------------------------------------------------------------------------
// Restart by policy (ADR 0056 decision 5, bundle `0.34.0`), on tokio's paused clock.
// ---------------------------------------------------------------------------------------------

/// Under `on-failure`, an end at `memory.max` is a failure whatever its status: a wait, then a
/// new run, and between the two the supervisor observes the back-off.
#[tokio::test(start_paused = true)]
async fn an_end_at_memory_max_is_a_failure_under_on_failure() {
    let (backend, supervisor) = supervised();
    supervisor
        .start(&run_under(1, "on-failure"))
        .await
        .expect("the run starts");
    let at_limit = WorkloadRunEnd {
        code: Some(0),
        signal: None,
        limit: true,
    };
    let observed = end_newest(&backend, &supervisor, at_limit.clone()).await;
    assert_eq!(
        observed,
        WorkloadObservation::Backoff {
            run: 1,
            end: at_limit,
            delay_ms: WORKLOAD_BACKOFF_BASE_MS,
        }
    );
    assert_eq!(backend.spawns.lock().len(), 1, "no run before the wait");
    tokio::time::sleep(Duration::from_millis(WORKLOAD_BACKOFF_BASE_MS)).await;
    settle().await;
    let spawns = backend.spawns.lock().clone();
    assert_eq!(
        spawns.iter().map(|(run, _)| *run).collect::<Vec<_>>(),
        [1, 2]
    );
    assert!(matches!(
        supervisor.observe("wl_1"),
        WorkloadObservation::Running { run: 2, .. }
    ));
}

/// Under `on-failure` status 0 ends the workload; under `always` it is restarted.
#[tokio::test(start_paused = true)]
async fn an_exit_0_ends_under_on_failure_and_restarts_under_always() {
    let (backend, supervisor) = supervised();
    supervisor
        .start(&run_under(1, "on-failure"))
        .await
        .expect("the run starts");
    let observed = end_newest(&backend, &supervisor, status(0)).await;
    assert_eq!(
        observed,
        WorkloadObservation::Ended {
            run: 1,
            end: status(0)
        }
    );
    tokio::time::sleep(Duration::from_mins(1)).await;
    settle().await;
    assert_eq!(backend.spawns.lock().len(), 1);

    let (backend, supervisor) = supervised();
    supervisor
        .start(&run_under(1, "always"))
        .await
        .expect("the run starts");
    let observed = end_newest(&backend, &supervisor, status(0)).await;
    assert!(
        matches!(observed, WorkloadObservation::Backoff { run: 1, .. }),
        "{observed:?}"
    );
    tokio::time::sleep(Duration::from_millis(WORKLOAD_BACKOFF_BASE_MS)).await;
    settle().await;
    assert_eq!(backend.spawns.lock().len(), 2);
}

/// A stop during the back-off ends it: no run follows, and the stop signals no one.
#[tokio::test(start_paused = true)]
async fn a_stop_in_the_backoff_starts_nothing() {
    let (backend, supervisor) = supervised();
    supervisor
        .start(&run_under(1, "always"))
        .await
        .expect("the run starts");
    end_newest(&backend, &supervisor, status(1)).await;
    assert_eq!(
        supervisor
            .stop("wl_1", WorkloadStop::default())
            .await
            .expect("the stop ends"),
        None
    );
    assert_eq!(supervisor.observe("wl_1"), WorkloadObservation::Stopped);
    tokio::time::sleep(Duration::from_mins(5)).await;
    settle().await;
    assert_eq!(backend.spawns.lock().len(), 1);
    assert_eq!(supervisor.observe("wl_1"), WorkloadObservation::Stopped);
}

#[tokio::test(start_paused = true)]
async fn the_backoff_doubles_from_1000_ms_to_60000_ms() {
    let (backend, supervisor) = supervised();
    *backend.ends_after.lock() = Some((Duration::ZERO, status(3)));
    supervisor
        .start(&run_under(1, "on-failure"))
        .await
        .expect("the run starts");
    // Waits of 183 s in all bring the ninth run; 30 s more is short of its own wait.
    tokio::time::sleep(Duration::from_secs(183 + 30)).await;
    settle().await;
    assert_eq!(
        waits(&backend, &[])[..8],
        [1_000, 2_000, 4_000, 8_000, 16_000, 32_000, 60_000, 60_000]
    );
}

/// Three failed ends, then a run of `ran`, then a failed end: the wait after that end.
async fn wait_after_three_ends_and_a_run_of(ran: Duration) -> u64 {
    let (backend, supervisor) = supervised();
    for _ in 0..3 {
        backend
            .scripted
            .lock()
            .push_back((Duration::ZERO, status(1)));
    }
    backend.scripted.lock().push_back((ran, status(1)));
    supervisor
        .start(&run_under(1, "on-failure"))
        .await
        .expect("the run starts");
    tokio::time::sleep(Duration::from_secs(7) + ran + Duration::from_mins(1)).await;
    settle().await;
    let durations = [Duration::ZERO, Duration::ZERO, Duration::ZERO, ran];
    let waits = waits(&backend, &durations);
    assert_eq!(waits[..3], [1_000, 2_000, 4_000]);
    waits[3]
}

#[tokio::test(start_paused = true)]
async fn a_run_of_workload_stable_ms_resets_the_backoff() {
    assert_eq!(WORKLOAD_STABLE_MS, 30_000);
    assert_eq!(
        wait_after_three_ends_and_a_run_of(Duration::from_millis(WORKLOAD_STABLE_MS)).await,
        1_000
    );
}

#[tokio::test(start_paused = true)]
async fn a_run_short_of_workload_stable_ms_keeps_the_backoff() {
    assert_eq!(
        wait_after_three_ends_and_a_run_of(Duration::from_millis(WORKLOAD_STABLE_MS - 1)).await,
        8_000
    );
}

/// Drives `supervisor` through `ends` consecutive failed ends of runs that start one after
/// another, answering the observation after each end.
async fn consecutive_ends(
    backend: &FakeBackend,
    supervisor: &WorkloadSupervisor,
    ends: u32,
) -> Vec<WorkloadObservation> {
    let mut observed = Vec::new();
    for index in 0..ends {
        assert_eq!(
            backend.spawns.lock().len(),
            usize::try_from(index + 1).expect("a count"),
            "one run per end so far"
        );
        let observation = end_newest(backend, supervisor, status(1)).await;
        if let WorkloadObservation::Backoff { delay_ms, .. } = observation {
            tokio::time::sleep(Duration::from_millis(delay_ms)).await;
            settle().await;
        }
        observed.push(observation);
    }
    observed
}

#[tokio::test(start_paused = true)]
async fn the_99th_consecutive_end_backs_off_and_the_100th_fails() {
    assert_eq!(MAX_WORKLOAD_CONSECUTIVE_RESTARTS, 100);
    let (backend, supervisor) = supervised();
    supervisor
        .start(&run_under(1, "always"))
        .await
        .expect("the run starts");
    let observed = consecutive_ends(&backend, &supervisor, 100).await;
    assert!(
        matches!(
            observed[98],
            WorkloadObservation::Backoff {
                run: 99,
                delay_ms: WORKLOAD_BACKOFF_MAX_MS,
                ..
            }
        ),
        "{:?}",
        observed[98]
    );
    assert_eq!(
        observed[99],
        WorkloadObservation::Exhausted {
            run: 100,
            end: status(1)
        }
    );
    assert_eq!(supervisor.observe("wl_1"), observed[99]);
}

#[tokio::test(start_paused = true)]
async fn no_spawn_follows_the_100th_consecutive_end() {
    let (backend, supervisor) = supervised();
    supervisor
        .start(&run_under(1, "always"))
        .await
        .expect("the run starts");
    consecutive_ends(&backend, &supervisor, 100).await;
    assert_eq!(backend.spawns.lock().len(), 100);
    tokio::time::sleep(Duration::from_mins(1)).await;
    settle().await;
    assert_eq!(backend.spawns.lock().len(), 100);
    assert!(
        backend.cgroups.lock().is_empty(),
        "the last run's cgroup is removed"
    );
}

#[tokio::test(start_paused = true)]
async fn a_start_after_the_bound_resets_its_backoff() {
    let (backend, supervisor) = supervised();
    supervisor
        .start(&run_under(1, "always"))
        .await
        .expect("the run starts");
    consecutive_ends(&backend, &supervisor, 100).await;
    supervisor
        .start(&run_under(101, "always"))
        .await
        .expect("a start after the bound");
    let ended_at = Instant::now();
    let observed = end_newest(&backend, &supervisor, status(1)).await;
    assert!(
        matches!(
            observed,
            WorkloadObservation::Backoff {
                run: 101,
                delay_ms: WORKLOAD_BACKOFF_BASE_MS,
                ..
            }
        ),
        "{observed:?}"
    );
    tokio::time::sleep(Duration::from_millis(WORKLOAD_BACKOFF_BASE_MS)).await;
    settle().await;
    let spawns = backend.spawns.lock().clone();
    assert_eq!(spawns.len(), 102);
    assert_eq!(spawns[101].0, 102);
    assert_eq!(
        spawns[101].1 - ended_at,
        Duration::from_millis(WORKLOAD_BACKOFF_BASE_MS)
    );
}

#[test]
fn the_workload_ring_keeps_its_last_max_workload_log_bytes() {
    let mut ring = WorkloadLog::default();
    let line = vec![b'x'; 1_023];
    let total = 9 * 1024 * 1024 / 1_024;
    for index in 0..total {
        let mut text = format!("{index:08}").into_bytes();
        text.extend_from_slice(&line[8..]);
        ring.push(WorkloadLogStream::Stdout, 1, &text);
    }
    // 9 MiB of 1,023-byte lines were written; the ring keeps the newest 8 MiB of them.
    assert!(ring.kept_bytes() <= MAX_WORKLOAD_LOG_BYTES);
    assert!(ring.kept_bytes() > MAX_WORKLOAD_LOG_BYTES - 1_023);
    let (lines, discarded) = ring.read(u64::MAX);
    let kept = lines.len();
    assert_eq!(
        lines.last().map(|line| line.text[..8].to_owned()),
        Some(format!("{:08}", total - 1))
    );
    assert_eq!(
        lines.first().map(|line| line.text[..8].to_owned()),
        Some(format!("{:08}", total - kept))
    );
    assert_eq!(discarded, (total - kept) as u64 * 1_023);
}

#[test]
fn a_workload_log_line_is_cut_at_16_kib() {
    let mut ring = WorkloadLog::default();
    ring.push(WorkloadLogStream::Stderr, 2, &vec![b'y'; 20 * 1024]);
    ring.push(WorkloadLogStream::Stdout, 2, b"short");
    let (lines, _) = ring.read(u64::MAX);
    assert_eq!(lines[0].text.len(), MAX_WORKLOAD_LOG_LINE_BYTES);
    assert_eq!(MAX_WORKLOAD_LOG_LINE_BYTES, 16 * 1024);
    assert!(lines[0].truncated);
    assert_eq!(lines[0].stream, WorkloadLogStream::Stderr);
    assert_eq!(lines[1].text, "short");
    assert!(!lines[1].truncated);
}

#[test]
fn a_read_answers_the_newest_lines_within_its_bound() {
    let mut ring = WorkloadLog::default();
    for index in 0..10 {
        ring.push(
            WorkloadLogStream::Stdout,
            1,
            format!("line {index}").as_bytes(),
        );
    }
    let (lines, left) = ring.read(12);
    assert_eq!(
        lines
            .iter()
            .map(|line| line.text.as_str())
            .collect::<Vec<_>>(),
        ["line 8", "line 9"]
    );
    assert_eq!(left, 8 * 6);
}

/// Decision 6: a run's argv is the exec's, every floor flag included, with no workspace bound,
/// the program started in `/` and the spec's environment set.
#[test]
fn a_workload_run_carries_every_floor_flag_of_the_exec_command() {
    use std::os::fd::AsRawFd as _;
    let directory = tempfile::tempdir().expect("a directory");
    let capability = substrate_wire::CapabilitySnapshot {
        snapshot: format!("sha256:{}", "7".repeat(64)),
        driver: substrate_wire::HostDriverKind::Host,
        driver_version: "test".to_owned(),
        config_generation: 1,
        probed_at: chrono::Utc::now(),
        valid_until: None,
        facts: substrate_wire::CapabilityFacts::default(),
        withheld: Vec::new(),
    };
    let runtime = crate::process::ProcessRuntime::new(
        crate::HostConfig::minimum(directory.path()),
        capability,
    )
    .expect("a runtime");
    let input = crate::process::workload_run::exec_input(&run(7)).expect("the run's input");
    let sync = std::fs::File::open("/dev/null").expect("a barrier descriptor");
    let (command, seccomp) = runtime
        .workload_command(&input, sync.as_raw_fd(), None, None, None, None)
        .expect("the run's argv builds");
    let argv = command
        .as_std()
        .get_args()
        .map(|part| part.to_string_lossy().into_owned())
        .collect::<Vec<_>>();
    for flag in crate::process::USER_NAMESPACE_ARGV.into_iter().chain([
        "--unshare-ipc",
        "--unshare-pid",
        "--unshare-net",
        "--unshare-uts",
        "--new-session",
        "--die-with-parent",
        "--clearenv",
    ]) {
        assert!(argv.iter().any(|part| part == flag), "{flag} in {argv:?}");
    }
    let window = |want: &[&str]| {
        argv.windows(want.len())
            .any(|candidate| candidate.iter().zip(want).all(|(part, want)| part == want))
    };
    assert!(window(&["--seccomp", &seccomp.as_raw_fd().to_string()]));
    assert!(window(&["--chdir", "/"]));
    assert!(window(&["--setenv", "GREETING", "hi"]));
    assert!(!argv.iter().any(|part| part == "/workspace"), "{argv:?}");
    assert!(!argv.iter().any(|part| part == "--uid"), "{argv:?}");
    assert!(argv.ends_with(&[
        "/bin/probe".to_owned(),
        "say".to_owned(),
        "hello".to_owned()
    ]));
}

/// Decision 6: `cpu.max` is the rate `cpu_millicores` names per 100 ms period.
#[test]
fn a_workload_cpu_rate_is_its_millicores_per_period() {
    use crate::process::workload_run::{cgroup_name, cpu_quota};
    assert_eq!(cpu_quota(500), 50_000);
    assert_eq!(cpu_quota(2_000), 200_000);
    assert_eq!(cpu_quota(1), 1_000);
    assert_eq!(cgroup_name("wl_1", 3), "substrate-wl_1-3");
}

mod adversary;
