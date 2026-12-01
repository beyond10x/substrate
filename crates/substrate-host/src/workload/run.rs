//! One run of a workload on the host driver (ADR 0056 decision 6), built by the exec's own
//! `command` with the image view of ADR 0055. This is a child module of `process`, so it uses the
//! exec's private pieces (the argv builder, the cgroup, the barrier, the aperture installation)
//! and builds no confinement of its own.
//!
//! What differs from an exec, and only this: the cgroup is named from the workload id and the
//! run counter and its `cpu.max` is the rate `cpu_millicores` names; there is no workspace, no
//! timeout and no cumulative CPU budget (W9); the program starts in the spec's `cwd`, `/` by
//! default; its output goes to the workload's ring, line by line; it runs as the spec's `user`
//! where the spec names one, that one uid and gid mapped to the daemon's own (ADR 0059 decision
//! 5); and a stop signals every member of its cgroup but the bubblewrap leader (decision 6).

use std::os::unix::process::CommandExt as _;
use std::os::unix::process::ExitStatusExt as _;
use std::sync::Arc;

use async_trait::async_trait;
use tokio::io::{AsyncBufReadExt as _, BufReader};
use tokio::sync::watch;

use super::{
    CPU_PERIOD_MICROS, Cgroup, ChildChannel, ExecStartInput, ProcessRuntime, bubblewrap_descriptor,
    inherit, inherited_clear_of_slots, join_cgroup, pipe, release_barrier, sandbox_unavailable,
};
use crate::DriverError;
use crate::workload::{RunBackend, RunControl, Spawned, WorkloadLog, WorkloadRun, WorkloadRunEnd};

/// The prefix of every cgroup of workload `id`: `substrate-<id>-`, which no other workload's
/// shares, because an id is `wl_` and ASCII letters and digits only.
pub(crate) fn cgroup_prefix(id: &str) -> String {
    format!("substrate-{id}-")
}

/// The cgroup of run `run` of workload `id`.
pub(crate) fn cgroup_name(id: &str, run: u64) -> String {
    format!("{}{run}", cgroup_prefix(id))
}

/// The `cpu.max` quota of `millicores` (1,000 is one core) per [`CPU_PERIOD_MICROS`].
pub(crate) fn cpu_quota(millicores: u64) -> u64 {
    millicores
        .saturating_mul(CPU_PERIOD_MICROS / 1_000)
        .max(1_000)
}

/// The exec input a run is built from: the spec's program, environment, directory and
/// apertures, on the workload's image. Nothing of it is a request on the wire.
pub(crate) fn exec_input(run: &WorkloadRun) -> Result<ExecStartInput, DriverError> {
    let spec = &run.spec;
    let mut sandbox = serde_json::json!({
        "capability_snapshot": run.capability_snapshot,
        "network": "none",
        "profile": "workspace",
        "require": true,
    });
    if let Some(aperture) = &spec.aperture {
        sandbox["network"] = serde_json::json!("aperture");
        sandbox["aperture"] = serde_json::json!(aperture);
    } else if !spec.apertures.is_empty() {
        sandbox["network"] = serde_json::json!("aperture");
        sandbox["apertures"] = serde_json::json!(spec.apertures);
    }
    serde_json::from_value(serde_json::json!({
        "workspace": run.id,
        "argv": spec.argv,
        "env": {"allow": [], "set": spec.env},
        "sandbox": sandbox,
        "limits": {
            "timeout_ms": 1,
            "output_bytes": 0,
            "processes": spec.limits.processes,
            "memory_bytes": spec.limits.memory_bytes,
            "cpu_millis": 1,
        },
        "wait": false,
        "workdir": spec.cwd_or_root(),
        "image": spec.image,
    }))
    .map_err(|error| {
        DriverError::failed("workload.spec-invalid", format!("workload spec: {error}"))
    })
}

