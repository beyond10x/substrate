//! Workloads (ADR 0056): the driver half of a long-lived, confined run of one program from one
//! image, beside `host_process`. The daemon reaches it through the `Driver` trait only
//! (invariant 4).
//!
//! **Confinement is exactly an exec's** (decision 6). A run is built by the exec's `command` with
//! the image view of ADR 0055, in its own cgroup named from the workload id and the run counter,
//! `substrate-<id>-<run>`, with `pids.max`, `memory.max`, `memory.swap.max` 0 and a `cpu.max`
//! rate from `cpu_millicores` (`ProcessRuntime::spawn_workload`).
//!
//! The daemon owns the record, the desired state and the counters; this module owns the runs,
//! their cgroups and the ring of each workload, and answers what it observes. A stop signals the
//! cgroup with `SIGTERM`, waits [`substrate_wire::WORKLOAD_STOP_GRACE_MS`], kills it with
//! `cgroup.kill`, observes it empty and removes it ([`stop_run`]). A relaunch after a daemon
//! restart (decision 8) never spawns while a cgroup of the workload exists: it retries the
//! removal with the back-off of decision 5 until it succeeds ([`WorkloadSupervisor::relaunch`]).
//!
//! **A workload does not survive its daemon.** Its run is `kill_on_drop` and
//! `--die-with-parent`, as an exec's is; the cgroup it leaves is removed by the next daemon's
//! reconcile before anything is spawned again.

mod log;
#[cfg(test)]
mod tests;

use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use parking_lot::Mutex;
use substrate_wire::{
    WORKLOAD_STOP_GRACE_MS, WorkloadApplied, WorkloadDeployInput, WorkloadLogLine,
    workload_backoff_ms,
};

pub(crate) use log::WorkloadLog;

use crate::DriverError;

/// How often a stop or an end asks whether the cgroup is empty.
const EMPTY_POLL: Duration = Duration::from_millis(10);
/// How long a cgroup may take to empty after `cgroup.kill` before the stop is a failure.
const KILL_SETTLE: Duration = Duration::from_secs(10);
/// How long a stop waits for the run's end to be read once its cgroup is gone.
const END_SETTLE: Duration = Duration::from_secs(2);

/// A start naming a workload while a cgroup of it exists (decision 8): nothing is spawned.
pub const CGROUP_PRESENT: &str = "workload.cgroup-present";

/// The fact `workload.supervised` (decision 1): published only where the exec confinement floor
/// and a throwaway image-view run were both proved, never from configuration.
#[must_use]
pub const fn supervised_fact(exec_floor_proved: bool, image_view_proved: bool) -> Option<bool> {
    if exec_floor_proved && image_view_proved {
        Some(true)
    } else {
        None
    }
}

/// One run the daemon asks for: the workload, its run counter and its stored spec, `env`
/// included.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WorkloadRun {
    pub id: String,
    pub run: u64,
    pub spec: WorkloadDeployInput,
    /// The snapshot the daemon admitted the deploy against, which the applied record names.
    pub capability_snapshot: String,
}

/// How a run ended: its exit status or the signal that ended it, and whether it ended at
/// `memory.max` or `pids.max`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct WorkloadRunEnd {
    pub code: Option<i32>,
    pub signal: Option<String>,
    pub limit: bool,
}

/// What the supervisor knows of a workload.
#[derive(Debug, Clone, PartialEq)]
pub enum WorkloadObservation {
    /// No run and nothing pending: a workload this daemon never ran, or one it forgot.
    Absent,
    /// A relaunch waits for the removal of a cgroup of the workload: nothing is known of a run.
    Unknown,
    Running {
        run: u64,
        applied: WorkloadApplied,
    },
    /// The run ended on its own; its cgroup was removed.
    Ended {
        run: u64,
        end: WorkloadRunEnd,
    },
    /// A stop ended the run; its cgroup was observed empty and removed.
    Stopped,
    /// A relaunch's spawn was refused, with the refusal.
    Failed {
        run: u64,
        code: &'static str,
        message: String,
    },
}

/// The cgroup and the process tree of one run, as the supervisor drives them.
#[async_trait]
pub(crate) trait RunControl: Send + Sync {
    fn applied(&self) -> WorkloadApplied;
    /// `SIGTERM` to every member of the run's cgroup.
    fn terminate(&self) -> Result<(), DriverError>;
    /// `cgroup.kill`.
    fn kill(&self) -> Result<(), DriverError>;
    fn is_empty(&self) -> Result<bool, DriverError>;
    /// Removes the empty cgroup and releases what the run held: its image, its apertures.
    fn remove(&self) -> Result<(), DriverError>;
    /// Resolves once the run's leader was reaped and its output drained.
    async fn ended(&self) -> WorkloadRunEnd;
}

pub(crate) type Spawned = Arc<dyn RunControl>;

