//! Adversarial cases of the supervisor's restart by policy (bundle `0.34.0`).

use super::*;

/// A backend whose second spawn creates the run's cgroup, as the host's does before its
/// process, and then waits for the case to let it finish.
#[derive(Default)]
struct GatedBackend {
    /// Whether a run holds on its stop signal, so only `cgroup.kill` ends it.
    holds_on_term: bool,
    cgroups: Arc<Mutex<Vec<String>>>,
    runs: Mutex<Vec<Arc<FakeRun>>>,
    spawns: Mutex<u32>,
    entered: tokio::sync::Notify,
    gate: tokio::sync::Notify,
}

#[async_trait]
impl RunBackend for GatedBackend {
    fn cgroups(&self, _id: &str) -> Result<Vec<String>, DriverError> {
        Ok(self.cgroups.lock().clone())
    }

    async fn clear(&self, _id: &str) -> Result<(), DriverError> {
        self.cgroups.lock().clear();
        Ok(())
    }

    async fn spawn(
        &self,
        run: &WorkloadRun,
        _log: Arc<Mutex<WorkloadLog>>,
    ) -> Result<super::super::Spawned, DriverError> {
        let name = format!("substrate-{}-{}", run.id, run.run);
        self.cgroups.lock().push(name.clone());
        let nth = {
            let mut spawns = self.spawns.lock();
            *spawns += 1;
            *spawns
        };
        if nth == 2 {
            self.entered.notify_one();
            self.gate.notified().await;
        }
        let fake = FakeRun::in_cgroup(!self.holds_on_term, Some((Arc::clone(&self.cgroups), name)));
        self.runs.lock().push(Arc::clone(&fake));
        Ok(fake)
    }
}

/// The restart route is the driver's stop, then its start (decision 5). When it comes while
/// the policy's spawn of the next run is under way, the stop supersedes that spawn, so the
/// start that follows must start a run, not be refused for the superseded run's cgroup.
#[tokio::test(start_paused = true)]
async fn adversary_a_stop_and_start_during_a_policy_spawn_starts_a_run() {
    let backend = Arc::new(GatedBackend::default());
    let supervisor = WorkloadSupervisor::new(Arc::clone(&backend) as Arc<dyn RunBackend>);
    supervisor
        .start(&run_under(1, "always"))
        .await
        .expect("run 1 starts");
    let first = Arc::clone(backend.runs.lock().last().expect("run 1"));
    first.exit(1);
    tokio::time::timeout(Duration::from_secs(5), backend.entered.notified())
        .await
        .expect("the policy's spawn of run 2 began after its back-off");
    assert_eq!(
        supervisor
            .stop("wl_1", substrate_wire::WorkloadStop::default())
            .await
            .expect("the stop"),
        None
    );
    let started = supervisor.start(&run_under(2, "always")).await;
    backend.gate.notify_one();
    settle().await;
    assert!(
        started.is_ok(),
        "the start after the stop was refused: {:?}",
        started.as_ref().err().map(|error| error.code)
    );
}

/// The stop of a run whose spawn a stop overtook (story `workload-spec-names-its-user-and-stop`
/// § 2 item 9): the restart's spawn finishes after the stop owned the workload, so its run is
/// stopped at once, and by the signal and the grace its spec names, not the defaults.
#[tokio::test(start_paused = true)]
async fn an_overtaken_run_stops_by_the_spec() {
    let backend = Arc::new(GatedBackend {
        holds_on_term: true,
        ..GatedBackend::default()
    });
    let supervisor = WorkloadSupervisor::new(Arc::clone(&backend) as Arc<dyn RunBackend>);
    let mut first = run_under(1, "always");
    first.spec.stop = Some(substrate_wire::WorkloadStopSpec {
        signal: Some(WorkloadStopSignal::Int),
        grace_ms: Some(200),
    });
    let stop = first.spec.stop_or_default();
    supervisor.start(&first).await.expect("run 1 starts");
    let ending = Arc::clone(backend.runs.lock().last().expect("run 1"));
    ending.exit(1);
    tokio::time::timeout(Duration::from_secs(5), backend.entered.notified())
        .await
        .expect("the policy's spawn of run 2 began after its back-off");
    // A stop with the defaults: what the overtaken run is stopped by is its own spec's.
    assert_eq!(
        supervisor
            .stop("wl_1", substrate_wire::WorkloadStop::default())
            .await
            .expect("the stop"),
        None
    );
    backend.gate.notify_one();
    tokio::time::sleep(Duration::from_secs(1)).await;
    settle().await;
    assert_eq!(backend.runs.lock().len(), 2);
    let overtaken = Arc::clone(backend.runs.lock().last().expect("run 2"));
    let calls = overtaken.calls();
    assert_eq!(
        calls.first(),
        Some(&(Call::Term(stop.signal), Duration::ZERO)),
        "{calls:?}"
    );
    assert_eq!(stop.signal, WorkloadStopSignal::Int);
    let Some(&(_, killed_at)) = calls.iter().find(|(call, _)| *call == Call::Kill) else {
        panic!("no cgroup.kill: {calls:?}");
    };
    assert!(
        killed_at >= Duration::from_millis(200) && killed_at < Duration::from_millis(300),
        "cgroup.kill at {killed_at:?}, and the spec's grace is 200 ms: {calls:?}"
    );
    assert!(
        calls.iter().any(|(call, _)| *call == Call::Remove),
        "{calls:?}"
    );
}
