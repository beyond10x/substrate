//! Adversarial cases of the supervisor's restart by policy (bundle `0.34.0`).

use super::*;

/// A backend whose second spawn creates the run's cgroup, as the host's does before its
/// process, and then waits for the case to let it finish.
#[derive(Default)]
struct GatedBackend {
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
        let fake = FakeRun::in_cgroup(true, Some((Arc::clone(&self.cgroups), name)));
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
    assert_eq!(supervisor.stop("wl_1").await.expect("the stop"), None);
    let started = supervisor.start(&run_under(2, "always")).await;
    backend.gate.notify_one();
    settle().await;
    assert!(
        started.is_ok(),
        "the start after the stop was refused: {:?}",
        started.as_ref().err().map(|error| error.code)
    );
}