/// Where runs come from: the host driver's process runtime, or a case's fake.
#[async_trait]
pub(crate) trait RunBackend: Send + Sync + 'static {
    /// The names of the cgroups of workload `id` that exist beneath the configured root.
    fn cgroups(&self, id: &str) -> Result<Vec<String>, DriverError>;
    /// One attempt: `cgroup.kill` every cgroup of `id`, observe it empty and remove it.
    async fn clear(&self, id: &str) -> Result<(), DriverError>;
    /// Spawns `run`, its output appended to `log`.
    async fn spawn(
        &self,
        run: &WorkloadRun,
        log: Arc<Mutex<WorkloadLog>>,
    ) -> Result<Spawned, DriverError>;
}

/// The stop of decision 5: `SIGTERM`, then up to `grace` for the cgroup to empty, then
/// `cgroup.kill`, then the emptiness observed, then the removal.
pub(crate) async fn stop_run(run: &dyn RunControl, grace: Duration) -> Result<(), DriverError> {
    run.terminate()?;
    let deadline = tokio::time::Instant::now() + grace;
    let mut empty = run.is_empty()?;
    while !empty && tokio::time::Instant::now() < deadline {
        tokio::time::sleep(EMPTY_POLL.min(deadline - tokio::time::Instant::now())).await;
        empty = run.is_empty()?;
    }
    if !empty {
        run.kill()?;
        wait_empty(run).await?;
    }
    run.remove()
}

/// Up to [`KILL_SETTLE`] for a killed cgroup to empty.
async fn wait_empty(run: &dyn RunControl) -> Result<(), DriverError> {
    let deadline = tokio::time::Instant::now() + KILL_SETTLE;
    loop {
        if run.is_empty()? {
            return Ok(());
        }
        if tokio::time::Instant::now() >= deadline {
            return Err(DriverError::failed(
                "workload.cgroup-not-empty",
                "The workload's cgroup was not observed empty after cgroup.kill.",
            ));
        }
        tokio::time::sleep(EMPTY_POLL).await;
    }
}

struct Current {
    run: u64,
    control: Spawned,
    stopping: bool,
}

#[derive(Default)]
struct Entry {
    log: Arc<Mutex<WorkloadLog>>,
    current: Option<Current>,
    observation: Option<WorkloadObservation>,
    /// Bumped by every start, relaunch and forget, so a task of an earlier one writes nothing.
    generation: u64,
}

/// The runs of every workload of this driver.
pub struct WorkloadSupervisor {
    backend: Arc<dyn RunBackend>,
    entries: Arc<Mutex<HashMap<String, Entry>>>,
}

impl std::fmt::Debug for WorkloadSupervisor {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("WorkloadSupervisor")
            .field("workloads", &self.entries.lock().len())
            .finish_non_exhaustive()
    }
}

impl WorkloadSupervisor {
    pub(crate) fn new(backend: Arc<dyn RunBackend>) -> Self {
        Self {
            backend,
            entries: Arc::default(),
        }
    }

    /// Starts `run` now. Refused, with nothing spawned, while a cgroup of the workload exists.
    pub(crate) async fn start(&self, run: &WorkloadRun) -> Result<WorkloadApplied, DriverError> {
        let generation = {
            let mut entries = self.entries.lock();
            let entry = entries.entry(run.id.clone()).or_default();
            entry.generation += 1;
            entry.generation
        };
        launch(&self.backend, &self.entries, run, generation).await
    }

    /// Relaunches `run` after a daemon restart (decision 8): the removal of every cgroup of the
    /// workload is retried with the back-off until it succeeds, and only then is the run
    /// spawned. Meanwhile the observation is [`WorkloadObservation::Unknown`].
    pub(crate) fn relaunch(&self, run: WorkloadRun) {
        let generation = {
            let mut entries = self.entries.lock();
            let entry = entries.entry(run.id.clone()).or_default();
            entry.generation += 1;
            entry.observation = Some(WorkloadObservation::Unknown);
            entry.generation
        };
        let backend = Arc::clone(&self.backend);
        let entries = Arc::clone(&self.entries);
        tokio::spawn(async move {
            let mut failures = 0_u32;
            while let Err(error) = backend.clear(&run.id).await {
                tracing::warn!(workload = %run.id, code = error.code, "workload cgroup removal");
                tokio::time::sleep(Duration::from_millis(workload_backoff_ms(failures))).await;
                failures = failures.saturating_add(1);
                if !current_generation(&entries, &run.id, generation) {
                    return;
                }
            }
            // A stop or a forget since the relaunch began owns the workload now.
            if !current_generation(&entries, &run.id, generation) {
                return;
            }
            if let Err(error) = launch(&backend, &entries, &run, generation).await
                && current_generation(&entries, &run.id, generation)
                && let Some(entry) = entries.lock().get_mut(&run.id)
            {
                entry.observation = Some(WorkloadObservation::Failed {
                    run: run.run,
                    code: error.code,
                    message: error.message,
                });
            }
        });
    }

