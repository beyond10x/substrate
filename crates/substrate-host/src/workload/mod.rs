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
//! their cgroups and the ring of each workload, and answers what it observes. A stop takes the
//! spec's stop (ADR 0059 decision 6, bundle `0.35.0`): it delivers the stop's signal (`SIGTERM`
//! by default) to every member of the cgroup but the bubblewrap leader, waits the stop's grace
//! ([`substrate_wire::WORKLOAD_STOP_GRACE_MS`] by default), kills the cgroup with `cgroup.kill`,
//! observes it empty and removes it ([`stop_run`]). A relaunch after a daemon
//! restart (decision 8) never spawns while a cgroup of the workload exists: it retries the
//! removal with the back-off of decision 5 until it succeeds ([`WorkloadSupervisor::relaunch`]).
//!
//! **A run that ends on its own is restarted by its policy** (decision 5, bundle `0.34.0`).
//! Under `on-failure` an end other than exit status 0 (a signal, a limit, another status) is
//! followed by a back-off and the next run; under `always` every end is. The back-off after the
//! `k`-th consecutive end is [`workload_backoff_ms`]`(k - 1)`; a run of
//! [`substrate_wire::WORKLOAD_STABLE_MS`] resets the count, a start resets it, and the
//! [`substrate_wire::MAX_WORKLOAD_CONSECUTIVE_RESTARTS`]-th consecutive end spawns nothing
//! ([`WorkloadObservation::Exhausted`]). A stop is never an end of the policy: the stopping run
//! is owned by the stop, and a stop during the back-off ends it.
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
    MAX_WORKLOAD_CONSECUTIVE_RESTARTS, WORKLOAD_STABLE_MS, WorkloadApplied, WorkloadDeployInput,
    WorkloadLogLine, WorkloadRestart, WorkloadStop, WorkloadStopSignal, workload_backoff_ms,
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
/// A restart's spawn that a stop or a start overtook: its run was stopped at once. Never
/// observed; the stop or the start owns the workload.
const SUPERSEDED: &str = "workload.restart-superseded";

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
// One observation per workload, read once a maintenance round; `Running` carries the applied
// record and the end before it by value, as the daemon writes both.
#[allow(clippy::large_enum_variant)]
#[derive(Debug, Clone, PartialEq)]
pub enum WorkloadObservation {
    /// No run and nothing pending: a workload this daemon never ran, or one it forgot.
    Absent,
    /// A relaunch waits for the removal of a cgroup of the workload: nothing is known of a run.
    Unknown,
    /// Run `run` runs. `previous_end` is the end of the run before it when the restart policy
    /// started this one, so an observer that missed the back-off still sees that end.
    Running {
        run: u64,
        previous_end: Option<WorkloadRunEnd>,
        applied: WorkloadApplied,
    },
    /// The run ended on its own and its cgroup was removed; the restart policy starts the next
    /// after `delay_ms`.
    Backoff {
        run: u64,
        end: WorkloadRunEnd,
        delay_ms: u64,
    },
    /// The run ended on its own and no run follows: the policy is `never`, or `on-failure` saw
    /// exit status 0. Its cgroup was removed.
    Ended { run: u64, end: WorkloadRunEnd },
    /// The run was the [`MAX_WORKLOAD_CONSECUTIVE_RESTARTS`]-th consecutive end of the policy:
    /// its cgroup was removed and no run follows until a start.
    Exhausted { run: u64, end: WorkloadRunEnd },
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
    /// `signal` to every member of the run's cgroup but the bubblewrap leader, so the program's
    /// own handler runs before `--die-with-parent` could end it.
    fn terminate(&self, signal: WorkloadStopSignal) -> Result<(), DriverError>;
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

/// The stop of decision 5 by the spec's `stop` (ADR 0059 decision 6): its signal, then up to its
/// grace for the cgroup to empty, then `cgroup.kill`, then the emptiness observed, then the
/// removal.
pub(crate) async fn stop_run(run: &dyn RunControl, stop: WorkloadStop) -> Result<(), DriverError> {
    run.terminate(stop.signal)?;
    let deadline = tokio::time::Instant::now() + Duration::from_millis(stop.grace_ms);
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
    /// When the run was spawned, on tokio's clock: a run of [`WORKLOAD_STABLE_MS`] resets the
    /// back-off.
    started: tokio::time::Instant,
}

#[derive(Default)]
struct Entry {
    log: Arc<Mutex<WorkloadLog>>,
    current: Option<Current>,
    observation: Option<WorkloadObservation>,
    /// Bumped by every start, relaunch and stop, so a task of an earlier one writes nothing.
    generation: u64,
    /// The consecutive ends of the restart policy since the last start or stable run.
    consecutive: u32,
    /// A spawn of the restart policy under way, from the generation check before it to the
    /// superseded check after it.
    spawning: Option<Spawning>,
}

/// A restart's spawn under way.
#[derive(Default)]
struct Spawning {
    /// A start that overtook the spawn removed every cgroup of the workload, the spawn's
    /// included, and its run may own a cgroup of the same name: the spawn's run is dropped
    /// (`kill_on_drop`) without touching that cgroup.
    cleared: bool,
}

/// Whether `restart` starts another run after `end`. The daemon's own stop never reaches here.
fn restarts_after(restart: WorkloadRestart, end: &WorkloadRunEnd) -> bool {
    match restart {
        WorkloadRestart::Never => false,
        WorkloadRestart::OnFailure => end.code != Some(0) || end.signal.is_some() || end.limit,
        WorkloadRestart::Always => true,
    }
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

    /// Starts `run` now and resets the count of consecutive ends. Refused, with nothing spawned,
    /// while a cgroup of the workload exists, except the cgroup of a restart's spawn this start
    /// overtook: the start owns the workload, so it removes every cgroup of it first.
    pub(crate) async fn start(&self, run: &WorkloadRun) -> Result<WorkloadApplied, DriverError> {
        let (generation, overtook) = {
            let mut entries = self.entries.lock();
            let entry = entries.entry(run.id.clone()).or_default();
            entry.generation += 1;
            entry.consecutive = 0;
            let overtook = entry
                .spawning
                .as_mut()
                .map(|spawning| spawning.cleared = true);
            (entry.generation, overtook.is_some())
        };
        if overtook {
            self.backend.clear(&run.id).await?;
        }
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

    /// Stops the workload's run, if one runs, by `stop`, and answers how it ended.
    pub(crate) async fn stop(
        &self,
        id: &str,
        stop: WorkloadStop,
    ) -> Result<Option<WorkloadRunEnd>, DriverError> {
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
        stop_run(control.as_ref(), stop).await?;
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
    let control = spawn_run(backend, entries, run, None, None).await?;
    let applied = control.applied();
    tokio::spawn(watch(
        Arc::clone(backend),
        Arc::clone(entries),
        run.clone(),
        generation,
        control,
    ));
    Ok(applied)
}

/// One spawn of `run` where no cgroup of its workload exists, recorded as the current run.
///
/// A restart passes the `generation` it belongs to: a stop or a start that came while the spawn
/// was under way owns the workload then, so the new run is stopped at once and `None` answered.
async fn spawn_run(
    backend: &Arc<dyn RunBackend>,
    entries: &Arc<Mutex<HashMap<String, Entry>>>,
    run: &WorkloadRun,
    previous_end: Option<WorkloadRunEnd>,
    generation: Option<u64>,
) -> Result<Spawned, DriverError> {
    if !backend.cgroups(&run.id)?.is_empty() {
        return Err(DriverError::failed(
            CGROUP_PRESENT,
            "A cgroup of the workload exists, so no run of it is spawned.",
        ));
    }
    let log = {
        let mut guard = entries.lock();
        let entry = guard.entry(run.id.clone()).or_default();
        if let Some(generation) = generation {
            if generation != entry.generation {
                return Err(superseded_error());
            }
            entry.spawning = Some(Spawning::default());
        }
        Arc::clone(&entry.log)
    };
    let control = match backend.spawn(run, log).await {
        Ok(control) => control,
        Err(error) => {
            if generation.is_some()
                && let Some(entry) = entries.lock().get_mut(&run.id)
            {
                entry.spawning = None;
            }
            return Err(error);
        }
    };
    let applied = control.applied();
    let (superseded, cleared) = {
        let mut guard = entries.lock();
        let entry = guard.entry(run.id.clone()).or_default();
        let cleared = generation.is_some()
            && entry
                .spawning
                .take()
                .is_some_and(|spawning| spawning.cleared);
        if cleared || generation.is_some_and(|generation| generation != entry.generation) {
            (true, cleared)
        } else {
            entry.current = Some(Current {
                run: run.run,
                control: Arc::clone(&control),
                stopping: false,
                started: tokio::time::Instant::now(),
            });
            entry.observation = Some(WorkloadObservation::Running {
                run: run.run,
                previous_end,
                applied,
            });
            (false, false)
        }
    };
    if superseded {
        // A start that cleared the workload's cgroups owns a cgroup that may bear this run's
        // name: the run is dropped, which kills it, and the cgroup left alone. A run a stop
        // overtook is stopped by its own spec's stop.
        if !cleared && let Err(error) = stop_run(control.as_ref(), run.spec.stop_or_default()).await
        {
            tracing::warn!(workload = %run.id, code = error.code, "superseded workload run");
        }
        return Err(superseded_error());
    }
    Ok(control)
}

fn superseded_error() -> DriverError {
    DriverError::failed(
        SUPERSEDED,
        "A stop or a start came while the restart spawned, so its run was stopped.",
    )
}

/// What the end of a run leads to, decided under the lock.
enum AfterEnd {
    /// A stop, a start or a forget owns the workload: nothing more of this task.
    Done,
    /// Back off for this many milliseconds, then spawn the next run.
    Backoff(u64),
}

/// Watches the runs of one start: each end is recorded, and the restart policy spawns the next
/// run after its back-off, until a stop, an end the policy does not restart, or the
/// [`MAX_WORKLOAD_CONSECUTIVE_RESTARTS`]-th consecutive end.
async fn watch(
    backend: Arc<dyn RunBackend>,
    entries: Arc<Mutex<HashMap<String, Entry>>>,
    mut run: WorkloadRun,
    generation: u64,
    mut control: Spawned,
) {
    loop {
        let end = control.ended().await;
        let number = run.run;
        // A stop that began owns the cgroup: it signals, kills, observes and removes it.
        let stopping = entries
            .lock()
            .get(&run.id)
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
            tracing::warn!(workload = %run.id, code = error.code, "workload cgroup after its end");
        }
        let after = record_end(&entries, &run, generation, end.clone());
        let AfterEnd::Backoff(delay_ms) = after else {
            return;
        };
        tokio::time::sleep(Duration::from_millis(delay_ms)).await;
        if !clear_for_restart(&backend, &entries, &run.id, generation).await {
            return;
        }
        run.run = number + 1;
        match spawn_run(&backend, &entries, &run, Some(end), Some(generation)).await {
            Ok(next) => control = next,
            Err(error) => {
                if error.code != SUPERSEDED
                    && current_generation(&entries, &run.id, generation)
                    && let Some(entry) = entries.lock().get_mut(&run.id)
                {
                    entry.observation = Some(WorkloadObservation::Failed {
                        run: run.run,
                        code: error.code,
                        message: error.message,
                    });
                }
                return;
            }
        }
    }
}

/// Records the end of run `run.run` and answers what follows it under the restart policy.
fn record_end(
    entries: &Mutex<HashMap<String, Entry>>,
    run: &WorkloadRun,
    generation: u64,
    end: WorkloadRunEnd,
) -> AfterEnd {
    let number = run.run;
    let mut guard = entries.lock();
    let Some(entry) = guard.get_mut(&run.id) else {
        return AfterEnd::Done;
    };
    let Some(current) = entry
        .current
        .as_ref()
        .filter(|current| current.run == number && !current.stopping)
    else {
        return AfterEnd::Done;
    };
    let ran = current.started.elapsed();
    entry.current = None;
    if entry.generation != generation {
        return AfterEnd::Done;
    }
    if !restarts_after(run.spec.restart, &end) {
        entry.observation = Some(WorkloadObservation::Ended { run: number, end });
        return AfterEnd::Done;
    }
    if ran >= Duration::from_millis(WORKLOAD_STABLE_MS) {
        entry.consecutive = 0;
    }
    entry.consecutive = entry.consecutive.saturating_add(1);
    if entry.consecutive >= MAX_WORKLOAD_CONSECUTIVE_RESTARTS {
        entry.observation = Some(WorkloadObservation::Exhausted { run: number, end });
        return AfterEnd::Done;
    }
    let delay_ms = workload_backoff_ms(entry.consecutive - 1);
    entry.observation = Some(WorkloadObservation::Backoff {
        run: number,
        end,
        delay_ms,
    });
    AfterEnd::Backoff(delay_ms)
}

/// After a back-off: whether the restart still owns the workload once no cgroup of it exists.
/// A removal that failed after the end is retried with the back-off of decision 8.
async fn clear_for_restart(
    backend: &Arc<dyn RunBackend>,
    entries: &Mutex<HashMap<String, Entry>>,
    id: &str,
    generation: u64,
) -> bool {
    if !current_generation(entries, id, generation) {
        return false;
    }
    if backend.cgroups(id).is_ok_and(|cgroups| cgroups.is_empty()) {
        return true;
    }
    let mut failures = 0_u32;
    while let Err(error) = backend.clear(id).await {
        tracing::warn!(workload = %id, code = error.code, "workload cgroup removal");
        tokio::time::sleep(Duration::from_millis(workload_backoff_ms(failures))).await;
        failures = failures.saturating_add(1);
        if !current_generation(entries, id, generation) {
            return false;
        }
    }
    current_generation(entries, id, generation)
}