impl Cgroup {
    /// The cgroup of one workload run, with the exec's bounds and the rate `cpu_millicores`
    /// names (decision 6): `pids.max`, `memory.max`, `memory.swap.max` 0, `memory.oom.group` 1
    /// and `cpu.max`. A write that fails removes it again and refuses the start.
    fn create_workload(root: &std::path::Path, run: &WorkloadRun) -> Result<Self, DriverError> {
        let name = cgroup_name(&run.id, run.run);
        let path = root.join(&name);
        std::fs::create_dir(&path).map_err(|error| {
            DriverError::failed(
                "workload.cgroup-create-failed",
                format!("cgroup create: {error}"),
            )
        })?;
        let cgroup = Self { path, name };
        let limits = run.spec.limits;
        let written = (|| {
            super::write_control(&cgroup.path, "pids.max", &limits.processes.to_string())?;
            super::write_control(&cgroup.path, "memory.max", &limits.memory_bytes.to_string())?;
            super::write_control(&cgroup.path, "memory.swap.max", "0")?;
            super::write_control(&cgroup.path, "memory.oom.group", "1")?;
            super::write_control(
                &cgroup.path,
                "cpu.max",
                &format!("{} {CPU_PERIOD_MICROS}", cpu_quota(limits.cpu_millicores)),
            )?;
            if !cgroup.path.join("cgroup.kill").is_file() {
                return Err(sandbox_unavailable());
            }
            Ok(())
        })();
        if let Err(error) = written {
            let _ = cgroup.prove_empty_and_remove();
            return Err(error);
        }
        Ok(cgroup)
    }
}

impl ProcessRuntime {
    /// The bubblewrap command of a workload run of `input`: the exec's own `command`, with no
    /// workspace, no capsule, no slot, no list and no terminal, and `--uid`/`--gid` of `user`.
    pub(crate) fn workload_command(
        &self,
        input: &ExecStartInput,
        sync_fd: std::os::fd::RawFd,
        resolution: Option<&crate::egress::GeneratedResolution>,
        info_fd: Option<std::os::fd::RawFd>,
        image: Option<&crate::image::view::ImageView>,
        user: Option<substrate_wire::WorkloadUser>,
    ) -> Result<(tokio::process::Command, std::fs::File), DriverError> {
        let slots = crate::secrets::SecretSlotSet::acquire(&[], &[])?;
        self.command_with(
            input,
            sync_fd,
            ChildChannel::Quiet,
            None,
            &slots,
            resolution,
            info_fd,
            None,
            None,
            &[],
            &[],
            &[],
            None,
            image,
            user,
        )
    }