    /// Stops the workload's run, if one runs, and answers how it ended.
    pub(crate) async fn stop(&self, id: &str) -> Result<Option<WorkloadRunEnd>, DriverError> {
        let control = {
            let mut entries = self.entries.lock();
            let Some(entry) = entries.get_mut(id) else {
                return Ok(None);
            };
            entry.generation += 1;
            if let Some(current) = entry.current.as_mut() {
                current.stopping = true;
                Arc::clone(&current.control)
            } else {
                entry.observation = Some(WorkloadObservation::Stopped);
                return Ok(None);
            }
        };
        stop_run(
            control.as_ref(),
            Duration::from_millis(WORKLOAD_STOP_GRACE_MS),
        )
        .await?;
        let end = tokio::time::timeout(END_SETTLE, control.ended())
            .await
            .unwrap_or_default();
        if let Some(entry) = self.entries.lock().get_mut(id) {
            entry.current = None;
            entry.observation = Some(WorkloadObservation::Stopped);
        }
        Ok(Some(end))
    }

    /// One removal attempt of every cgroup of the workload.
    pub(crate) async fn clear(&self, id: &str) -> Result<(), DriverError> {
        self.backend.clear(id).await
    }

    /// Whether a cgroup of the workload exists.
    pub(crate) fn cgroup_exists(&self, id: &str) -> bool {
        self.backend
            .cgroups(id)
            .map_or(true, |cgroups| !cgroups.is_empty())
    }

    pub(crate) fn observe(&self, id: &str) -> WorkloadObservation {
        self.entries
            .lock()
            .get(id)
            .and_then(|entry| entry.observation.clone())
            .unwrap_or(WorkloadObservation::Absent)
    }

    /// The newest lines of the workload's ring within `max_bytes`, and the bytes left out.
    pub(crate) fn logs(&self, id: &str, max_bytes: u64) -> (Vec<WorkloadLogLine>, u64) {
        self.entries
            .lock()
            .get(id)
            .map_or((Vec::new(), 0), |entry| entry.log.lock().read(max_bytes))
    }

    /// Ends the workload's ring; a task of an earlier start writes nothing after it.
    pub(crate) fn forget(&self, id: &str) {
        self.entries.lock().remove(id);
    }
}

fn current_generation(entries: &Mutex<HashMap<String, Entry>>, id: &str, generation: u64) -> bool {
    entries
        .lock()
        .get(id)
        .is_some_and(|entry| entry.generation == generation)
}

/// Spawns `run` where no cgroup of its workload exists, records it running and watches its end.
async fn launch(
    backend: &Arc<dyn RunBackend>,
    entries: &Arc<Mutex<HashMap<String, Entry>>>,
    run: &WorkloadRun,
    generation: u64,
) -> Result<WorkloadApplied, DriverError> {
    if !backend.cgroups(&run.id)?.is_empty() {
        return Err(DriverError::failed(
            CGROUP_PRESENT,
            "A cgroup of the workload exists, so no run of it is spawned.",
        ));
    }
    let log = Arc::clone(&entries.lock().entry(run.id.clone()).or_default().log);
    let control = backend.spawn(run, log).await?;
    let applied = control.applied();
    {
        let mut guard = entries.lock();
        let entry = guard.entry(run.id.clone()).or_default();
        entry.current = Some(Current {
            run: run.run,
            control: Arc::clone(&control),
            stopping: false,
        });
        entry.observation = Some(WorkloadObservation::Running {
            run: run.run,
            applied: applied.clone(),
        });
    }
    let entries = Arc::clone(entries);
    let id = run.id.clone();
    let number = run.run;
    tokio::spawn(async move {
        let end = control.ended().await;
        // A stop that began owns the cgroup: it signals, kills, observes and removes it.
        let stopping = entries
            .lock()
            .get(&id)
            .and_then(|entry| entry.current.as_ref())
            .is_none_or(|current| current.run != number || current.stopping);
        if stopping {
            return;
        }
        // The leader ended; what it left (a forwarder, an orphan) is killed with the cgroup.
        let removed = async {
            if !control.is_empty()? {
                control.kill()?;
                wait_empty(control.as_ref()).await?;
            }
            control.remove()
        }
        .await;
        if let Err(error) = removed {
            tracing::warn!(workload = %id, code = error.code, "workload cgroup after its end");
        }
        let mut guard = entries.lock();
        if let Some(entry) = guard.get_mut(&id)
            && entry
                .current
                .as_ref()
                .is_some_and(|current| current.run == number && !current.stopping)
        {
            entry.current = None;
            if entry.generation == generation {
                entry.observation = Some(WorkloadObservation::Ended { run: number, end });
            }
        }
    });
    Ok(applied)
}
