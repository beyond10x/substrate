//! The workload supervisor's own cases (ADR 0056 decisions 1, 5, 6, 8 and 9): the stop grace,
//! the relaunch after a daemon restart and the ring, on tokio's paused clock and on in-memory
//! fakes of a run's cgroup, each well under a second of wall time.
#![cfg(target_os = "linux")]

use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use parking_lot::Mutex;
use substrate_wire::{
    AppliedNetwork, ImageRef, WORKLOAD_BACKOFF_BASE_MS, WORKLOAD_STOP_GRACE_MS, WorkloadApplied,
    WorkloadLogStream,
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
    Term,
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
}

impl FakeRun {
    fn new(leaves_on_term: bool) -> Arc<Self> {
        Arc::new(Self {
            started: Instant::now(),
            calls: Mutex::new(Vec::new()),
            leaves_on_term,
            empty: Mutex::new(false),
            end: tokio::sync::watch::channel(None).0,
        })
    }

    fn record(&self, call: Call) {
        self.calls.lock().push((call, self.started.elapsed()));
    }

    fn calls(&self) -> Vec<(Call, Duration)> {
        self.calls.lock().clone()
    }

    fn exit(&self, code: i32) {
        *self.empty.lock() = true;
        self.end.send_replace(Some(WorkloadRunEnd {
            code: Some(code),
            signal: None,
            limit: false,
        }));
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
        }
    }

    fn terminate(&self) -> Result<(), DriverError> {
        self.record(Call::Term);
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
    cgroups: Mutex<Vec<String>>,
    /// How many removals fail before one succeeds; `u32::MAX` never succeeds.
    failing_removals: Mutex<u32>,
    clears: Mutex<Vec<Instant>>,
    spawns: Mutex<Vec<(u64, Instant)>>,
    runs: Mutex<Vec<Arc<FakeRun>>>,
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
        let fake = FakeRun::new(true);
        self.runs.lock().push(Arc::clone(&fake));
        self.cgroups
            .lock()
            .push(format!("substrate-{}-{}", run.id, run.run));
        Ok(fake)
    }
}

fn run(number: u64) -> WorkloadRun {
    WorkloadRun {
        id: "wl_1".to_owned(),
        run: number,
        spec: serde_json::from_value(serde_json::json!({
            "name": "web",
            "image": {"digest": format!("sha256:{}", "a".repeat(64))},
            "argv": ["/bin/probe", "say", "hello"],
            "env": {"GREETING": "hi"},
            "restart": "never",
            "limits": {"processes": 16, "memory_bytes": 67_108_864, "cpu_millicores": 500},
            "labels": {}
        }))
        .expect("the story's spec"),
        capability_snapshot: format!("sha256:{}", "7".repeat(64)),
    }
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
    stop_run(
        occupied.as_ref(),
        Duration::from_millis(WORKLOAD_STOP_GRACE_MS),
    )
    .await
    .expect("the stop ends");
    let calls = occupied.calls();
    let grace = Duration::from_millis(WORKLOAD_STOP_GRACE_MS);
    assert_eq!(
        calls.first(),
        Some(&(Call::Term, Duration::ZERO)),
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
    stop_run(
        polite.as_ref(),
        Duration::from_millis(WORKLOAD_STOP_GRACE_MS),
    )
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
    let end = supervisor.stop("wl_1").await.expect("the stop ends");
    assert_eq!(end.map(|end| end.code), Some(Some(143)));
    tokio::time::sleep(Duration::from_millis(50)).await;
    settle().await;
    assert_eq!(supervisor.observe("wl_1"), WorkloadObservation::Stopped);
    assert_eq!(supervisor.stop("wl_1").await.expect("a second stop"), None);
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
        .workload_command(&input, sync.as_raw_fd(), None, None, None)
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