    /// Spawns one run of a workload and answers its control. Every refusal before the spawn
    /// leaves no cgroup; one after it is contained, as an exec's is.
    #[allow(clippy::too_many_lines)] // The exec's sequence, in its order, auditable in one place.
    pub(crate) fn spawn_workload(
        &self,
        run: &WorkloadRun,
        log: Arc<parking_lot::Mutex<WorkloadLog>>,
    ) -> Result<Spawned, DriverError> {
        let input = exec_input(run)?;
        let digest = run.spec.image.digest.as_str();
        let lists = super::ExecLists::requested(&input.sandbox)?;
        self.admit_image_shape(digest, &input, &lists, false)?;
        if self.capability.facts.exec_namespaces.is_none()
            || self.capability.facts.exec_cgroup_limits.is_none()
            || self.capability.facts.exec_cgroup_kill.is_none()
        {
            return Err(sandbox_unavailable());
        }
        let (image_hold, image_view) = self.prepare_image(digest, &input, false, &[], &[], &[])?;
        let listed =
            (!input.sandbox.apertures.is_empty()).then_some(input.sandbox.apertures.as_slice());
        let apertures = Self::select_apertures(
            &self.config,
            self.capability.facts.exec_egress_apertures.as_ref(),
            &input.sandbox,
            listed,
        )?;
        let Some(cgroup_root) = self.config.cgroup_root.as_deref() else {
            return Err(sandbox_unavailable());
        };
        let cgroup = Cgroup::create_workload(cgroup_root, run)?;
        let contained = |error: DriverError| {
            let _ = cgroup.kill_all();
            let _ = cgroup.prove_empty_and_remove();
            error
        };
        // ADR 0054 decision 6, and design 38 § 6.2: a workload carries no key, so its forwarder
        // connects to the socket named by the workload id, which every run of it shares.
        let local_claims = self
            .claim_local_endpoints(&run.id, &apertures)
            .map_err(contained)?;
        let resolution = if apertures.is_empty() {
            None
        } else {
            Some(
                crate::egress::GeneratedResolution::prepare(
                    &apertures,
                    self.config.ca_bundle.as_deref(),
                    &self.config.aperture_root,
                )
                .map_err(contained)?,
            )
        };
        let (sync_read, sync_write) = pipe()
            .and_then(|(read, write)| Ok((bubblewrap_descriptor(read, "launch barrier")?, write)))
            .map_err(contained)?;
        let sync_fd = std::os::fd::AsRawFd::as_raw_fd(&sync_read);
        let info = if apertures.is_empty() {
            None
        } else {
            Some(
                pipe()
                    .and_then(|(read, write)| {
                        Ok((read, bubblewrap_descriptor(write, "info pipe")?))
                    })
                    .map_err(contained)?,
            )
        };
        let info_fd = info
            .as_ref()
            .map(|(_, write)| std::os::fd::AsRawFd::as_raw_fd(write));
        let (mut command, seccomp) = self
            .workload_command(
                &input,
                sync_fd,
                resolution.as_ref(),
                info_fd,
                Some(&image_view),
                run.spec.user,
            )
            .map_err(contained)?;
        let write_fd = std::os::fd::AsRawFd::as_raw_fd(&sync_write);
        let seccomp_fd = std::os::fd::AsRawFd::as_raw_fd(&seccomp);
        let inherited = [Some(sync_fd), info_fd, Some(seccomp_fd)]
            .into_iter()
            .flatten()
            .chain(image_view.raw_fds())
            .collect::<Vec<_>>();
        inherited_clear_of_slots(&inherited, &[]).map_err(contained)?;
        let procs = cgroup.open_procs().map_err(contained)?;
        let procs_fd = std::os::fd::AsRawFd::as_raw_fd(&procs);
        // SAFETY: as an exec's `pre_exec`: only async-signal-safe calls on plain integers the
        // parent owns until the spawn, and vectors built before the fork and only read after it.
        unsafe {
            command.as_std_mut().pre_exec(move || {
                join_cgroup(procs_fd)?;
                if libc::close(write_fd) != 0 {
                    return Err(std::io::Error::last_os_error());
                }
                inherit(&inherited)?;
                if libc::prctl(libc::PR_SET_NO_NEW_PRIVS, 1, 0, 0, 0) != 0 {
                    return Err(std::io::Error::last_os_error());
                }
                Ok(())
            });
        }
        let spawned = command.spawn();
        drop(procs);
        drop(command);
        drop(image_view);
        let mut child = spawned.map_err(|error| {
            contained(DriverError::failed(
                "workload.spawn-failed",
                format!("The confinement backend did not start: {error}"),
            ))
        })?;
        drop(sync_read);
        let installed = match info {
            Some((info_read, info_write)) => {
                drop(info_write);
                let mut reader = std::fs::File::from(info_read);
                let installed = crate::egress::read_sandbox_pid(&mut reader)
                    .ok_or_else(|| {
                        DriverError::failed(
                            "workload.aperture-install-failed",
                            "The confinement backend reported no sandbox process identity.",
                        )
                    })
                    .and_then(|pid| {
                        crate::egress::install_all(&apertures, &run.id, pid, Some(&cgroup.procs()))
                    });
                match installed {
                    Ok(mut installed) => {
                        installed.hold(local_claims);
                        Some(installed)
                    }
                    Err(error) => {
                        let _ = child.start_kill();
                        return Err(contained(error));
                    }
                }
            }
            None => None,
        };
        if let Err(error) = release_barrier(&sync_write) {
            let _ = child.start_kill();
            return Err(contained(error));
        }
        drop(sync_write);
        let leader = child.id();
        let applied = substrate_wire::WorkloadApplied {
            image: substrate_wire::ImageRef {
                digest: image_hold.digest(),
            },
            run: run.run,
            cgroup: cgroup.name().to_owned(),
            network: installed
                .as_ref()
                .map_or(substrate_wire::AppliedNetwork::None, super::applied_network),
            capability_snapshot: run.capability_snapshot.clone(),
            // Without a user the run keeps the daemon's own ids, which the record states too.
            user: Some(
                run.spec
                    .user
                    .unwrap_or_else(|| substrate_wire::WorkloadUser {
                        // SAFETY: getuid and getgid cannot fail and touch no memory.
                        uid: unsafe { libc::getuid() },
                        gid: unsafe { libc::getgid() },
                    }),
            ),
            stop: Some(run.spec.stop_or_default()),
        };
        let (end_sender, end) = watch::channel(None);
        let stdout = child.stdout.take();
        let stderr = child.stderr.take();
        let number = run.run;
        tokio::spawn(async move {
            let out = drain(
                stdout,
                substrate_wire::WorkloadLogStream::Stdout,
                number,
                Arc::clone(&log),
            );
            let err = drain(
                stderr,
                substrate_wire::WorkloadLogStream::Stderr,
                number,
                log,
            );
            // The pipes are read while the run lives, not after it: a run that never ends would
            // otherwise never log a line. Every process of the run is in its pid namespace, so
            // both pipes close once the run is gone.
            let (status, (), ()) = tokio::join!(child.wait(), out, err);
            end_sender.send_replace(Some(status));
        });
        Ok(Arc::new(HostRun {
            cgroup,
            leader,
            applied,
            end,
            held: parking_lot::Mutex::new(Some(Held {
                _image: image_hold,
                _apertures: installed,
                resolution,
            })),
        }))
    }
}

/// Appends each line of `stream` to the ring, cut at its bound, until the stream ends.
async fn drain<R>(
    stream: Option<R>,
    which: substrate_wire::WorkloadLogStream,
    run: u64,
    log: Arc<parking_lot::Mutex<WorkloadLog>>,
) where
    R: tokio::io::AsyncRead + Unpin,
{
    let Some(stream) = stream else {
        return;
    };
    let mut reader = BufReader::new(stream);
    let mut line = Vec::new();
    loop {
        line.clear();
        match reader.read_until(b'\n', &mut line).await {
            Ok(0) | Err(_) => return,
            Ok(_) => {
                if line.last() == Some(&b'\n') {
                    line.pop();
                }
                log.lock().push(which, run, &line);
            }
        }
    }
}

/// What a run holds until its cgroup is removed: its image tree, its forwarders and the files
/// generated for its apertures.
struct Held {
    _image: crate::image::ImageHold,
    _apertures: Option<crate::egress::InstalledApertures>,
    resolution: Option<crate::egress::GeneratedResolution>,
}

struct HostRun {
    cgroup: Cgroup,
    /// The bubblewrap leader, which a stop never signals: its death ends the program through
    /// `--die-with-parent` before the program's own handler runs.
    leader: Option<u32>,
    applied: substrate_wire::WorkloadApplied,
    end: watch::Receiver<Option<std::io::Result<std::process::ExitStatus>>>,
    held: parking_lot::Mutex<Option<Held>>,
}

#[async_trait]
impl RunControl for HostRun {
    fn applied(&self) -> substrate_wire::WorkloadApplied {
        self.applied.clone()
    }

    fn terminate(&self, signal: substrate_wire::WorkloadStopSignal) -> Result<(), DriverError> {
        match self.cgroup.signal_number_all(signal.number(), self.leader) {
            Err(_) if self.cgroup.removed() => Ok(()),
            other => other,
        }
    }

    fn kill(&self) -> Result<(), DriverError> {
        self.cgroup.reached(self.cgroup.kill_all()).map(|_| ())
    }

    fn is_empty(&self) -> Result<bool, DriverError> {
        match std::fs::read_to_string(self.cgroup.procs()) {
            Ok(processes) => Ok(processes.trim().is_empty()),
            Err(_) if self.cgroup.removed() => Ok(true),
            Err(error) => Err(DriverError::failed(
                "workload.cgroup-read-failed",
                format!("cgroup processes: {error}"),
            )),
        }
    }

    fn remove(&self) -> Result<(), DriverError> {
        if !self.cgroup.removed() {
            self.cgroup.prove_empty_and_remove()?;
        }
        if let Some(held) = self.held.lock().take()
            && let Some(resolution) = held.resolution
        {
            resolution.close();
        }
        Ok(())
    }

    async fn ended(&self) -> WorkloadRunEnd {
        let mut end = self.end.clone();
        let status = loop {
            if let Some(status) = end.borrow_and_update().as_ref() {
                break status.as_ref().ok().copied();
            }
            if end.changed().await.is_err() {
                break None;
            }
        };
        let limit = self.cgroup.memory_oom_kills().is_ok_and(|kills| kills > 0)
            || self.cgroup.process_limit_hits().is_ok_and(|hits| hits > 0);
        let Some(status) = status else {
            return WorkloadRunEnd {
                limit,
                ..WorkloadRunEnd::default()
            };
        };
        let signal = status.signal().or_else(|| {
            status
                .code()
                .filter(|code| (129..=192).contains(code))
                .map(|code| code - 128)
        });
        WorkloadRunEnd {
            code: if signal.is_some() {
                None
            } else {
                status.code()
            },
            signal: signal.and_then(|number| {
                nix::sys::signal::Signal::try_from(number)
                    .ok()
                    .map(|signal| signal.as_str().to_owned())
            }),
            limit,
        }
    }
}

/// The host driver's runs: its process runtime, beneath the configured cgroup root.
pub(crate) struct HostRuns {
    pub(crate) runtime: Arc<ProcessRuntime>,
}

impl HostRuns {
    fn root(&self) -> Result<&std::path::Path, DriverError> {
        self.runtime
            .config
            .cgroup_root
            .as_deref()
            .ok_or_else(sandbox_unavailable)
    }
}

#[async_trait]
impl RunBackend for HostRuns {
    fn cgroups(&self, id: &str) -> Result<Vec<String>, DriverError> {
        let prefix = cgroup_prefix(id);
        let entries = std::fs::read_dir(self.root()?).map_err(|error| {
            DriverError::failed(
                "workload.cgroup-read-failed",
                format!("cgroup root: {error}"),
            )
        })?;
        let mut names = Vec::new();
        for entry in entries.flatten() {
            if let Some(name) = entry.file_name().to_str()
                && name.starts_with(&prefix)
            {
                names.push(name.to_owned());
            }
        }
        names.sort();
        Ok(names)
    }

    async fn clear(&self, id: &str) -> Result<(), DriverError> {
        let root = self.root()?.to_owned();
        for name in self.cgroups(id)? {
            let cgroup = Cgroup::at(root.join(&name), name);
            cgroup.reached(cgroup.kill_all())?;
            let mut removed = Err(DriverError::failed(
                "workload.cgroup-not-empty",
                "A cgroup of the workload was not observed empty after cgroup.kill.",
            ));
            for _ in 0..100 {
                if cgroup.removed() {
                    removed = Ok(());
                    break;
                }
                match cgroup.prove_empty_and_remove() {
                    Ok(()) => {
                        removed = Ok(());
                        break;
                    }
                    Err(error) => removed = Err(error),
                }
                tokio::time::sleep(std::time::Duration::from_millis(20)).await;
            }
            removed?;
        }
        Ok(())
    }

    async fn spawn(
        &self,
        run: &WorkloadRun,
        log: Arc<parking_lot::Mutex<WorkloadLog>>,
    ) -> Result<Spawned, DriverError> {
        self.runtime.spawn_workload(run, log)
    }
}

#[cfg(test)]
mod tests {
    use std::os::unix::process::ExitStatusExt as _;

    use substrate_wire::WorkloadStopSignal;

    use super::{Cgroup, HostRun, RunControl as _};

    /// A process of the case that sleeps until a signal ends it.
    fn sleeper() -> std::process::Child {
        std::process::Command::new("sleep")
            .arg("30")
            .spawn()
            .expect("a sleeping process")
    }

    /// Story `workload-spec-names-its-user-and-stop` § 2 item 7: the stop's signal reaches every
    /// member of the run's cgroup but the bubblewrap leader, whose death would end the program
    /// through `--die-with-parent` before its own handler ran. The cgroup is a directory of the
    /// case whose `cgroup.procs` names a leader and two members, each a real process.
    #[test]
    fn a_stop_signals_every_member_but_the_leader() {
        let directory = tempfile::tempdir().expect("a directory");
        let (mut leader, mut first, mut second) = (sleeper(), sleeper(), sleeper());
        std::fs::write(
            directory.path().join("cgroup.procs"),
            format!("{}\n{}\n{}\n", leader.id(), first.id(), second.id()),
        )
        .expect("the fake cgroup's members");
        let (_ended, end) = tokio::sync::watch::channel(None);
        let run = HostRun {
            cgroup: Cgroup::at(directory.path().to_owned(), "substrate-wl_1-1".to_owned()),
            leader: Some(leader.id()),
            applied: substrate_wire::WorkloadApplied {
                image: substrate_wire::ImageRef {
                    digest: format!("sha256:{}", "a".repeat(64)),
                },
                run: 1,
                cgroup: "substrate-wl_1-1".to_owned(),
                network: substrate_wire::AppliedNetwork::None,
                capability_snapshot: format!("sha256:{}", "7".repeat(64)),
                user: None,
                stop: None,
            },
            end,
            held: parking_lot::Mutex::new(None),
        };
        run.terminate(WorkloadStopSignal::Int)
            .expect("the members are signalled");
        for member in [&mut first, &mut second] {
            let status = member.wait().expect("the member ends");
            assert_eq!(status.signal(), Some(libc::SIGINT), "{status:?}");
        }
        std::thread::sleep(std::time::Duration::from_millis(50));
        let leader_status = leader.try_wait().expect("the leader's state");
        let _ = leader.kill();
        let _ = leader.wait();
        assert_eq!(leader_status, None, "the leader was signalled");
    }
}
