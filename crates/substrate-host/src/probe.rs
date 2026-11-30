use std::os::fd::AsRawFd as _;
use std::os::unix::fs::MetadataExt as _;
use std::os::unix::process::CommandExt as _;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use chrono::Utc;
use serde::Serialize;
use sha2::{Digest as _, Sha256};
use substrate_wire::{
    CapabilityFacts, CapabilitySnapshot, CgroupLimitFacts, EXECUTION_CAPSULE_MOUNT,
    ExecutionCapsuleFacts, HostDriverKind, MAX_EXECUTION_CAPSULE_BYTES,
    MAX_EXECUTION_CAPSULE_FILE_BYTES, MAX_EXECUTION_CAPSULE_FILES, MetricsStreamFacts,
    NamespaceFacts, OPERATION_LEDGER_GLOBAL_MAX_BYTES, OPERATION_LEDGER_GLOBAL_MAX_ROWS,
    OPERATION_LEDGER_SUBJECT_MAX_BYTES, OPERATION_LEDGER_SUBJECT_MAX_ROWS, ReadOnlyRootFacts,
    ResourceUsageFacts, ScratchQuotaFacts, Signal,
};

use crate::confinement::AdapterName;
use crate::confinement::linux::ExecListProof;
use crate::exec_gate::ExecGate;
use crate::{DriverError, HostConfig};

/// The largest backend binary the driver reads: bubblewrap, and the executable gate.
pub(crate) const MAX_BACKEND_BINARY_BYTES: u64 = 64 * 1024 * 1024;

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub(crate) struct BackendBinding {
    bubblewrap_path: String,
    bubblewrap_sha256: String,
    bubblewrap_device: u64,
    bubblewrap_inode: u64,
    cgroup_root: String,
    cgroup_device: u64,
    cgroup_inode: u64,
    controllers: Vec<String>,
    /// The SHA-256 of the executable gate's sealed bytes, when one is configured (design 35
    /// D20). The file's path, device and inode are not bound: it is never read again.
    exec_gate_sha256: Option<String>,
}

/// What one open's probe yields: the capability snapshot, and the host-private proof of the
/// executable lists the snapshot's identity binds and its facts do not publish (design 35 D14).
pub(crate) struct Probed {
    pub(crate) snapshot: CapabilitySnapshot,
    pub(crate) exec_lists: ExecListProof,
    /// The image store, where it opened and a throwaway run on an image held (ADR 0055
    /// decision 8): exactly where the snapshot publishes `image.archive`.
    pub(crate) images: Option<crate::image::ImageStore>,
}

#[derive(Serialize)]
struct SnapshotMaterial<'a> {
    /// The confinement adapter this driver opens. Design 30 § 4.6: the snapshot digest binds the
    /// adapter and its proof, so two adapters never share a snapshot even where their published
    /// facts agree, though the wire itself never names the adapter.
    adapter: AdapterName,
    driver: HostDriverKind,
    driver_version: &'a str,
    config_generation: u64,
    probed_at: chrono::DateTime<Utc>,
    facts: &'a CapabilityFacts,
    backend: &'a Option<BackendBinding>,
    /// What the probe proved of the executable lists (design 35 D14): bound by the identity,
    /// published by no fact.
    exec_lists: &'a ExecListProof,
}

/// [`probe_host`] for a host without an executable gate, which refuses nothing.
#[cfg(test)]
pub fn probe(config: &HostConfig, openat2: bool) -> CapabilitySnapshot {
    match probe_host(config, openat2, None, Vec::new()) {
        Ok(probed) => probed.snapshot,
        Err(error) => unreachable!("a probe without an executable gate refuses nothing: {error}"),
    }
}

/// Probes the host. `gate` is the executable gate the driver read and sealed at open, and
/// `withheld` what an open that does not use the configured gate recorded instead (design 35
/// D27): the entries the returned proof carries. With entries there is no gate, and no probe of
/// the lists runs.
///
/// # Errors
///
/// `config.exec-gate-unserved` when the confinement floor holds and `gate` does not answer
/// `--version` with the protocol line in a throwaway sandbox (design 35 D19). Without the floor
/// nothing of the gate is probed and no executable-list fact is proved.
#[allow(clippy::too_many_lines)] // One snapshot construction keeps every probed fact auditable.
pub(crate) fn probe_host(
    config: &HostConfig,
    openat2: bool,
    gate: Option<&ExecGate>,
    withheld: Vec<crate::confinement::FactWithheld>,
) -> Result<Probed, DriverError> {
    let probed_at = Utc::now();
    let backend = backend_binding(config, gate.map(ExecGate::sha256));
    let workspace = openat2;
    let namespaces = probe_bubblewrap(config);
    let cgroup = probe_cgroup(config);
    let resource_usage = if cgroup {
        probe_resource_usage(config)
    } else {
        None
    };
    let lease_clock = probe_lease_clock();
    let unprivileged = effective_uid() != 0;
    let close_range = probe_close_range();
    let exec = namespaces && cgroup && unprivileged && close_range && backend.is_some();
    // Design 35 D15: gated on the floor and on a configured helper. The protocol line first,
    // from the sealed bytes; then one throwaway run in which the allowed execution happened and
    // the refused ones did not.
    let exec_lists = match gate {
        Some(gate) if exec => {
            check_exec_gate_protocol(config, gate)?;
            // The deny-list is proved only where the allow-list was (design 35 § 9).
            let subpaths = probe_exec_subpaths(config, gate);
            ExecListProof {
                subpaths,
                denied_paths: subpaths && probe_exec_denied_paths(config, gate),
                withheld,
            }
        }
        _ => ExecListProof {
            subpaths: false,
            denied_paths: false,
            withheld,
        },
    };
    let workspace_scoped_write = exec && probe_workspace_scoped_write(config);
    // Every clause is a proof and the fact is absent unless all of them hold. Nothing is probed at
    // all when no slot is declared, so a daemon that wants none pays nothing.
    //
    // Orphan reconciliation is the fourth obligation ADR 0012 names. It is not a clause here
    // because it cannot be: `ProcessRuntime::new` runs it after this probe
    // (`crates/substrate-host/src/lib.rs`), and a reconciliation it cannot complete fails the
    // driver's construction outright — the daemon does not start rather than starting with the
    // fact absent. Absent is the weaker of the two, so nothing here is optimistic.
    let secrets_slots = crate::secrets::secret_slots_fact(
        &config.secret_slots,
        exec && !config.secret_slots.is_empty() && crate::secrets::sealing_is_provable(),
        exec && !config.secret_slots.is_empty() && probe_descriptor_passthrough(config),
    );
    // The mechanism, in a throwaway sandbox, and never a declared destination's liveness: a
    // readiness check that dialled somebody else's endpoint would make this daemon's readiness
    // their uptime (`docs/design/10-destination-bound-egress.md` § 9 decision 6). Nothing is probed
    // at all when no aperture is declared, so a daemon that wants none pays nothing.
    // A local endpoint is listed beside them only after its own mechanism ran the same way, to a
    // socket in a private directory through that directory's descriptor (ADR 0054 decision 7).
    let egress_apertures = crate::egress::apertures_fact(
        &config.egress_apertures,
        exec && !config.egress_apertures.is_empty()
            && crate::egress::mechanism_is_provable(&config.bubblewrap),
        &config.local_endpoints,
        exec && !config.local_endpoints.is_empty()
            && crate::egress::local_mechanism_is_provable(&config.bubblewrap),
    );
    // The whole mechanism in a throwaway sandbox, and never an optimistic constant: a pair
    // allocated, made controlling *inside* the sandbox after bubblewrap's `setsid`, and a size
    // round-tripped through the child before and after a resize. Gated on `exec` because a
    // terminal is delivered through the same confinement path — a fact never outruns the floor it
    // stands on. Absent leaves every `mode: "pty"` request refused by name (invariant 3, 4).
    let sessions_pty =
        (exec && crate::pty::mechanism_is_provable(&config.bubblewrap)).then_some(true);
    let quota =
        crate::quota::ProjectQuotas::probe(&config.workspace_root, config.project_quota_ids);
    let quota_facts = quota.then_some(crate::quota::ProjectQuotas::facts());
    let workspace_git =
        !config.git_sources.is_empty() && crate::git::mechanism_is_provable(&config.workspace_root);
    // ADR 0038 decision 5: one throwaway sandbox proves a descriptor-bound root writable beneath a
    // read-only parent. Both kinds bind that way, so both facts share the one proof. Gated on
    // `exec`, the floor the bind rides; nothing is probed when neither kind could be published.
    let writable_bind = exec
        && (!config.writable_roots.is_empty() || workspace_git)
        && crate::writable_roots::mechanism_is_provable(&config.bubblewrap);
    // ADR 0055 decision 8: the store directory opened and held to its rules, `openat2` beneath it,
    // and one throwaway run on an image, gated on the floor the run rides. Nothing is opened or
    // probed where no store is configured.
    let images = crate::open_images(config, exec && workspace);
    // ADR 0059 decision 9: beside the store, a throwaway OCI image of two layers, one whiting out
    // an entry of the other, unpacked in a store of its own and a run that read a file of it.
    let image_oci = images.is_some() && crate::image::oci_mechanism_is_provable(&config.bubblewrap);
    let facts = CapabilityFacts {
        image_oci: image_oci.then_some(true),
        // ADR 0056 decision 1: a workload rides the exec floor and the image view, and is
        // published exactly where both were proved, never from configuration.
        workload_supervised: crate::workload::supervised_fact(exec, images.is_some()),
        image_archive: images.as_ref().map(|store| {
            let limits = store.limits();
            substrate_wire::ImageArchiveFacts {
                max_archive_bytes: limits.max_archive_bytes,
                max_unpacked_bytes: limits.max_unpacked_bytes,
                max_entries: limits.max_entries,
            }
        }),
        events_pull: Some(true),
        events_stream: Some(true),
        events_retention_events: Some(config.event_retention),
        operation_ledger_subject_max_rows: OPERATION_LEDGER_SUBJECT_MAX_ROWS,
        operation_ledger_subject_max_bytes: OPERATION_LEDGER_SUBJECT_MAX_BYTES,
        operation_ledger_global_max_rows: OPERATION_LEDGER_GLOBAL_MAX_ROWS,
        operation_ledger_global_max_bytes: OPERATION_LEDGER_GLOBAL_MAX_BYTES,
        // ADR 0053 decision 4: the reserve the daemon opens its ledger with. The daemon publishes
        // this figure unchanged and constructs no application whose ledger reserves another.
        operation_result_max_json_bytes: substrate_wire::OPERATION_RESULT_MAX_JSON_BYTES,
        leases_explicit: lease_clock.then_some(true),
        leases_clock_tolerance_ms: lease_clock.then_some(substrate_wire::LEASE_CLOCK_TOLERANCE_MS),
        workspace_guarded_io: workspace.then_some(true),
        workspace_openat2_beneath: workspace.then_some(true),
        workspace_atomic_replace: workspace.then_some(true),
        workspace_max_current: Some(config.max_current_workspaces),
        workspace_max_file_bytes: workspace.then_some(config.max_file_bytes),
        workspace_read_limit_bytes: workspace.then_some(config.read_limit_bytes),
        workspace_list_limit_items: workspace.then_some(config.list_limit_items),
        workspace_storage_quota: quota_facts,
        workspace_git: workspace_git.then_some(true),
        exec_argv_only: exec.then_some(true),
        exec_namespaces: exec.then_some(NamespaceFacts {
            user: true,
            mount: true,
            pid: true,
            ipc: true,
            uts: true,
            network: true,
        }),
        exec_no_egress: exec.then_some(true),
        // Design 34 N5: the neutral fact is the namespace driver's; the host publishes the Linux one.
        confinement_no_egress: None,
        // Design 30 section 4.3: the family and property facts, published by
        // `publish_confinement` below from the proofs this literal already holds.
        confinement_family_process_run: None,
        confinement_family_process_watch: None,
        confinement_family_output_read: None,
        confinement_family_wait: None,
        confinement_family_workspace: None,
        confinement_family_filesystem_view: None,
        confinement_family_network_egress: None,
        confinement_family_network_ingress: None,
        confinement_family_limits: None,
        confinement_family_audit: None,
        confinement_paths_are_host_paths: None,
        confinement_whole_tree_kill: None,
        confinement_ipc_socket_allowlist: None,
        confinement_ipc_signals_contained: None,
        confinement_sealed_paths: None,
        confinement_exec_subpaths: None,
        confinement_private_tmpdir: None,
        exec_workspace_scoped_write: workspace_scoped_write.then_some(true),
        exec_cgroup_limits: exec.then_some(CgroupLimitFacts {
            processes: true,
            memory: true,
            cpu: true,
        }),
        exec_cgroup_kill: exec.then_some(true),
        // Persisted bounded output remains observable even when new exec admission is unavailable.
        exec_output_limit_bytes: Some(config.output_limit_bytes),
        exec_max_current: Some(config.max_current_execs),
        exec_signals: exec.then_some(vec![Signal::Int, Signal::Term, Signal::Kill]),
        exec_inline_capsule: exec.then_some(ExecutionCapsuleFacts {
            mount: EXECUTION_CAPSULE_MOUNT.to_owned(),
            max_files: MAX_EXECUTION_CAPSULE_FILES,
            max_file_bytes: MAX_EXECUTION_CAPSULE_FILE_BYTES,
            max_total_bytes: MAX_EXECUTION_CAPSULE_BYTES,
        }),
        exec_scratch_quota: quota.then_some(ScratchQuotaFacts {
            mount: substrate_wire::EXEC_SCRATCH_MOUNT.to_owned(),
            allocation_unit_bytes: crate::quota::ALLOCATION_UNIT_BYTES,
            max_bytes: substrate_wire::MAX_STORAGE_QUOTA_BYTES,
            max_inodes: substrate_wire::MAX_STORAGE_QUOTA_INODES,
        }),
        // ADR 0010: declared roots are pinned with `openat2` and bound by the confinement floor,
        // so the bound is served exactly when both are; without them a start is refused
        // `exec.sandbox-unavailable` or `workspace.openat2-unavailable`, never run unmounted.
        exec_read_only_roots: (exec && workspace).then_some(ReadOnlyRootFacts {
            max_roots: substrate_wire::MAX_READ_ONLY_ROOTS,
        }),
        // The mechanism itself in a throwaway sandbox — a pinned file bound, run, refused a write,
        // found alone and held by no descriptor in the program — and never a constant (ADR 0033).
        // Gated on `exec`: the bind rides the floor.
        exec_read_only_files: crate::read_only_files::fact(
            exec && crate::read_only_files::mechanism_is_provable(&config.bubblewrap),
        ),
        // Design 26 § 1: a `--chdir` applied beneath the workspace mount and a missing directory
        // ended by bubblewrap's own diagnostic, both in a throwaway sandbox. Gated on `exec`, the
        // floor it rides, and on guarded I/O, which the pre-dispatch existence check walks with.
        exec_workdir: (exec
            && workspace
            && crate::workdir::mechanism_is_provable(&config.bubblewrap))
        .then_some(true),
        // ADR 0038 decision 5: the declared names, only when the operator declared any and the
        // writable-bind proof held, with no descriptor left resolving to the root or its parent.
        // Absent keeps every start that names a host root unserved, by name.
        exec_writable_roots_host: (writable_bind && !config.writable_roots.is_empty()).then(|| {
            let mut names: Vec<String> = config
                .writable_roots
                .iter()
                .map(|root| root.name.clone())
                .collect();
            names.sort();
            names
        }),
        // ADR 0038 kind 2: only when this host materializes Git workspaces (`workspace.git`) and
        // the same writable-bind proof held. Absent keeps every start that names a Git root
        // unserved, by name.
        exec_writable_roots_git: (writable_bind && workspace_git).then_some(true),
        exec_resource_usage: resource_usage.filter(|_| exec),
        metrics_stream: (exec && resource_usage.is_some()).then_some(MetricsStreamFacts {
            sample_interval_ms: substrate_wire::RESOURCE_USAGE_SAMPLE_INTERVAL_MS,
            latest_wins: true,
            replay: false,
        }),
        // ADR 0042: each upgraded stream family's caps, lifetime and refusal, published beside
        // the stream it bounds. The event stream is always served; the metrics stream exactly
        // when `metrics.stream` is published; a session attachment exactly when an exec can run.
        events_stream_bounds: Some(substrate_wire::StreamBoundsFacts::events()),
        metrics_stream_bounds: (exec && resource_usage.is_some())
            .then(substrate_wire::StreamBoundsFacts::metrics),
        sessions_attachment_bounds: exec.then(substrate_wire::AttachmentBoundsFacts::sessions),
        exec_egress_apertures: egress_apertures,
        secrets_slots,
        sessions_pty,
        sessions_unrecorded: exec.then_some(true),
        snapshot_provenance_events: Some(config.snapshot_provenance_events),
        // ADR 0036 S2: published only when the composition root proved the host-process
        // supervisor's cgroups usable and serves the personal Unix socket alone.
        process_host: config.host_processes.then_some(true),
        confinement_exec_denied_paths: None,
    };
    let mut facts = facts;
    publish_confinement(&mut facts, &exec_lists);
    let withheld = withheld_on_the_wire(config.exec_gate.is_some(), &facts, &exec_lists);
    let driver_version = env!("CARGO_PKG_VERSION");
    let snapshot = snapshot_identity(&SnapshotMaterial {
        adapter: AdapterName::Linux,
        driver: HostDriverKind::Host,
        driver_version,
        config_generation: config.config_generation,
        probed_at,
        facts: &facts,
        backend: &backend,
        exec_lists: &exec_lists,
    });
    Ok(Probed {
        snapshot: CapabilitySnapshot {
            snapshot,
            driver: HostDriverKind::Host,
            driver_version: driver_version.to_owned(),
            config_generation: config.config_generation,
            probed_at,
            valid_until: None,
            facts,
            withheld,
        },
        exec_lists,
        images,
    })
}

fn snapshot_identity(material: &SnapshotMaterial<'_>) -> String {
    let serialized = serde_json::to_vec(material).expect("capability snapshot material serializes");
    format!("sha256:{}", hex::encode(Sha256::digest(serialized)))
}

/// Publishes the `linux` adapter's family and property facts (design 30 § 4.3) from the proofs
/// already probed above, and from nothing else: each one is exactly a clause of
/// `confinement::linux::proof`, which the probe tests hold this function to. A fact is `true` or
/// absent, never `false`, so an unproved clause leaves its fact unpublished.
fn publish_confinement(facts: &mut CapabilityFacts, exec_lists: &ExecListProof) {
    let held = |proved: bool| proved.then_some(true);
    // The confinement floor every exec rides: argv-only spawning inside the bubblewrap namespaces
    // (`exec.argv-only`, `exec.namespaces`), proved by `probe_bubblewrap`, cgroup delegation and
    // `close_range` together.
    let floor = facts.exec_argv_only == Some(true) && facts.exec_namespaces.is_some();
    // `exec.cgroup-limits` with all three controllers: the per-exec cgroup `probe_cgroup` proved.
    let limits = facts
        .exec_cgroup_limits
        .as_ref()
        .is_some_and(|limits| limits.processes && limits.memory && limits.cpu);
    // process-run, process-watch and wait: the floor starts, observes and reaps a run.
    facts.confinement_family_process_run = held(floor);
    facts.confinement_family_process_watch = held(floor);
    facts.confinement_family_wait = held(floor);
    // output-read: the floor plus the bounded output store `exec.output-limit-bytes` publishes.
    facts.confinement_family_output_read = held(floor && facts.exec_output_limit_bytes.is_some());
    // workspace: `openat2(RESOLVE_BENEATH)` guarded I/O (`workspace.guarded-io`).
    facts.confinement_family_workspace = held(facts.workspace_guarded_io == Some(true));
    // filesystem-view: read-only roots and read-only files, each proved in a throwaway sandbox
    // (ADR 0010, ADR 0033).
    facts.confinement_family_filesystem_view =
        held(facts.exec_read_only_roots.is_some() && facts.exec_read_only_files.is_some());
    // network-egress: declared destination-bound apertures whose mechanism was proved (design 10).
    facts.confinement_family_network_egress = held(facts.exec_egress_apertures.is_some());
    // network-ingress: no adapter serves it yet (ADR 0044 decision 5), so it is never published.
    facts.confinement_family_network_ingress = None;
    facts.confinement_family_limits = held(limits);
    // audit: `spec/confinement` declares it served by every adapter (its OpenAdapter notes).
    facts.confinement_family_audit = Some(true);
    // paths-are-host-paths and sealed-paths are not proved under `linux` (the S0 story), and no
    // story declares private-tmpdir for it (`spec/confinement` UNMAPPED).
    facts.confinement_paths_are_host_paths = None;
    // whole-tree-kill: `cgroup.kill` on the run's own cgroup (`exec.cgroup-kill`).
    facts.confinement_whole_tree_kill = held(facts.exec_cgroup_kill == Some(true));
    // ipc-socket-allowlist: ADR 0039's seccomp socket filter, installed with the floor.
    facts.confinement_ipc_socket_allowlist = held(floor);
    // ipc-signals-contained: the floor's private PID namespace (`exec.namespaces.pid`).
    facts.confinement_ipc_signals_contained = held(
        floor
            && facts
                .exec_namespaces
                .as_ref()
                .is_some_and(|namespaces| namespaces.pid),
    );
    facts.confinement_sealed_paths = None;
    // exec-subpaths and exec-denied-paths: the driver's own probes of the executable gate, on
    // the floor, and no entry of the open for the fact (design 35 D14 and D27). A wire start
    // carries both lists in its sandbox (design 37 § 5), so both are published where proved.
    let withheld =
        |fact: crate::confinement::Fact| exec_lists.withheld.iter().any(|entry| entry.fact == fact);
    let subpaths =
        floor && exec_lists.subpaths && !withheld(crate::confinement::Fact::ExecSubpaths);
    facts.confinement_exec_subpaths = held(subpaths);
    facts.confinement_exec_denied_paths = held(
        subpaths && exec_lists.denied_paths && !withheld(crate::confinement::Fact::ExecDeniedPaths),
    );
    facts.confinement_private_tmpdir = None;
}

/// The snapshot's `withheld` (design 37 § 8): for each executable-list fact the snapshot does
/// not publish, the open's entries for it, each distinct fact, configuration field and cause
/// once and no path or file-system type. Empty where no helper is configured: a capability
/// that was not configured was not withheld.
fn withheld_on_the_wire(
    configured: bool,
    facts: &CapabilityFacts,
    exec_lists: &ExecListProof,
) -> Vec<substrate_wire::WithheldFact> {
    use substrate_wire::{WithheldAddress, WithheldCause, WithheldFact, WithheldFactName};
    if !configured {
        return Vec::new();
    }
    let fact = |fact: &crate::confinement::Fact| match fact {
        crate::confinement::Fact::ExecSubpaths => Some(WithheldFactName::ExecSubpaths),
        crate::confinement::Fact::ExecDeniedPaths => Some(WithheldFactName::ExecDeniedPaths),
        _ => None,
    };
    substrate_wire::withheld_facts(exec_lists.withheld.iter().filter_map(|entry| {
        let fact = fact(&entry.fact).filter(|name| !facts.proves(name.property()))?;
        let cause = WithheldCause::ALL
            .into_iter()
            .find(|cause| cause.name() == entry.cause)?;
        let address = WithheldAddress::ALL
            .into_iter()
            .find(|address| address.name() == entry.address)?;
        Some(WithheldFact {
            fact,
            cause,
            address,
        })
    }))
}

/// The floor's argv around one throwaway run that starts from the executable gate's sealed bytes
/// (design 35 D15): the namespaces, the base system directories, `extra` and the helper bound at
/// its mount from `gate`, a descriptor the spawned bubblewrap inherits.
fn exec_gate_sandbox(
    config: &HostConfig,
    gate: &std::os::fd::OwnedFd,
    extra: &[String],
) -> Command {
    let mut inherited = vec![gate.as_raw_fd()];
    inherited.extend(
        extra
            .windows(2)
            .filter(|pair| pair[0].ends_with("-fd"))
            .filter_map(|pair| pair[1].parse::<std::os::fd::RawFd>().ok()),
    );
    let mut command = Command::new(&config.bubblewrap);
    // SAFETY: `pre_exec` runs after the fork and calls only async-signal-safe `fcntl`; the vector
    // is built before the fork and only read after it.
    unsafe {
        command.pre_exec(move || crate::process::inherit(&inherited));
    }
    command
        .env_clear()
        .args(crate::process::USER_NAMESPACE_ARGV)
        .args([
            "--unshare-ipc",
            "--unshare-pid",
            "--unshare-net",
            "--unshare-uts",
            "--new-session",
            "--die-with-parent",
            "--clearenv",
            "--ro-bind",
            "/usr",
            "/usr",
            "--ro-bind-try",
            "/bin",
            "/bin",
            "--ro-bind-try",
            "/lib",
            "/lib",
            "--ro-bind-try",
            "/lib64",
            "/lib64",
            "--ro-bind-try",
            "/etc/alternatives",
            "/etc/alternatives",
            "--proc",
            "/proc",
            "--dev",
            "/dev",
            "--tmpfs",
            "/tmp",
        ])
        .args(extra)
        .args(crate::exec_gate::bind_args(gate.as_raw_fd()))
        .stdin(Stdio::null())
        .stderr(Stdio::null());
    command
}

/// Design 35 D19: the helper, started in a throwaway sandbox from its sealed bytes and never
/// outside one, must answer `--version` with the protocol line.
///
/// # Errors
///
/// `config.exec-gate-unserved`, naming the configured path.
pub(crate) fn check_exec_gate_protocol(
    config: &HostConfig,
    gate: &ExecGate,
) -> Result<(), DriverError> {
    let path = config.exec_gate.as_deref().unwrap_or_else(|| Path::new(""));
    let answered = gate.reopen().and_then(|descriptor| {
        exec_gate_sandbox(config, &descriptor, &[])
            .args(["--", crate::exec_gate::GATE_MOUNT, "--version"])
            .stdout(Stdio::piped())
            .output()
    });
    match answered {
        Ok(output) => {
            crate::exec_gate::check_protocol(path, output.status.success(), &output.stdout)
        }
        Err(_) => crate::exec_gate::check_protocol(path, false, &[]),
    }
}

/// The host's copy of a base tool the allow-list probe copies into its workspace.
fn base_tool(name: &str) -> Option<PathBuf> {
    ["/usr/bin", "/bin"]
        .iter()
        .map(|directory| Path::new(directory).join(name))
        .find(|path| path.is_file())
}

/// What the allow-list probe names as the run's `LD_PRELOAD`: a path in the workspace that names
/// no file, so a loader that reads the variable loads nothing.
const PROBE_PRELOAD: &str = "/workspace/no-such-preload";

/// What the two runs of the allow-list probe showed (design 35 § 9).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct ListProbe {
    /// The exit status of the run whose variable was an operand of the helper.
    operand: Option<i32>,
    /// Whether that run's link exists on the host.
    linked: bool,
    /// The exit status of the run whose variable was set for the helper's own start.
    own: Option<i32>,
    /// Whether that run's link exists on the host: whether anything was executed.
    own_linked: bool,
}

impl ListProbe {
    /// Every half held. The first run ended 0 and linked: the list allowed and refused what it
    /// must, with the variable in the program's environment. The second ended with the
    /// helper's own status 125 and linked nothing: a variable in the helper's own process
    /// started no program.
    fn held(self) -> bool {
        self.operand == Some(0) && self.linked && self.own == Some(125) && !self.own_linked
    }
}

/// Proves the allow-list in two throwaway runs, as a start applies it (design 35 D15): the
/// helper bound from the sealed bytes and given the arguments of D24, with `allowed` as the list.
///
/// Each half must hold. What the list allows happened: `allowed/true` ran, and `allowed/ln`
/// linked a file between two unlisted directories, which needs the refer rule and so Landlock
/// ABI 2 (D8). What it refuses did not: `outside/true` and the base system's own `true` each
/// ended the shell's attempt with status 126. The link is then read on the host. A kernel
/// without Landlock, a helper that does not restrict and a bubblewrap that cannot bind the bytes
/// all answer `false`; no kernel version or ABI number is read.
///
/// **The preload half** (D28, § 9).
///
/// - The first run is given `LD_PRELOAD` as a variable, the way a start gives its variables: as
///   an `--env` operand of the helper, with none set for bubblewrap. Both halves above are
///   decided with that variable named, and the shell must find it in its own environment.
/// - The second run sets the same variable for the helper's own start, with bubblewrap's
///   `--setenv`, which is what a start did before D28. The helper must execute nothing: exit
///   status 125, and the name its script would link does not exist on the host.
///
/// This proves the helper's part of D28 with the binary this host was configured with. It does
/// not prove a constructor: the driver has no compiler at open, the value names no object, and a
/// loader given it reports that and goes on, so standard error is discarded. An object that acts
/// is the lane's case. Nor does it prove the driver's part, that a start gives bubblewrap no
/// `--setenv`: the probe builds its own arguments, and a unit test holds the start's.
pub(crate) fn probe_exec_subpaths(config: &HostConfig, gate: &ExecGate) -> bool {
    let (Some(host_true), Some(host_ln)) = (base_tool("true"), base_tool("ln")) else {
        return false;
    };
    let Ok(root) = tempfile::tempdir() else {
        return false;
    };
    let workspace = root.path().join("workspace");
    let staged = ["allowed", "outside", "elsewhere"]
        .iter()
        .all(|name| std::fs::create_dir_all(workspace.join(name)).is_ok())
        && std::fs::copy(&host_true, workspace.join("allowed/true")).is_ok()
        && std::fs::copy(&host_ln, workspace.join("allowed/ln")).is_ok()
        && std::fs::copy(&host_true, workspace.join("outside/true")).is_ok();
    if !staged {
        return false;
    }
    let Ok(pinned) = crate::fs::pin_workspace_directory(&workspace) else {
        return false;
    };
    let Ok(access) = crate::process::ProcessRuntime::prepare_workspace_access(
        &pinned,
        &substrate_wire::WorkspaceAccess::ReadWrite,
    ) else {
        return false;
    };
    drop(pinned);
    let Ok(lists) = crate::exec_gate::plan(
        gate,
        crate::exec_gate::Caller::Adapter,
        &["allowed".to_owned()],
        &[],
        "/bin/sh",
        &crate::exec_gate::View {
            workspace: access.root(),
            read_only_roots: &[],
            read_only_files: &[],
            writable_roots: &[],
            scratch: false,
        },
        config,
    ) else {
        return false;
    };
    let script = format!(
        "allowed/true || exit 11; \
         outside/true 2>/dev/null; [ $? -eq 126 ] || exit 12; \
         {} 2>/dev/null; [ $? -eq 126 ] || exit 13; \
         allowed/ln outside/true elsewhere/linked || exit 14; \
         [ \"$LD_PRELOAD\" = {PROBE_PRELOAD} ] || exit 15",
        host_true.display()
    );
    let variables = [("LD_PRELOAD".to_owned(), PROBE_PRELOAD.to_owned())];
    // One run: `before` is what bubblewrap is given ahead of its own `--`. Each run opens the
    // sealed bytes anew, as a start does: bubblewrap reads the descriptor to its end.
    let run = |before: &[&str], options: Vec<String>, script: &str| {
        let descriptor = gate.reopen().ok()?;
        exec_gate_sandbox(config, &descriptor, &access.bind_args())
            .args(before)
            .args(["--chdir", "/workspace", "--", crate::exec_gate::GATE_MOUNT])
            .args(options)
            .args(["/bin/sh", "-c", script])
            .stdout(Stdio::null())
            .status()
            .ok()
            .and_then(|status| status.code())
    };
    let operand = run(&[], lists.options_with(&variables), &script);
    let linked = workspace.join("elsewhere/linked").is_file();
    let own = run(
        &["--setenv", "LD_PRELOAD", PROBE_PRELOAD],
        lists.options(),
        "allowed/ln outside/true elsewhere/second",
    );
    let seen = ListProbe {
        operand,
        linked,
        own,
        own_linked: workspace
            .join("elsewhere/second")
            .symlink_metadata()
            .is_ok(),
    };
    drop(access);
    seen.held()
}

/// Where the deny probe binds a directory no entry lists, beneath its listed `apart`: the
/// mount beneath a listed directory of D30, relative to the workspace.
const PROBE_HELD_MOUNT: &str = "apart/held";

/// What the deny probe's run executes: each line ends the shell with a status of its own
/// where what the lists allow did not happen, or what they refuse did.
const PROBE_DENY_SCRIPT: &str = "allowed/true || exit 21; \
     /second/true 2>/dev/null; [ $? -eq 126 ] || exit 22; \
     allowed/sub/true 2>/dev/null; [ $? -eq 126 ] || exit 23; \
     allowed/sub/again 2>/dev/null; [ $? -eq 126 ] || exit 24; \
     apart/held/tool 2>/dev/null; [ $? -eq 126 ] || exit 25; \
     apart/held/other || exit 26";

/// Proves the deny-list in one throwaway run, as a start applies it (design 35 D15, § 9).
///
/// The workspace holds `allowed/true` and `allowed/sub/true`, with `allowed/sub/again` a hard
/// link to the latter. `allowed` is the allow-list. `allowed/sub` is bound a second time at
/// `/second`, and the deny-list is `/second/true`: the entry names the file only through the
/// second mount, which shows a part of the listed directory. That is the shape the text of
/// two paths and the ancestors of the entry in the view both get wrong (K2, K5), so the run
/// proves the helper's place handling (D25) and does not assume it.
///
/// **A mount beneath a listed directory** (D30). `outside/held` holds `tool` and `other`
/// and is bound at `apart/held`, beneath a second listed directory, `apart`, and the
/// deny-list also names `apart/held/tool`. By place that file is in `outside/held`, which no
/// entry lists, and the kernel grants what is mounted beneath a directory that has a rule. So
/// a helper that compares places alone writes one rule on `apart`, and the denied file runs:
/// the run proves that the helper found the mount in the table this bubblewrap writes and
/// expanded the directory. The mount is beneath a listed directory of its own because
/// `allowed` is expanded for `/second/true` in any case, and the expansion already gave a
/// mount point among its entries the place of its own row.
///
/// Each half must hold. `allowed/true` and `apart/held/other` ran. `/second/true`,
/// `allowed/sub/true`, which is the same file under its listed name, `allowed/sub/again`,
/// another name of it, and `apart/held/tool` each ended the shell's attempt with status 126.
/// Any other outcome, a helper that takes no `--deny` among them, answers `false`.
pub(crate) fn probe_exec_denied_paths(config: &HostConfig, gate: &ExecGate) -> bool {
    const SECOND: &str = "/second";
    let Some(host_true) = base_tool("true") else {
        return false;
    };
    let Ok(root) = tempfile::tempdir() else {
        return false;
    };
    let workspace = root.path().join("workspace");
    let sub = workspace.join("allowed/sub");
    let held = workspace.join("outside/held");
    let staged = std::fs::create_dir_all(&sub).is_ok()
        && std::fs::create_dir_all(&held).is_ok()
        && std::fs::create_dir_all(workspace.join(PROBE_HELD_MOUNT)).is_ok()
        && std::fs::copy(&host_true, workspace.join("allowed/true")).is_ok()
        && std::fs::copy(&host_true, sub.join("true")).is_ok()
        && std::fs::hard_link(sub.join("true"), sub.join("again")).is_ok()
        && std::fs::copy(&host_true, held.join("tool")).is_ok()
        && std::fs::copy(&host_true, held.join("other")).is_ok();
    let (Some(sub), Some(held)) = (
        sub.to_str().filter(|_| staged),
        held.to_str().filter(|_| staged),
    ) else {
        return false;
    };
    let Ok(pinned) = crate::fs::pin_workspace_directory(&workspace) else {
        return false;
    };
    let Ok(access) = crate::process::ProcessRuntime::prepare_workspace_access(
        &pinned,
        &substrate_wire::WorkspaceAccess::ReadWrite,
    ) else {
        return false;
    };
    drop(pinned);
    let Ok(mut lists) = crate::exec_gate::plan(
        gate,
        crate::exec_gate::Caller::Adapter,
        &["allowed".to_owned(), "apart".to_owned()],
        &[],
        "/bin/sh",
        &crate::exec_gate::View {
            workspace: access.root(),
            read_only_roots: &[],
            read_only_files: &[],
            writable_roots: &[],
            scratch: false,
        },
        config,
    ) else {
        return false;
    };
    // The two mounts are the probe's own, not mounts a profile can declare, so their entries
    // are written here: each shows something a run can write, and is opened `beneath`.
    let beneath = |root: &str, rel: &str| {
        substrate_exec_gate::Located::new(substrate_exec_gate::Class::Beneath, root, rel)
    };
    let (Ok(second), Ok(held_tool)) = (
        beneath(SECOND, "true"),
        beneath(
            substrate_wire::EXEC_WORKSPACE_MOUNT,
            &format!("{PROBE_HELD_MOUNT}/tool"),
        ),
    ) else {
        return false;
    };
    lists.deny.extend([second, held_tool]);
    lists.writable.push(SECOND.to_owned());
    let mut binds = access.bind_args();
    binds.extend(["--ro-bind".to_owned(), sub.to_owned(), SECOND.to_owned()]);
    binds.extend([
        "--ro-bind".to_owned(),
        held.to_owned(),
        format!(
            "{}/{PROBE_HELD_MOUNT}",
            substrate_wire::EXEC_WORKSPACE_MOUNT
        ),
    ]);
    let Ok(descriptor) = gate.reopen() else {
        return false;
    };
    let status = exec_gate_sandbox(config, &descriptor, &binds)
        .args(["--chdir", "/workspace", "--", crate::exec_gate::GATE_MOUNT])
        .args(lists.options())
        .args(["/bin/sh", "-c", PROBE_DENY_SCRIPT])
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status();
    drop(access);
    status.is_ok_and(|status| status.code() == Some(0))
}

/// Proves ADR 0023's mount ordering in a disposable tree rather than publishing it from a
/// bubblewrap version or a constant, through the driver's own pinning and descriptor binds — and
/// that the program holds none of those descriptors: none resolves to the workspace or the subtree,
/// and a write through every descriptor it holds lands nowhere in the workspace.
fn probe_workspace_scoped_write(config: &HostConfig) -> bool {
    let Ok(root) = tempfile::tempdir() else {
        return false;
    };
    let workspace = root.path().join("workspace");
    let allowed = workspace.join("allowed");
    let blocked = workspace.join("blocked");
    if std::fs::create_dir_all(&allowed).is_err() || std::fs::create_dir_all(&blocked).is_err() {
        return false;
    }
    let Ok(root) = crate::fs::pin_workspace_directory(&workspace) else {
        return false;
    };
    let Ok(pinned) = crate::process::ProcessRuntime::prepare_workspace_access(
        &root,
        &substrate_wire::WorkspaceAccess::Scoped {
            writable_subtrees: vec!["allowed".to_owned()],
        },
    ) else {
        return false;
    };
    let descriptors = pinned.raw_fds();
    let script = format!(
        "echo yes >allowed/probe && ! echo no >blocked/probe && ! echo no >root-probe && {}",
        crate::process::no_descriptor_resolves_to(
            &["/workspace", "/workspace/allowed"],
            "/descriptor-probe"
        )
    );
    let mut command = Command::new(&config.bubblewrap);
    // SAFETY: `pre_exec` runs after the fork and calls only async-signal-safe `fcntl`; the vector is
    // built before the fork and only read after it.
    unsafe {
        command.pre_exec(move || crate::process::inherit(&descriptors));
    }
    let status = command
        .env_clear()
        .args(crate::process::USER_NAMESPACE_ARGV)
        .args([
            "--unshare-ipc",
            "--unshare-pid",
            "--unshare-net",
            "--unshare-uts",
            "--new-session",
            "--die-with-parent",
            "--clearenv",
            "--ro-bind",
            "/usr",
            "/usr",
            "--ro-bind-try",
            "/bin",
            "/bin",
            "--ro-bind-try",
            "/lib",
            "/lib",
            "--ro-bind-try",
            "/lib64",
            "/lib64",
            "--proc",
            "/proc",
            "--dev",
            "/dev",
        ])
        .args(pinned.bind_args())
        .args(["--chdir", "/workspace", "--", "/bin/sh", "-c"])
        .arg(script)
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status();
    drop(pinned);
    status.is_ok_and(|status| status.success())
        && !workspace.join("descriptor-probe").exists()
        && !allowed.join("descriptor-probe").exists()
        && allowed.join("probe").is_file()
        && !blocked.join("probe").exists()
        && !workspace.join("root-probe").exists()
}

/// The exact counters a delegation root proves, or nothing.
///
/// CPU, memory and process counters are the floor: any one missing withholds the whole fact
/// (invariant 3). Block I/O is published as observed (ADR 0032): `true` only when the root enables
/// the `io` controller for its children, which is what puts `io.stat` in every exec cgroup. A
/// systemd-delegated user scope carries `cpu memory pids` and no `io`, and still serves the rest.
fn probe_resource_usage(config: &HostConfig) -> Option<ResourceUsageFacts> {
    let root = config.cgroup_root.as_ref()?;
    [
        "cpu.stat",
        "memory.current",
        "memory.peak",
        "memory.events",
        "pids.current",
        "pids.peak",
        "pids.events",
    ]
    .iter()
    .all(|name| root.join(name).is_file())
    .then(|| ResourceUsageFacts {
        wall_time: true,
        cpu_time: true,
        memory_current: true,
        memory_peak: true,
        processes_current: true,
        processes_peak: true,
        process_limit_hits: true,
        memory_oom_kills: true,
        block_io: std::fs::read_to_string(root.join("cgroup.subtree_control"))
            .is_ok_and(|enabled| enabled.split_whitespace().any(|item| item == "io")),
    })
}

/// How long before the probe began the bubblewrap binary's change time must lie for its stamp to
/// stand in for rereading it. A write lands in a timestamp tick (a jiffy on most local
/// filesystems; two seconds bounds the coarsest common modification-time granularity), so a write
/// after the probe can share the probed change time only when the probed change was itself that
/// recent.
pub(crate) const BACKEND_STAMP_SETTLE: std::time::Duration = std::time::Duration::from_secs(2);

/// What `stat` says about the bubblewrap binary: everything an in-place write, a `touch`, a
/// rename over it or a mount over it moves. On a filesystem whose change time the kernel maintains,
/// it cannot be set from userspace, so a rewrite that restores size and modification time still
/// moves it. A filesystem that supplies or caches its own attributes (FUSE, NFS) or keeps no
/// separate change time does not give that guarantee; the bubblewrap binary belongs on a local
/// filesystem.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct FileStamp {
    device: u64,
    inode: u64,
    size: u64,
    modified: (i64, i64),
    changed: (i64, i64),
}

impl FileStamp {
    fn of(metadata: &std::fs::Metadata) -> Self {
        Self {
            device: metadata.dev(),
            inode: metadata.ino(),
            size: metadata.len(),
            modified: (metadata.mtime(), metadata.mtime_nsec()),
            changed: (metadata.ctime(), metadata.ctime_nsec()),
        }
    }

    /// Whether the change time lies at least [`BACKEND_STAMP_SETTLE`] before `instant`.
    fn settled_before(&self, instant: std::time::SystemTime) -> bool {
        let Ok(seconds) = u64::try_from(self.changed.0) else {
            return false;
        };
        let Ok(nanos) = u32::try_from(self.changed.1) else {
            return false;
        };
        let changed = std::time::UNIX_EPOCH + std::time::Duration::new(seconds, nanos);
        changed
            .checked_add(BACKEND_STAMP_SETTLE)
            .is_some_and(|settled| settled <= instant)
    }
}

/// The backend binding admitted at startup, with the bubblewrap stamp its hash was read under.
/// `stamp` is absent when the binary changed while it was read or too close to the probe; every
/// recheck then rehashes.
#[derive(Debug, Clone)]
pub(crate) struct ProbedBackend {
    binding: BackendBinding,
    stamp: Option<FileStamp>,
}

/// The full startup probe of the backend: the binary is read and hashed, between two `stat`s of
/// it.
pub(crate) fn probe_backend(
    config: &HostConfig,
    exec_gate_sha256: Option<&str>,
) -> Option<ProbedBackend> {
    let started = std::time::SystemTime::now();
    let (path, before) = bubblewrap_file(config)?;
    let sha256 = bubblewrap_sha256(&path)?;
    let after = bubblewrap_file(config);
    let stamp = FileStamp::of(&before);
    let stamp = after
        .filter(|(again, metadata)| *again == path && FileStamp::of(metadata) == stamp)
        .and(stamp.settled_before(started).then_some(stamp));
    Some(ProbedBackend {
        binding: bind(&path, &before, sha256, config, exec_gate_sha256)?,
        stamp,
    })
}

/// Whether the backend still is the one `probed` admitted. The binary is reread and rehashed
/// unless its stamp equals the trusted probed stamp; metadata that cannot be read refuses.
pub(crate) fn backend_unchanged(config: &HostConfig, probed: &ProbedBackend) -> bool {
    let Some((path, metadata)) = bubblewrap_file(config) else {
        return false;
    };
    let sha256 = if probed.stamp == Some(FileStamp::of(&metadata)) {
        probed.binding.bubblewrap_sha256.clone()
    } else {
        let Some(sha256) = bubblewrap_sha256(&path) else {
            return false;
        };
        sha256
    };
    // The gate's bytes were sealed at open and are never read again: its hash is carried over.
    bind(
        &path,
        &metadata,
        sha256,
        config,
        probed.binding.exec_gate_sha256.as_deref(),
    )
    .is_some_and(|current| current == probed.binding)
}

fn bubblewrap_file(config: &HostConfig) -> Option<(PathBuf, std::fs::Metadata)> {
    let path = config.bubblewrap.canonicalize().ok()?;
    let metadata = std::fs::metadata(&path).ok()?;
    (metadata.is_file() && metadata.len() <= MAX_BACKEND_BINARY_BYTES).then_some((path, metadata))
}

fn bubblewrap_sha256(path: &Path) -> Option<String> {
    let bubblewrap = std::fs::read(path).ok()?;
    (u64::try_from(bubblewrap.len()).ok()? <= MAX_BACKEND_BINARY_BYTES)
        .then(|| hex::encode(Sha256::digest(bubblewrap)))
}

pub(crate) fn backend_binding(
    config: &HostConfig,
    exec_gate_sha256: Option<&str>,
) -> Option<BackendBinding> {
    let (path, metadata) = bubblewrap_file(config)?;
    let sha256 = bubblewrap_sha256(&path)?;
    bind(&path, &metadata, sha256, config, exec_gate_sha256)
}

fn bind(
    bubblewrap_path: &Path,
    bubblewrap_metadata: &std::fs::Metadata,
    bubblewrap_sha256: String,
    config: &HostConfig,
    exec_gate_sha256: Option<&str>,
) -> Option<BackendBinding> {
    let cgroup_root = config.cgroup_root.as_ref()?.canonicalize().ok()?;
    let cgroup_metadata = std::fs::metadata(&cgroup_root).ok()?;
    if !cgroup_metadata.is_dir() {
        return None;
    }
    let mut controllers = std::fs::read_to_string(cgroup_root.join("cgroup.controllers"))
        .ok()?
        .split_whitespace()
        .map(str::to_owned)
        .collect::<Vec<_>>();
    controllers.sort();
    controllers.dedup();
    if !["cpu", "memory", "pids"]
        .iter()
        .all(|required| controllers.iter().any(|controller| controller == required))
    {
        return None;
    }
    Some(BackendBinding {
        bubblewrap_path: bubblewrap_path.to_string_lossy().into_owned(),
        bubblewrap_sha256,
        bubblewrap_device: bubblewrap_metadata.dev(),
        bubblewrap_inode: bubblewrap_metadata.ino(),
        cgroup_root: cgroup_root.to_string_lossy().into_owned(),
        cgroup_device: cgroup_metadata.dev(),
        cgroup_inode: cgroup_metadata.ino(),
        controllers,
        exec_gate_sha256: exec_gate_sha256.map(str::to_owned),
    })
}

/// Whether this host can serve explicit leases: its boot id and uptime read as a lease clock needs
/// them. Every driver the daemon runs publishes `leases.explicit` from this, because the daemon,
/// not the driver, keeps lease time.
pub fn probe_lease_clock() -> bool {
    let boot_id = std::fs::read_to_string("/proc/sys/kernel/random/boot_id");
    let uptime = std::fs::read_to_string("/proc/uptime");
    boot_id.is_ok_and(|value| {
        let value = value.trim();
        !value.is_empty()
            && value
                .bytes()
                .all(|byte| byte.is_ascii_hexdigit() || byte == b'-')
    }) && uptime.is_ok_and(|value| {
        value
            .split_whitespace()
            .next()
            .is_some_and(|seconds| seconds.parse::<f64>().is_ok_and(f64::is_finite))
    })
}

fn probe_bubblewrap(config: &HostConfig) -> bool {
    // GNU netcat accepts `-U` as an unknown option, while OpenBSD netcat uses it for Unix sockets.
    // Socat's address form is stable and names the socket family explicitly, so the probe cannot
    // mistake a command-line refusal for the seccomp refusal it is measuring.
    let socat = Path::new("/usr/bin/socat");
    if !config.bubblewrap.is_file() || !socat.is_file() {
        return false;
    }
    // The sentinel's path is measured against `sun_path` before it binds, in a private directory
    // that fits whatever `TMPDIR` is (`crate::private_socket`). A socket that cannot be placed
    // still withholds the floor, and the reason is logged with the length and the limit, so a
    // daemon refusing every exec says why instead of looking like a host without confinement.
    let sentinel = match crate::private_socket::bind_private("host.sock") {
        Ok(sentinel) => sentinel,
        Err(reason) => {
            tracing::warn!(
                %reason,
                "confinement floor withheld: the probe's sentinel socket could not be bound"
            );
            return false;
        }
    };
    // One sandbox per family the profile refuses, and the floor needs **both**. The Unix one is
    // what this probe has always measured; the vsock one is review finding 7's, and it is here
    // rather than only in `seccomp::tests` because this is the probe that gates every exec fact:
    // a backend or a kernel that lets a confined child open a CID to the hypervisor side leaves
    // `exec` false and every fact hanging off it absent, refusing each exec by name instead of
    // serving one from a sandbox whose network namespace confines nothing (invariant 3).
    //
    // Short-circuiting on the first family is deliberate: a floor already lost is not measured
    // further, and a second spawn would report nothing the first has not.
    //
    // A fresh profile per spawn, never one file reused. The descriptor is inherited, so the two
    // children would share one file offset and the second would read a program of zero bytes.
    REFUSED_FAMILY_SENTINELS
        .into_iter()
        .all(|(family, target)| {
            let Ok(seccomp) = crate::seccomp::profile() else {
                return false;
            };
            let Ok(output) = bubblewrap_probe_command(
                &config.bubblewrap,
                sentinel.directory(),
                seccomp.as_raw_fd(),
                target,
            )
            .output() else {
                return false;
            };
            // Socat names the family, the type and the protocol of the call that failed, so this
            // cannot be satisfied by a `connect(2)` refusal from a socket the profile let through.
            !output.status.success()
                && String::from_utf8_lossy(&output.stderr)
                    .contains(&format!("socket({family}, 1, 0): Permission denied"))
        })
}

/// The families this probe measures in a real sandbox, and the socat address that reaches each.
///
/// Not every family the profile refuses can be here — socat has no address form for the Qualcomm
/// IPC router — so `every_refused_family_is_measured_here_or_recorded_as_instrument_less` below
/// asserts that each one is either in this list or in the recorded exception beside it. That is
/// the difference between a probe that covers two families and a probe that is *known* to.
const REFUSED_FAMILY_SENTINELS: [(libc::c_int, &str); 2] = [
    (libc::AF_UNIX, "UNIX-CONNECT:/runtime/sentinel/host.sock"),
    (libc::AF_VSOCK, VSOCK_SENTINEL),
];

/// The vsock address the confinement-floor probe asks for.
///
/// CID 2 is the host side of a vsock transport and the port is arbitrary: the probe measures
/// whether `socket(2)` is refused, so no address it could reach or fail to reach changes what it
/// observes.
const VSOCK_SENTINEL: &str = "VSOCK-CONNECT:2:1234";

/// The argv `probe_bubblewrap` measures the confinement floor with, built and returned rather than
/// built and spawned.
///
/// Split out so the two options this unit added are pinned by a case that needs neither `socat`
/// nor a backend on disk. `probe_bubblewrap` returns before it spawns on a host without
/// `/usr/bin/socat`, so every guard that drove it — the stubs below and the recording backend
/// alike — was silently conditional on socat being installed, and deleting
/// `--assert-userns-disabled` left a socat-less host's whole package gate green.
fn bubblewrap_probe_command(
    bubblewrap: &Path,
    sentinel: &Path,
    seccomp_fd: std::os::fd::RawFd,
    target: &str,
) -> Command {
    let mut command = Command::new(bubblewrap);
    command
        .env_clear()
        .args(crate::process::USER_NAMESPACE_ARGV)
        .args([
            "--unshare-ipc",
            "--unshare-pid",
            "--unshare-net",
            "--unshare-uts",
            "--new-session",
            "--die-with-parent",
            "--clearenv",
            "--ro-bind",
            "/usr",
            "/usr",
            "--ro-bind-try",
            "/bin",
            "/bin",
            "--ro-bind-try",
            "/lib",
            "/lib",
            "--ro-bind-try",
            "/lib64",
            "/lib64",
            "--proc",
            "/proc",
            "--dev",
            "/dev",
            "--tmpfs",
            "/tmp",
        ])
        // `--disable-userns` is a request; this is the observation. Bubblewrap checks, inside the
        // sandbox it has just built, that a further user namespace is actually refused, and fails
        // the whole spawn when it is not. So a backend too old for either option — or a kernel
        // that would not honour the first — makes this probe answer false, `namespaces` false and
        // `exec` with it, so every fact gated on `exec` is **absent** and each request is refused
        // by name rather than served in a sandbox quietly missing the option (invariant 3).
        //
        // **Not every `exec.*` fact**, and the difference is a client-visible one. Two are
        // published unconditionally above and survive this: `exec_output_limit_bytes`, for the
        // stated reason at `:125` that persisted bounded output stays observable when admission is
        // not, and `exec_max_current`, for which no reason is recorded here. Both are declared
        // configuration bounds rather than proved capabilities, so neither says a sandbox was
        // proved — but a reader who took "the exec facts are withheld" literally would be wrong
        // about them. That they are ungated predates this option and is not changed here.
        //
        // The assertion is only here. In the exec argv the same failure would be a spawn error no
        // contract declares, which is a worse answer than the named refusal a withheld fact gives.
        .arg("--assert-userns-disabled")
        .args(["--dir", "/runtime", "--ro-bind"])
        .arg(sentinel)
        .arg("/runtime/sentinel")
        .arg("--seccomp")
        .arg(seccomp_fd.to_string())
        .args(["--", "/usr/bin/socat", "-"])
        .arg(target)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped());
    command
}

/// The fixed, non-secret string the pass-through probe puts in its sealed memory.
///
/// A constant and never a declared slot value: the probe runs on every capability snapshot, and a
/// probe that carried real material would be the leak ADR 0012 exists to rule out.
const PASSTHROUGH_SENTINEL: &str = "substrate-secret-slot-passthrough";

/// What a probe child reported about the descriptor bubblewrap handed it.
///
/// Every field is read by the child from inside the sandbox and compared against a value the parent
/// declared before the spawn (`crate::secrets::ProbeSlot`). A report that does not parse is a probe
/// that observed nothing, which is why [`ChildObservation::parse`] returns `None` rather than a
/// default.
#[derive(Debug, PartialEq, Eq)]
struct ChildObservation {
    /// The bytes read straight off the declared descriptor.
    value: String,
    /// `sealed` when the child's write to the descriptor was refused, `writable` when it was not.
    write: String,
    /// `readlink /proc/<self>/fd/<target>`: the memfd's name for sealed memory, a path or a socket
    /// for anything bubblewrap might have put there instead.
    link: String,
    /// The inode behind the declared number, from `/proc/<self>/fdinfo/<target>`.
    inode: u64,
    /// Every descriptor the child holds, ascending.
    descriptors: Vec<u32>,
}

impl ChildObservation {
    /// Parses the child's `key=value` lines, or `None` when any of them is missing or unreadable.
    fn parse(stdout: &[u8]) -> Option<Self> {
        let stdout = std::str::from_utf8(stdout).ok()?;
        let field = |name: &str| {
            stdout
                .lines()
                .find_map(|line| line.strip_prefix(name)?.strip_prefix('='))
        };
        let mut descriptors: Vec<u32> = field("fds")?
            .split_whitespace()
            .map(str::parse)
            .collect::<Result<_, _>>()
            .ok()?;
        descriptors.sort_unstable();
        Some(Self {
            value: field("value")?.to_owned(),
            write: field("write")?.to_owned(),
            link: field("link")?.to_owned(),
            // The kernel writes `ino:\t<n>`; the child forwards the field verbatim.
            inode: field("inode")?.trim().parse().ok()?,
            descriptors,
        })
    }
}

/// The shell the probe child runs, reporting one `key=value` line per observation.
///
/// The child cannot issue `fcntl(F_GET_SEALS)` itself — no shell has the call, and
/// `/proc/<pid>/fdinfo` does not carry the seal word — so it reports the *inode* behind its
/// descriptor instead, and the parent reads the seal word off that same inode. Seals are inode
/// state and the declared set closes itself with `F_SEAL_SEAL`, so a child that proves it holds
/// this inode has proved the whole word: no holder, substrate included, can change it afterwards.
/// Requiring an interpreter in the sandbox to make the child issue the call itself would buy no
/// stronger claim and would withhold the fact on every host that has only a shell.
///
/// `/proc/$$` and never `/proc/self`: `readlink` runs in a forked subprocess, where `/proc/self` is
/// that subprocess and not the child.
///
/// `prelude` is empty in the daemon. It is the seam the cases use to build a child the pre-change
/// acceptance passed — one holding a descriptor above the declared set — without a second copy of
/// this script drifting away from the one that runs on every snapshot.
fn probe_child_command(target: std::os::fd::RawFd, prelude: &str) -> String {
    format!(
        r#"{prelude}printf 'value='
cat <&{target}
printf '\nwrite='
if echo x >&{target}; then printf 'writable'; else printf 'sealed'; fi
printf '\nlink=%s\n' "$(readlink /proc/$$/fd/{target})"
printf 'inode='
while IFS= read -r line; do
case $line in ino:*) printf '%s' "${{line#ino:}}";; esac
done < /proc/$$/fdinfo/{target}
printf '\nfds='
for entry in /proc/$$/fd/*; do
[ -L "$entry" ] && printf ' %s' "${{entry##*/}}"
done
printf '\n'
"#
    )
}

/// Proves that a sealed `memfd` crosses bubblewrap at the number it was placed at, carrying the
/// declared seals and nothing else above 2.
///
/// Bubblewrap passing an inherited descriptor through at the same number is *behaviour*, not a
/// documented contract, so it is probed on every capability snapshot rather than assumed
/// (ADR 0012).
fn probe_descriptor_passthrough(config: &HostConfig) -> bool {
    if !config.bubblewrap.is_file() {
        return false;
    }
    let Some(slot) = crate::secrets::probe_slot(PASSTHROUGH_SENTINEL) else {
        return false;
    };
    descriptor_passthrough_holds(config, &slot, "")
}

/// The pass-through condition of `docs/design/11-sealed-secret-slots.md` § 5, clause by clause.
///
/// Every clause compares an observation the child made inside the sandbox against a value the
/// parent declared before the spawn — never a substring of the child's output.
fn descriptor_passthrough_holds(
    config: &HostConfig,
    slot: &crate::secrets::ProbeSlot,
    prelude: &str,
) -> bool {
    let target = slot.target;
    let source = slot.source.as_raw_fd();
    let mut command = Command::new(&config.bubblewrap);
    command
        .env_clear()
        .args(crate::process::USER_NAMESPACE_ARGV)
        .args([
            "--unshare-ipc",
            "--unshare-pid",
            "--unshare-net",
            "--unshare-uts",
            "--new-session",
            "--die-with-parent",
            "--clearenv",
            "--ro-bind",
            "/usr",
            "/usr",
            "--ro-bind-try",
            "/bin",
            "/bin",
            "--ro-bind-try",
            "/lib",
            "/lib",
            "--ro-bind-try",
            "/lib64",
            "/lib64",
            "--proc",
            "/proc",
            "--dev",
            "/dev",
            "--tmpfs",
            "/tmp",
            "--",
            "/bin/sh",
            "-c",
            &probe_child_command(target, prelude),
        ])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    let placements = [(source, target)];
    let retained = [0_u32, 1, 2, u32::try_from(target).unwrap_or(u32::MAX)];
    // SAFETY: the closure runs after fork and calls only async-signal-safe libc entry points on
    // plain descriptor numbers the parent holds open across the fork.
    unsafe {
        command.pre_exec(move || crate::secrets::place_and_close(&placements, &retained));
    }
    let Ok(output) = command.output() else {
        return false;
    };
    let Some(observed) = ChildObservation::parse(&output.stdout) else {
        return false;
    };
    output.status.success()
        // The declared number carries the declared bytes, and refuses a write from inside.
        && observed.value == PASSTHROUGH_SENTINEL
        && observed.write == "sealed"
        // It is *this* sealed memory and not another file that also reads back the sentinel.
        && observed.inode == slot.inode
        && observed.link.starts_with(&slot.link)
        // The same seals: the word read off the inode the child proved it holds, against the set
        // ADR 0012 declares. `F_SEAL_SEAL` is in that set, so the word cannot move afterwards.
        && slot.seals == crate::secrets::SEAL_SET
        // And nothing else above 2.
        && observed.descriptors == retained
}

fn probe_cgroup(config: &HostConfig) -> bool {
    let Some(root) = config.cgroup_root.as_ref() else {
        return false;
    };
    let Some(current) = current_cgroup() else {
        return false;
    };
    let configured = root.canonicalize().ok();
    let current = PathBuf::from("/sys/fs/cgroup").join(current.trim_start_matches('/'));
    if configured
        .as_ref()
        .is_none_or(|root| !current.starts_with(root))
    {
        return false;
    }
    if !root.join("cgroup.procs").is_file() || !root.join("cgroup.controllers").is_file() {
        return false;
    }
    if std::fs::OpenOptions::new()
        .write(true)
        .open(root.join("cgroup.procs"))
        .is_err()
    {
        return false;
    }
    let controllers = std::fs::read_to_string(root.join("cgroup.controllers")).unwrap_or_default();
    if !["cpu", "memory", "pids"]
        .iter()
        .all(|required| controllers.split_whitespace().any(|item| item == *required))
    {
        return false;
    }
    if !std::fs::read_to_string(root.join("cgroup.procs"))
        .is_ok_and(|processes| processes.trim().is_empty())
    {
        return false;
    }
    let enabled = std::fs::read_to_string(root.join("cgroup.subtree_control")).unwrap_or_default();
    if !["cpu", "memory", "pids"]
        .iter()
        .all(|required| enabled.split_whitespace().any(|item| item == *required))
        && std::fs::write(root.join("cgroup.subtree_control"), "+cpu +memory +pids").is_err()
    {
        return false;
    }
    let probe = root.join(format!("probe-{}", ulid::Ulid::generate()));
    if std::fs::create_dir(&probe).is_err() {
        return false;
    }
    let usable = probe.join("cgroup.procs").is_file()
        && probe.join("cgroup.kill").is_file()
        && std::fs::write(probe.join("pids.max"), "4").is_ok()
        && std::fs::write(probe.join("memory.max"), "16777216").is_ok()
        && std::fs::write(probe.join("memory.swap.max"), "0").is_ok()
        // Probed, not assumed: `Cgroup::create` writes this on every exec so an OOM ends the
        // whole tree, and a kernel or delegation root that will not take it leaves `exec` false
        // and every fact gated on it **absent** — each exec then refused by name rather than run
        // in a cgroup whose memory bound kills one process and lets the rest carry on
        // (invariant 3).
        && std::fs::write(probe.join("memory.oom.group"), "1").is_ok()
        && std::fs::write(probe.join("cpu.max"), "10000 100000").is_ok();
    let _ = std::fs::remove_dir(&probe);
    usable
}

fn current_cgroup() -> Option<String> {
    std::fs::read_to_string("/proc/self/cgroup")
        .ok()?
        .lines()
        .find_map(|line| line.strip_prefix("0::").map(ToOwned::to_owned))
}

fn effective_uid() -> libc::uid_t {
    // SAFETY: geteuid takes no arguments and has no preconditions.
    unsafe { libc::geteuid() }
}

fn probe_close_range() -> bool {
    let Ok(file) = std::fs::File::open("/dev/null") else {
        return false;
    };
    let descriptor = std::os::fd::AsRawFd::as_raw_fd(&file);
    // SAFETY: the exact probe descriptor is owned here and intentionally closed by close_range.
    let closed = unsafe {
        libc::syscall(
            libc::SYS_close_range,
            u32::try_from(descriptor).expect("descriptor is non-negative"),
            u32::try_from(descriptor).expect("descriptor is non-negative"),
            0_u32,
        ) == 0
    };
    if closed {
        std::mem::forget(file);
    }
    closed
}

#[cfg(test)]
mod tests {
    use substrate_wire::{ConfinementFamily, ConfinementProperty};

    use super::*;

    #[test]
    fn snapshot_identity_binds_configuration_generation() {
        let mut first = HostConfig::minimum("/does/not/exist");
        first.config_generation = 7;
        let mut second = first.clone();
        second.config_generation = 8;
        assert_ne!(
            probe(&first, false).snapshot,
            probe(&second, false).snapshot
        );
    }

    /// Design 30 § 4.6: the identity binds the opened adapter's name, which the wire never shows,
    /// and the families and properties it proved. Two adapters, or two proofs, are two snapshots,
    /// so a start naming the first is `exec.capability-stale` on a daemon holding the second.
    #[test]
    fn snapshot_identity_binds_the_opened_adapter_and_its_proof() {
        let probed_at = Utc::now();
        let facts = probe(&HostConfig::minimum("/does/not/exist"), true).facts;
        let mut served = facts.clone();
        served.confinement_family_limits = Some(true);
        let identity = |adapter: AdapterName, facts: &CapabilityFacts| {
            snapshot_identity(&SnapshotMaterial {
                adapter,
                driver: HostDriverKind::Host,
                driver_version: "fixture",
                config_generation: 7,
                probed_at,
                facts,
                backend: &None,
                exec_lists: &ExecListProof::default(),
            })
        };
        let linux = identity(AdapterName::Linux, &facts);
        assert_eq!(linux, identity(AdapterName::Linux, &facts));
        assert_ne!(linux, identity(AdapterName::Macos, &facts));
        assert_ne!(linux, identity(AdapterName::Linux, &served));
    }

    /// Design 35 D14 and D20: the identity binds what the probe proved of the executable lists,
    /// which no published fact shows, and the bytes of the helper that proved it.
    #[test]
    fn snapshot_identity_binds_the_exec_list_proof_and_the_gate_bytes() {
        let probed_at = Utc::now();
        let facts = probe(&HostConfig::minimum("/does/not/exist"), true).facts;
        let directory = tempfile::tempdir().unwrap();
        let config = backend_fixture(directory.path());
        let identity = |exec_lists: ExecListProof, gate: Option<&str>| {
            let backend = backend_binding(&config, gate);
            assert!(backend.is_some(), "the fixture binds a backend");
            snapshot_identity(&SnapshotMaterial {
                adapter: AdapterName::Linux,
                driver: HostDriverKind::Host,
                driver_version: "fixture",
                config_generation: 7,
                probed_at,
                facts: &facts,
                backend: &backend,
                exec_lists: &exec_lists,
            })
        };
        let unproved = identity(ExecListProof::default(), Some("aa"));
        assert_eq!(unproved, identity(ExecListProof::default(), Some("aa")));
        assert_ne!(
            unproved,
            identity(
                ExecListProof {
                    subpaths: true,
                    ..ExecListProof::default()
                },
                Some("aa")
            ),
            "the proof"
        );
        assert_ne!(
            unproved,
            identity(ExecListProof::default(), Some("bb")),
            "the helper's bytes"
        );
        assert_ne!(
            unproved,
            identity(ExecListProof::default(), None),
            "a helper at all"
        );
        assert_ne!(
            unproved,
            identity(
                ExecListProof {
                    withheld: vec![crate::confinement::FactWithheld {
                        fact: crate::confinement::Fact::ExecSubpaths,
                        cause: "file-system-unlisted",
                        address: "config.workspace_root",
                        path: "/data/workspaces".to_owned(),
                        file_system: Some("btrfs".to_owned()),
                    }],
                    ..ExecListProof::default()
                },
                Some("aa")
            ),
            "what the open withheld (D27)"
        );
        // The published facts are the same in every one of them.
        let published = serde_json::to_value(&facts).expect("facts serialize");
        assert!(published.get("confinement.exec-subpaths").is_none());
    }

    /// Design 35 D20: the helper's hash is read once, at open. A recheck carries it over and
    /// reads no file for it, so the binding stays what the probe admitted.
    #[test]
    fn a_backend_recheck_carries_the_gate_hash_it_was_probed_with() {
        let directory = tempfile::tempdir().unwrap();
        let config = backend_fixture(directory.path());
        let probed = probe_backend(&config, Some("aa")).unwrap();
        assert_eq!(
            probed.binding,
            backend_binding(&config, Some("aa")).unwrap(),
            "the probe binds the hash it was given"
        );
        assert_ne!(probed.binding, backend_binding(&config, None).unwrap());
        assert!(backend_unchanged(&config, &probed));
    }

    /// Design 30 § 4.3: `linux` publishes its families and properties from the same facts
    /// `confinement::linux::proof` reads them from. A host without a delegated cgroup proves no
    /// exec floor, so only the workspace family and the audit family every adapter serves are
    /// published, and no property: never a fact written `false`.
    #[test]
    fn a_host_without_the_exec_floor_publishes_only_the_families_it_proved() {
        let facts = probe(&HostConfig::minimum("/does/not/exist"), true).facts;
        assert!(
            facts.exec_argv_only.is_none(),
            "this case needs no exec floor"
        );
        let served = ConfinementFamily::ALL
            .into_iter()
            .filter(|family| facts.serves_family(*family))
            .collect::<Vec<_>>();
        assert_eq!(
            served,
            [ConfinementFamily::Workspace, ConfinementFamily::Audit]
        );
        assert!(
            ConfinementProperty::ALL
                .into_iter()
                .all(|property| !facts.proves(property))
        );
        let published = serde_json::to_value(&facts).expect("facts serialize");
        for (name, value) in published.as_object().expect("facts object") {
            if name.starts_with("confinement.") {
                assert_eq!(value, &serde_json::Value::Bool(true), "{name}");
            }
        }
    }

    /// The facts a host proves with the floor, cgroup limits and kill, both read-only binds and
    /// a declared aperture: `linux`'s whole expected set (design 30 § 4.3).
    fn delegated_facts() -> CapabilityFacts {
        CapabilityFacts {
            workspace_guarded_io: Some(true),
            exec_argv_only: Some(true),
            exec_namespaces: Some(NamespaceFacts {
                user: true,
                mount: true,
                pid: true,
                ipc: true,
                uts: true,
                network: true,
            }),
            exec_no_egress: Some(true),
            exec_cgroup_limits: Some(CgroupLimitFacts {
                processes: true,
                memory: true,
                cpu: true,
            }),
            exec_cgroup_kill: Some(true),
            exec_output_limit_bytes: Some(substrate_wire::MAX_IO_BYTES),
            exec_read_only_roots: Some(ReadOnlyRootFacts {
                max_roots: substrate_wire::MAX_READ_ONLY_ROOTS,
            }),
            exec_read_only_files: crate::read_only_files::fact(true),
            exec_egress_apertures: Some(Vec::new()),
            ..CapabilityFacts::default()
        }
    }

    /// The adapter's proof on `facts`, with what the driver's probe proved of the lists.
    fn proof_of(
        facts: &CapabilityFacts,
        exec_lists: &ExecListProof,
    ) -> crate::confinement::AdapterFacts {
        crate::confinement::linux::proof(
            &CapabilitySnapshot {
                snapshot: format!("sha256:{}", "0".repeat(64)),
                driver: HostDriverKind::Host,
                driver_version: "fixture".to_owned(),
                config_generation: 1,
                probed_at: Utc::now(),
                valid_until: None,
                facts: facts.clone(),
                withheld: Vec::new(),
            },
            exec_lists,
        )
    }

    /// One entry of the driver's proof of the lists, as the open keeps it (design 35 D27).
    fn kept(
        fact: crate::confinement::Fact,
        cause: &'static str,
        address: &'static str,
        path: &str,
        file_system: Option<&str>,
    ) -> crate::confinement::FactWithheld {
        crate::confinement::FactWithheld {
            fact,
            cause,
            address,
            path: path.to_owned(),
            file_system: file_system.map(str::to_owned),
        }
    }

    /// The proofs of the lists the published set is held to: none, both probes held (the
    /// second), the allow-list's alone, and both held with an entry of the open for each fact.
    fn list_proofs() -> [ExecListProof; 5] {
        use crate::confinement::Fact;
        let held = ExecListProof {
            subpaths: true,
            denied_paths: true,
            withheld: Vec::new(),
        };
        [
            ExecListProof::default(),
            held.clone(),
            ExecListProof {
                denied_paths: false,
                ..held.clone()
            },
            ExecListProof {
                withheld: vec![kept(
                    Fact::ExecDeniedPaths,
                    "mount-id-unreported",
                    "config.writable_roots",
                    "/srv/out",
                    None,
                )],
                ..held.clone()
            },
            ExecListProof {
                withheld: vec![kept(
                    Fact::ExecSubpaths,
                    "file-system-unlisted",
                    "config.workspace_root",
                    "/data/workspaces",
                    Some("btrfs"),
                )],
                ..held
            },
        ]
    }

    /// The published set and the adapter's own proof agree member by member, on the full set
    /// and on each set that loses one underlying fact, and for each proof of the lists: none,
    /// both probes held, the allow-list's alone, and both held with the open's entries. No
    /// member is excepted (design 37 § 5): both list facts are published exactly where the
    /// adapter proves them.
    #[test]
    fn the_published_set_is_the_linux_adapters_proof() {
        use crate::confinement::Fact;
        let full = delegated_facts();
        let mut variants = vec![full.clone(), CapabilityFacts::default()];
        for remove in 0..6 {
            let mut facts = full.clone();
            match remove {
                0 => facts.exec_cgroup_kill = None,
                1 => facts.exec_egress_apertures = None,
                2 => facts.exec_read_only_files = None,
                3 => {
                    facts.exec_cgroup_limits = Some(CgroupLimitFacts {
                        processes: true,
                        memory: false,
                        cpu: true,
                    });
                }
                4 => facts.exec_namespaces.as_mut().expect("namespaces").pid = false,
                _ => facts.workspace_guarded_io = None,
            }
            variants.push(facts);
        }
        let proofs = list_proofs();
        let held = &proofs[1];
        for facts in variants {
            for exec_lists in &proofs {
                let mut published = facts.clone();
                publish_confinement(&mut published, exec_lists);
                let proof = proof_of(&published, exec_lists);
                for family in ConfinementFamily::ALL {
                    let generated: crate::confinement::ContractFamily =
                        serde_json::from_value(serde_json::json!(family.name().replace('-', "_")))
                            .expect("a wire family is a contract family");
                    assert_eq!(
                        published.serves_family(family),
                        proof.serves(&generated),
                        "{} on {exec_lists:?}",
                        family.name()
                    );
                }
                for property in ConfinementProperty::ALL {
                    let generated: Fact = serde_json::from_value(serde_json::json!(
                        property.name().replace('-', "_")
                    ))
                    .expect("a wire property is a contract fact");
                    assert_eq!(
                        published.proves(property),
                        proof.proves(&generated),
                        "{} on {exec_lists:?}",
                        property.name()
                    );
                }
            }
        }
        let mut facts = full;
        publish_confinement(&mut facts, held);
        assert_eq!(
            ConfinementFamily::ALL
                .into_iter()
                .filter(|family| facts.serves_family(*family))
                .collect::<Vec<_>>(),
            ConfinementFamily::ALL
                .into_iter()
                .filter(|family| *family != ConfinementFamily::NetworkIngress)
                .collect::<Vec<_>>()
        );
        assert_eq!(
            ConfinementProperty::ALL
                .into_iter()
                .filter(|property| facts.proves(*property))
                .collect::<Vec<_>>(),
            [
                ConfinementProperty::WholeTreeKill,
                ConfinementProperty::IpcSocketAllowlist,
                ConfinementProperty::IpcSignalsContained,
                ConfinementProperty::ExecSubpaths,
                ConfinementProperty::ExecDeniedPaths,
            ]
        );
    }

    /// The entries of an open, in no order: two facts, three fields, both causes, and one
    /// fact, field and cause kept for two paths.
    fn kept_in_any_order() -> Vec<crate::confinement::FactWithheld> {
        use crate::confinement::Fact;
        vec![
            kept(
                Fact::ExecDeniedPaths,
                "mount-id-unreported",
                "config.exec_gate",
                "/usr",
                None,
            ),
            kept(
                Fact::ExecSubpaths,
                "file-system-unlisted",
                "config.writable_roots",
                "/srv/out",
                Some("fuse.sshfs"),
            ),
            kept(
                Fact::ExecSubpaths,
                "file-system-unlisted",
                "config.workspace_root",
                "/data/workspaces",
                Some("btrfs"),
            ),
            kept(
                Fact::ExecSubpaths,
                "mount-id-unreported",
                "config.workspace_root",
                "/data/workspaces/again",
                None,
            ),
            // A second path with the same fact, address and cause: one entry.
            kept(
                Fact::ExecSubpaths,
                "file-system-unlisted",
                "config.writable_roots",
                "/srv/cache",
                Some("nfs4"),
            ),
            kept(
                Fact::ExecDeniedPaths,
                "file-system-unlisted",
                "config.exec_gate",
                "/usr",
                Some("btrfs"),
            ),
        ]
    }

    /// **The snapshot's `withheld`, on a proof written by hand** (design 37 § 8): one entry per
    /// distinct fact, address and cause, in the order fact, address, cause, whatever order and
    /// however many paths the open kept them in; no host path and no file-system type; no
    /// entry for a fact that is published; and none where no helper is configured.
    #[test]
    fn the_snapshots_withheld_names_each_distinct_fact_address_and_cause_once() {
        use substrate_wire::{WithheldAddress, WithheldCause, WithheldFact, WithheldFactName};
        let exec_lists = ExecListProof {
            subpaths: false,
            denied_paths: false,
            withheld: kept_in_any_order(),
        };
        let entry = |fact, address, cause| WithheldFact {
            fact,
            cause,
            address,
        };
        let facts = CapabilityFacts::default();
        let withheld = withheld_on_the_wire(true, &facts, &exec_lists);
        assert_eq!(
            withheld,
            [
                entry(
                    WithheldFactName::ExecSubpaths,
                    WithheldAddress::WorkspaceRoot,
                    WithheldCause::FileSystemUnlisted,
                ),
                entry(
                    WithheldFactName::ExecSubpaths,
                    WithheldAddress::WorkspaceRoot,
                    WithheldCause::MountIdUnreported,
                ),
                entry(
                    WithheldFactName::ExecSubpaths,
                    WithheldAddress::WritableRoots,
                    WithheldCause::FileSystemUnlisted,
                ),
                entry(
                    WithheldFactName::ExecDeniedPaths,
                    WithheldAddress::ExecGate,
                    WithheldCause::FileSystemUnlisted,
                ),
                entry(
                    WithheldFactName::ExecDeniedPaths,
                    WithheldAddress::ExecGate,
                    WithheldCause::MountIdUnreported,
                ),
            ]
        );
        let written = serde_json::to_string(&withheld).expect("the entries serialize");
        for host in ["/usr", "/srv", "/data", "btrfs", "nfs4", "fuse.sshfs"] {
            assert!(!written.contains(host), "{host} in {written}");
        }
        // A fact that is published has no entry, whatever the open kept for it.
        let published = CapabilityFacts {
            confinement_exec_subpaths: Some(true),
            ..CapabilityFacts::default()
        };
        assert!(
            withheld_on_the_wire(true, &published, &exec_lists)
                .iter()
                .all(|entry| entry.fact == WithheldFactName::ExecDeniedPaths),
            "an entry for a published fact"
        );
        // No helper configured: nothing was withheld, the capability was not configured.
        assert!(withheld_on_the_wire(false, &facts, &exec_lists).is_empty());
        assert!(withheld_on_the_wire(true, &facts, &ExecListProof::default()).is_empty());
    }

    /// Design 30 § 4.1: `driver_version` is a version string and never names the adapter or the
    /// mechanism behind it.
    #[test]
    fn the_driver_version_names_no_adapter_or_mechanism() {
        let version = probe(&HostConfig::minimum("/does/not/exist"), true).driver_version;
        for name in [
            "linux",
            "macos",
            "local",
            "systemd",
            "oci",
            "pod",
            "bubblewrap",
            "seatbelt",
        ] {
            assert!(
                !version.to_ascii_lowercase().contains(name),
                "{version} names {name}"
            );
        }
    }

    #[test]
    fn backend_binding_detects_binary_replacement_with_unchanged_paths() {
        let directory = tempfile::tempdir().unwrap();
        let bubblewrap = directory.path().join("bwrap");
        let cgroup = directory.path().join("cgroup");
        std::fs::create_dir(&cgroup).unwrap();
        std::fs::write(&bubblewrap, b"first backend").unwrap();
        std::fs::write(cgroup.join("cgroup.controllers"), "cpu memory pids\n").unwrap();
        let mut config = HostConfig::minimum(directory.path().join("workspaces"));
        config.bubblewrap = bubblewrap.clone();
        config.cgroup_root = Some(cgroup);
        let first = backend_binding(&config, None).unwrap();
        std::fs::write(&bubblewrap, b"replacement backend").unwrap();
        let second = backend_binding(&config, None).unwrap();
        assert_ne!(first, second);
    }

    fn backend_fixture(directory: &Path) -> HostConfig {
        let bubblewrap = directory.join("bwrap");
        let cgroup = directory.join("cgroup");
        std::fs::create_dir(&cgroup).unwrap();
        std::fs::write(&bubblewrap, b"probed backend").unwrap();
        std::fs::write(cgroup.join("cgroup.controllers"), "cpu memory pids\n").unwrap();
        let mut config = HostConfig::minimum(directory.join("workspaces"));
        config.bubblewrap = bubblewrap;
        config.cgroup_root = Some(cgroup);
        config
    }

    #[test]
    fn a_backend_changed_just_before_the_probe_is_rehashed_at_every_recheck() {
        let directory = tempfile::tempdir().unwrap();
        let config = backend_fixture(directory.path());
        let probed = probe_backend(&config, None).unwrap();
        assert_eq!(
            probed.stamp, None,
            "a change inside the settle window is not trusted"
        );
        assert_eq!(probed.binding, backend_binding(&config, None).unwrap());
        assert!(backend_unchanged(&config, &probed));
        std::fs::write(&config.bubblewrap, b"probed BACKEND").unwrap();
        assert!(!backend_unchanged(&config, &probed));
    }

    #[test]
    fn a_backend_whose_metadata_cannot_be_read_refuses_the_recheck() {
        let directory = tempfile::tempdir().unwrap();
        let config = backend_fixture(directory.path());
        let mut probed = probe_backend(&config, None).unwrap();
        probed.stamp = Some(FileStamp::of(
            &std::fs::metadata(&config.bubblewrap).unwrap(),
        ));
        assert!(backend_unchanged(&config, &probed));
        std::fs::remove_file(&config.bubblewrap).unwrap();
        assert!(!backend_unchanged(&config, &probed));
    }

    /// A fake delegation root carrying every counter `exec.resource-usage` reads at its root, with
    /// `controllers` both available and enabled for its children.
    fn counter_root(directory: &Path, controllers: &str) -> PathBuf {
        let root = directory.join("cgroup");
        std::fs::create_dir(&root).unwrap();
        for name in [
            "cpu.stat",
            "memory.current",
            "memory.peak",
            "memory.events",
            "pids.current",
            "pids.peak",
            "pids.events",
        ] {
            std::fs::write(root.join(name), "0\n").unwrap();
        }
        std::fs::write(root.join("cgroup.controllers"), format!("{controllers}\n")).unwrap();
        std::fs::write(
            root.join("cgroup.subtree_control"),
            format!("{controllers}\n"),
        )
        .unwrap();
        root
    }

    const EVERY_COUNTER_BUT_BLOCK_IO: ResourceUsageFacts = ResourceUsageFacts {
        wall_time: true,
        cpu_time: true,
        memory_current: true,
        memory_peak: true,
        processes_current: true,
        processes_peak: true,
        process_limit_hits: true,
        memory_oom_kills: true,
        block_io: false,
    };

    /// ADR 0032: a systemd-delegated scope carries `cpu memory pids` and no `io`. The fact is
    /// still published, with `block_io: false` and every other member `true`.
    #[test]
    fn resource_usage_is_published_on_a_root_without_the_io_controller() {
        let directory = tempfile::tempdir().unwrap();
        let mut config = HostConfig::minimum(directory.path().join("workspaces"));
        config.cgroup_root = Some(counter_root(directory.path(), "cpu memory pids"));
        assert_eq!(
            probe_resource_usage(&config),
            Some(EVERY_COUNTER_BUT_BLOCK_IO)
        );
    }

    /// ADR 0032: where the root enables `io` for its children the fact is unchanged from 0.17.0.
    #[test]
    fn block_io_is_published_where_the_io_controller_reaches_exec_cgroups() {
        let directory = tempfile::tempdir().unwrap();
        let mut config = HostConfig::minimum(directory.path().join("workspaces"));
        let root = counter_root(directory.path(), "cpu io memory pids");
        std::fs::write(root.join("io.stat"), "").unwrap();
        config.cgroup_root = Some(root);
        assert_eq!(
            probe_resource_usage(&config),
            Some(ResourceUsageFacts {
                block_io: true,
                ..EVERY_COUNTER_BUT_BLOCK_IO
            })
        );
    }

    /// `io` available on the root but not enabled for its children puts no `io.stat` in an exec
    /// cgroup, so block I/O is not published.
    #[test]
    fn an_io_controller_not_enabled_for_children_is_not_block_io() {
        let directory = tempfile::tempdir().unwrap();
        let mut config = HostConfig::minimum(directory.path().join("workspaces"));
        let root = counter_root(directory.path(), "cpu io memory pids");
        std::fs::write(root.join("cgroup.subtree_control"), "cpu memory pids\n").unwrap();
        config.cgroup_root = Some(root);
        assert_eq!(
            probe_resource_usage(&config),
            Some(EVERY_COUNTER_BUT_BLOCK_IO)
        );
    }

    /// Any other missing counter still withholds the whole fact (invariant 3).
    #[test]
    fn a_missing_non_io_counter_withholds_the_fact() {
        let directory = tempfile::tempdir().unwrap();
        let mut config = HostConfig::minimum(directory.path().join("workspaces"));
        let root = counter_root(directory.path(), "cpu memory pids");
        std::fs::remove_file(root.join("pids.peak")).unwrap();
        config.cgroup_root = Some(root);
        assert_eq!(probe_resource_usage(&config), None);
    }

    /// Invariant 4: `sessions.pty` is published only after a probe that observed what it publishes.
    ///
    /// A file that is not the confinement backend cannot prove a terminal, and a host with no
    /// delegated cgroup has no `exec` floor to hang one on. Both leave the fact **absent** — never
    /// `Some(false)` and never an optimistic `Some(true)` — because absent is what makes every
    /// terminal request a named refusal instead of a quieter service (design 13).
    #[test]
    fn sessions_pty_is_absent_until_a_probe_proved_a_terminal() {
        let directory = tempfile::tempdir().unwrap();
        let mut config = HostConfig::minimum(directory.path());
        config.bubblewrap = directory.path().join("not-a-backend");
        std::fs::write(&config.bubblewrap, b"#!/bin/false\n").unwrap();
        assert_eq!(probe(&config, true).facts.sessions_pty, None);

        // The real backend, and still no fact: `exec` is false without a delegated cgroup, and a
        // capability fact never outruns the floor it stands on.
        let mut real = HostConfig::minimum(directory.path());
        real.cgroup_root = None;
        assert_eq!(probe(&real, true).facts.sessions_pty, None);
    }

    /// ADR 0036 S2: `process.host` is what the composition root decided it serves, and nothing
    /// else. Unset it is absent — never `Some(false)` — and it moves the snapshot with it, so a
    /// snapshot taken without it cannot vouch for a daemon that serves host processes.
    #[test]
    fn process_host_is_published_only_when_the_daemon_serves_it() {
        let directory = tempfile::tempdir().unwrap();
        let unserved = HostConfig::minimum(directory.path());
        assert_eq!(probe(&unserved, false).facts.process_host, None);
        let mut served = HostConfig::minimum(directory.path());
        served.host_processes = true;
        assert_eq!(probe(&served, false).facts.process_host, Some(true));
    }

    /// The published fact and the mechanism are the same claim, so they cannot disagree.
    ///
    /// Absent, never reported as passed: where the configured backend is not on the machine the
    /// case makes no claim at all.
    #[test]
    fn the_published_pty_fact_agrees_with_the_probed_mechanism() {
        let config = HostConfig::minimum("/does/not/exist");
        if !config.bubblewrap.is_file() {
            return;
        }
        assert!(
            crate::pty::mechanism_is_provable(&config.bubblewrap),
            "the configured backend could not give a confined child a controlling terminal"
        );
    }

    /// A sealed descriptor crosses bubblewrap at the number it was placed at, still sealed.
    ///
    /// Absent, never reported as passed: where the configured backend is not on the machine the
    /// case makes no claim at all, because a probe that cannot run has proven nothing.
    #[test]
    fn a_sealed_descriptor_crosses_the_configured_backend() {
        let config = HostConfig::minimum("/does/not/exist");
        if !config.bubblewrap.is_file() {
            return;
        }
        assert!(
            probe_descriptor_passthrough(&config),
            "the configured backend did not deliver a sealed descriptor at its declared number"
        );
    }

    /// A child holding one descriptor more than the declared set withholds the fact.
    ///
    /// This child reads the sentinel and is refused its write, so the acceptance before this case
    /// existed — the sentinel followed by `sealed` — passed it. Design 11 § 5 requires *nothing
    /// else above 2*, and this child holds a ninth descriptor.
    ///
    /// Absent, never reported as passed: where the configured backend is not on the machine the
    /// case makes no claim at all.
    #[test]
    fn a_child_holding_an_extra_descriptor_withholds_the_fact() {
        let config = HostConfig::minimum("/does/not/exist");
        if !config.bubblewrap.is_file() {
            return;
        }
        let slot =
            crate::secrets::probe_slot(PASSTHROUGH_SENTINEL).expect("stage a sealed probe slot");
        assert!(
            !descriptor_passthrough_holds(&config, &slot, "exec 9</dev/null\n"),
            "a child holding a descriptor above the declared set proved pass-through"
        );
    }

    /// A descriptor carrying a shorter seal word than ADR 0012 declares withholds the fact.
    ///
    /// `F_SEAL_WRITE` alone still refuses the child's write and still reads back the sentinel, so
    /// this is exactly the descriptor the acceptance before this case existed would have taken for
    /// the declared set of four seals.
    ///
    /// Absent, never reported as passed: where the configured backend is not on the machine the
    /// case makes no claim at all.
    #[test]
    fn a_short_seal_word_withholds_the_fact() {
        let config = HostConfig::minimum("/does/not/exist");
        if !config.bubblewrap.is_file() {
            return;
        }
        let slot = crate::secrets::probe_slot_sealed_with(PASSTHROUGH_SENTINEL, libc::F_SEAL_WRITE)
            .expect("stage a write-only sealed probe slot");
        assert_eq!(
            slot.seals,
            libc::F_SEAL_WRITE,
            "the case built the wrong slot"
        );
        assert!(
            !descriptor_passthrough_holds(&config, &slot, ""),
            "a descriptor sealed F_SEAL_WRITE alone proved the declared seal set"
        );
    }

    /// The capability is published only from proof, and rotating a value moves no fact.
    #[test]
    fn the_slot_fact_is_names_only_and_needs_every_proof() {
        let directory = tempfile::tempdir().unwrap();
        let declarations = vec![
            crate::SecretSlot {
                name: "registry_token".to_owned(),
                path: directory.path().join("registry_token"),
            },
            crate::SecretSlot {
                name: "vendor_api_key".to_owned(),
                path: directory.path().join("vendor_api_key"),
            },
        ];
        let fact = crate::secrets::secret_slots_fact(&declarations, true, true)
            .expect("both proofs publish the fact");
        assert_eq!(fact, vec!["registry_token", "vendor_api_key"]);
        let rendered = serde_json::to_string(&fact).unwrap();
        for declaration in &declarations {
            assert!(
                !rendered.contains(&declaration.path.display().to_string()),
                "the fact carries a declared path"
            );
        }
        assert_eq!(
            crate::secrets::secret_slots_fact(&declarations, false, true),
            None
        );
        assert_eq!(
            crate::secrets::secret_slots_fact(&declarations, true, false),
            None
        );
    }

    /// A snapshot digest moves when a slot is declared, and not when its material changes.
    #[test]
    fn declaring_a_slot_moves_the_snapshot_and_rotating_one_does_not() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("vendor_api_key");
        std::fs::write(&path, b"first-material").unwrap();
        let bare = HostConfig::minimum("/does/not/exist");
        let mut declared = bare.clone();
        declared.secret_slots = vec![crate::SecretSlot {
            name: "vendor_api_key".to_owned(),
            path: path.clone(),
        }];
        // The facts, not the snapshot: `probed_at` is part of the snapshot material, so two probes
        // never share a digest and comparing them would prove nothing either way.
        let before = probe(&declared, false).facts;
        std::fs::write(&path, b"a-completely-other-material").unwrap();
        assert_eq!(
            before,
            probe(&declared, false).facts,
            "rotating the material behind a declared slot moved an observable fact"
        );
        assert_ne!(
            probe(&bare, false).facts.secrets_slots,
            Some(vec!["vendor_api_key".to_owned()]),
            "a daemon with no declared slot published the fact"
        );
    }

    /// Invariant 3: a backend that cannot disable nested user namespaces withholds the exec floor.
    ///
    /// `--unshare-user` gives a confined child a fresh user namespace and full capabilities inside
    /// it, so without `--disable-userns` the child can create another one — the entry point of
    /// most unprivileged kernel privilege escalations. `--assert-userns-disabled` is what turns
    /// the option from a request into an observation: bubblewrap checks, inside the sandbox it
    /// just built, that nesting is actually refused.
    ///
    /// **One stub per option, because one stub refusing both pins neither.** A stub that refuses
    /// the pair stays red if either argument is deleted, so it cannot say which one is load
    /// bearing; delete `--assert-userns-disabled` alone and it is still green. These two each
    /// refuse exactly one option and are otherwise a pass, so each argument is pinned by a case
    /// that fails when only that argument goes.
    ///
    /// Both stubs answer every other argv with the seccomp denial this probe measures, which is
    /// what the probe took for proof before either option was in its argv.
    ///
    /// Such a backend leaves every fact gated on `exec` absent — `exec_argv_only`,
    /// `exec_namespaces`, `exec_no_egress`, `exec_workspace_scoped_write`, the two cgroup facts,
    /// `exec_signals`, `exec_inline_capsule`, `exec_resource_usage`, `metrics_stream`,
    /// `exec_egress_apertures`, `secrets_slots` and `sessions_pty` — which refuses each exec by
    /// name rather than running one in a sandbox quietly missing the option.
    ///
    /// Three `exec.*` facts are **not** in that set, and naming them is the point of listing the
    /// rest. `exec_output_limit_bytes` and `exec_max_current` are published unconditionally as
    /// declared configuration bounds rather than proved capabilities — the first for the stated
    /// reason above it, the second for none recorded. `exec_scratch_quota` is gated on `quota`
    /// alone, which probes the workspace filesystem for project quotas and does not pass through
    /// `exec`. All three predate this option and none is changed here.
    #[test]
    fn a_backend_that_cannot_disable_nested_user_namespaces_withholds_the_exec_floor() {
        use std::os::unix::fs::PermissionsExt as _;

        /// A bubblewrap that knows every option but the named one, and is otherwise a pass.
        fn old_bubblewrap(refused: &str) -> String {
            format!(
                r#"#!/bin/sh
for argument in "$@"; do
  if [ "$argument" = "{refused}" ]; then
    echo "bwrap: Unknown option $argument" >&2
    exit 1
  fi
done
echo 'socket(1, 1, 0): Permission denied' >&2
exit 1
"#
            )
        }

        // The probe answers false when socat is absent, for its own reason, and would prove
        // nothing either way. Absent, never reported as passed.
        if !Path::new("/usr/bin/socat").is_file() {
            return;
        }
        let directory = tempfile::tempdir().unwrap();
        for refused in ["--disable-userns", "--assert-userns-disabled"] {
            let stub = directory.path().join("bwrap");
            std::fs::write(&stub, old_bubblewrap(refused)).unwrap();
            std::fs::set_permissions(&stub, std::fs::Permissions::from_mode(0o755)).unwrap();
            let mut old = HostConfig::minimum(directory.path());
            old.bubblewrap = stub;
            assert!(
                !probe_bubblewrap(&old),
                "a backend that refused {refused} still proved the namespace floor, so that \
                 argument is not in the probe's argv"
            );
        }

        // The other half of the same claim, and the reason the assertions above are not satisfied
        // by a probe that answers false everywhere: this host's real backend still proves the
        // floor with both options in the argv.
        let real = HostConfig::minimum(directory.path());
        if real.bubblewrap.is_file() {
            assert!(
                probe_bubblewrap(&real),
                "the configured backend no longer proves the confinement floor"
            );
        }
    }

    /// **Every sandbox this module opens carries the posture** — asserted on the argv each one
    /// builds, through a backend that records what it was handed and refuses to be a sandbox.
    ///
    /// These three functions are private to this module, so `process.rs`'s companion case cannot
    /// reach them; between the two, and the exec argv's own case, seven of the crate's eight
    /// bubblewrap argv lists are asserted as built rather than as written.
    ///
    /// Portable: nothing here spawns a real sandbox, so no delegated cgroup is needed.
    #[test]
    fn every_probe_sandbox_carries_the_user_namespace_posture() {
        let directory = tempfile::tempdir().expect("a scratch root");
        let (backend, log) = crate::process::recording_backend(directory.path());
        let mut config = HostConfig::minimum(directory.path());
        config.bubblewrap = backend;

        assert!(
            !probe_workspace_scoped_write(&config),
            "a backend that records and refuses cannot prove scoped writes"
        );
        // `probe_bubblewrap` returns before it spawns when socat is absent, so it is counted only
        // where it can be observed. Counting it regardless would make this case green on a host
        // where that argv was never built.
        let socat = Path::new("/usr/bin/socat").is_file();
        if socat {
            assert!(
                !probe_bubblewrap(&config),
                "a backend that records and refuses cannot prove the confinement floor"
            );
        }
        let slot =
            crate::secrets::probe_slot(PASSTHROUGH_SENTINEL).expect("stage a sealed probe slot");
        assert!(
            !descriptor_passthrough_holds(&config, &slot, ""),
            "a backend that records and refuses cannot prove descriptor pass-through"
        );

        // Design 35: the executable gate's protocol check and its allow-list probe, each a
        // sandbox of its own, started from sealed bytes.
        let gate = ExecGate::seal(b"a stand-in for the helper", None).expect("sealed bytes");
        let error = check_exec_gate_protocol(&config, &gate)
            .expect_err("a backend that records and refuses prints no protocol line");
        assert_eq!(error.code, "config.exec-gate-unserved", "{error}");
        let before = crate::process::recorded_sandboxes(&log).len();
        assert!(
            !probe_exec_subpaths(&config, &gate),
            "a backend that records and refuses cannot prove the allow-list"
        );
        // The allow-list probe plans its list before it spawns, as a start does, and a host
        // whose `/usr` or temporary directory lies on a file-system type outside the list
        // establishes no place. Counted where it was observed, and required where every place
        // of the plan is established.
        let listed = crate::process::recorded_sandboxes(&log).len() - before;
        let placed = substrate_exec_gate::place::MountTable::read().is_ok_and(|table| {
            ["/usr", directory.path().to_str().expect("UTF-8")]
                .iter()
                .all(|path| {
                    substrate_exec_gate::place::Opened::of_path(path)
                        .is_ok_and(|opened| table.place_of(&opened).is_ok())
                })
        });
        if placed {
            assert_eq!(
                listed, 2,
                "the allow-list probe opens two sandboxes: the list with the variable as an \
                 operand, and the helper started with the variable (D28)"
            );
        } else {
            println!("exec gate probe posture: ABSENT (a place of the plan is not established)");
        }

        crate::process::assert_recorded_posture(
            "the probes in probe.rs",
            &crate::process::recorded_sandboxes(&log),
            3 + usize::from(socat) + listed,
        );
    }

    /// Design 35 § 9, D30: **the deny probe's arguments hold the bind beneath a listed
    /// directory and the deny entry in it.** `apart` is listed, `outside/held` is bound at
    /// `/workspace/apart/held`, no entry lists `outside`, and the deny-list names
    /// `apart/held/tool` beside `/second/true`. The script requires status 126 of the denied
    /// file and a run of its neighbour. Read from what a backend that records was given, so
    /// the arguments are asserted as built. That a helper which compares places alone fails
    /// this run is the lane's case with a helper that drops the entry.
    ///
    /// Portable: nothing here spawns a real sandbox.
    #[test]
    fn the_deny_probe_stages_a_mount_beneath_a_listed_directory() {
        let directory = tempfile::tempdir().expect("a scratch root");
        let (backend, log) = crate::process::recording_backend(directory.path());
        let mut config = HostConfig::minimum(directory.path());
        config.bubblewrap = backend;
        let gate = ExecGate::seal(b"a stand-in for the helper", None).expect("sealed bytes");
        assert!(
            !probe_exec_denied_paths(&config, &gate),
            "a backend that records and refuses cannot prove the deny-list"
        );
        let sandboxes = crate::process::recorded_sandboxes(&log);
        let [argv] = sandboxes.as_slice() else {
            // The probe plans its lists before it spawns, as a start does: a host whose `/usr`
            // or temporary directory lies on a file-system type outside the list plans none.
            assert!(sandboxes.is_empty(), "one run: {sandboxes:?}");
            println!(
                "exec gate deny probe arguments: ABSENT (a place of the plan is not established)"
            );
            return;
        };
        let holds = |part: &[&str]| argv.windows(part.len()).any(|window| window == part);
        let bind = argv
            .windows(3)
            .find(|window| window[0] == "--ro-bind" && window[2] == "/workspace/apart/held")
            .expect("the bind beneath the listed directory");
        assert!(
            bind[1].ends_with("/workspace/outside/held"),
            "the source is a directory no entry lists: {bind:?}"
        );
        for entry in [
            ["--allow", "beneath", "/workspace", "allowed"],
            ["--allow", "beneath", "/workspace", "apart"],
            ["--deny", "beneath", "/second", "true"],
            ["--deny", "beneath", "/workspace", "apart/held/tool"],
        ] {
            assert!(holds(&entry), "{entry:?} in {argv:?}");
        }
        assert_eq!(
            argv.iter().filter(|part| *part == "--allow").count(),
            2,
            "`outside` is not listed: {argv:?}"
        );
        assert_eq!(argv.last().map(String::as_str), Some(PROBE_DENY_SCRIPT));
        assert!(
            PROBE_DENY_SCRIPT.contains("apart/held/tool 2>/dev/null; [ $? -eq 126 ] || exit 25")
                && PROBE_DENY_SCRIPT.contains("apart/held/other || exit 26"),
            "{PROBE_DENY_SCRIPT}"
        );
        crate::process::assert_recorded_posture("the deny probe", &sandboxes, 1);
        println!("exec gate deny probe arguments: executed");
    }

    /// Design 35 § 9, the verdict of the allow-list probe on what its two runs showed. The fact
    /// is proved by one observation only; each defect of a helper leaves it absent: one that
    /// does not restrict, one that does not hand the operand's variable to the program (the
    /// script ends 15), and one that starts the program although a variable reached its own
    /// process, whether it then ends 0 or with another status. The lane runs the last two
    /// through real helpers with that one defect.
    #[test]
    fn the_allow_list_probe_holds_only_where_both_runs_show_what_they_must() {
        let held = ListProbe {
            operand: Some(0),
            linked: true,
            own: Some(125),
            own_linked: false,
        };
        assert!(held.held());
        for (what, seen) in [
            (
                "the refused half happened",
                ListProbe {
                    operand: Some(12),
                    linked: false,
                    ..held
                },
            ),
            (
                "the variable did not reach the program",
                ListProbe {
                    operand: Some(15),
                    ..held
                },
            ),
            (
                "the link was not made",
                ListProbe {
                    linked: false,
                    ..held
                },
            ),
            (
                "no first run",
                ListProbe {
                    operand: None,
                    ..held
                },
            ),
            (
                "the helper ran the program with a variable of its own",
                ListProbe {
                    own: Some(0),
                    own_linked: true,
                    ..held
                },
            ),
            (
                "the helper executed something and reported its own status",
                ListProbe {
                    own_linked: true,
                    ..held
                },
            ),
            (
                "the helper started the program, which failed",
                ListProbe {
                    own: Some(1),
                    ..held
                },
            ),
            ("the second run was killed", ListProbe { own: None, ..held }),
        ] {
            assert!(!seen.held(), "{what}: {seen:?}");
        }
    }

    /// Design 35 D19: with no helper configured the probe refuses nothing and proves no
    /// executable-list fact. Portable: no sandbox is opened for a helper that is not there.
    #[test]
    fn an_unset_helper_proves_no_executable_list_fact() {
        let probed = probe_host(
            &HostConfig::minimum("/does/not/exist"),
            true,
            None,
            Vec::new(),
        )
        .expect("a probe without an executable gate refuses nothing");
        assert_eq!(probed.exec_lists, ExecListProof::default());
        assert!(!probed.exec_lists.subpaths);
        assert_eq!(probed.snapshot.facts.confinement_exec_subpaths, None);
    }

    /// Design 35 D27: what an open that does not use the configured helper recorded is in the
    /// driver's record as it was given, no executable-list fact is proved beside it, and nothing
    /// of it is published. Portable: with no helper to run, no sandbox is opened for one.
    #[test]
    fn a_withheld_open_proves_no_executable_list_fact_and_records_why() {
        let entries = vec![crate::confinement::FactWithheld {
            fact: crate::confinement::Fact::ExecSubpaths,
            cause: "file-system-unlisted",
            address: "config.workspace_root",
            path: "/data/workspaces".to_owned(),
            file_system: Some("btrfs".to_owned()),
        }];
        let config = HostConfig::minimum("/does/not/exist");
        let probed = probe_host(&config, true, None, entries.clone())
            .expect("a probe without an executable gate refuses nothing");
        assert!(!probed.exec_lists.subpaths);
        assert_eq!(probed.exec_lists.withheld, entries);
        assert_eq!(probed.snapshot.facts.confinement_exec_subpaths, None);
        let plain = probe_host(&config, true, None, Vec::new()).expect("probed");
        assert_eq!(
            serde_json::to_value(&probed.snapshot.facts).expect("facts serialize"),
            serde_json::to_value(&plain.snapshot.facts).expect("facts serialize"),
            "the published facts do not say why"
        );
    }
    /// Families the profile refuses that this probe has no instrument for, and why.
    ///
    /// Real gaps, stated rather than hidden. socat 1.8.1.3 carries address forms for Unix and
    /// vsock and for none of these eight, and the capability probe is not the place to acquire an
    /// interpreter dependency — it runs on every snapshot and its own failure withholds every
    /// exec fact. Each is pinned instead by `seccomp::tests`, natively and over the x32 syscall
    /// number, and by
    /// `process.rs::no_socket_family_opens_inside_a_confined_exec_without_a_recorded_decision`,
    /// which observes the whole denied set in a real admitted exec — the stronger of the two
    /// vehicles, since it drives the path a client reaches.
    #[cfg(test)]
    const FAMILIES_WITHOUT_A_PROBE_INSTRUMENT: [(libc::c_int, &str); 8] = [
        (17, "AF_PACKET: no socat address form"),
        (21, "AF_RDS: no socat address form"),
        (24, "AF_PPPOX: no socat address form"),
        (38, "AF_ALG: socat has no algorithm-socket address form"),
        (41, "AF_KCM: no socat address form"),
        (42, "AF_QIPCRTR: socat has no QRTR address form"),
        (43, "AF_SMC: no socat address form"),
        (45, "AF_MCTP: no socat address form"),
    ];

    /// **Every family the profile refuses is either measured by this probe or recorded as one it
    /// has no instrument for.**
    ///
    /// The gap this closes is the one that produced the finding above it: a family added to
    /// `seccomp::FAMILY_POLICY` as denied could otherwise reach a release without anybody
    /// noticing that the probe gating every exec fact never asks about it. Now it cannot be added
    /// silently — it lands in the sentinel list or in the recorded exception, and either is a
    /// decision somebody made.
    #[test]
    fn every_refused_family_is_measured_here_or_recorded_as_instrument_less() {
        let mut refused = 0;
        for policy in crate::seccomp::FAMILY_POLICY {
            if !policy.denied {
                continue;
            }
            refused += 1;
            let measured = REFUSED_FAMILY_SENTINELS
                .iter()
                .any(|(family, _)| *family == policy.family);
            let excepted = FAMILIES_WITHOUT_A_PROBE_INSTRUMENT
                .iter()
                .any(|(family, _)| *family == policy.family);
            assert!(
                measured != excepted,
                "{} is refused by the profile but is {} by the confinement-floor probe; a denied \
                 family belongs in exactly one of the sentinel list and the recorded exception",
                policy.name,
                if measured {
                    "both measured and excepted"
                } else {
                    "neither measured nor recorded as instrument-less"
                }
            );
        }
        assert_eq!(
            refused,
            REFUSED_FAMILY_SENTINELS.len() + FAMILIES_WITHOUT_A_PROBE_INSTRUMENT.len(),
            "the probe accounts for a different number of families than the profile refuses"
        );
    }

    /// **The confinement-floor probe asks for a non-nestable user namespace and asserts it** —
    /// on the argv it builds, with no `socat` and no backend on disk.
    ///
    /// This is the pin the round-1 correction thought it had. Both guards over that argv ran
    /// `probe_bubblewrap`, which returns before it spawns when `/usr/bin/socat` is absent: the
    /// stub case returns early and the recording case counts `2 + socat`, so on a socat-less host
    /// deleting `--assert-userns-disabled` left the whole package gate green. The source scan does
    /// not look for that option either. Reading the built argv depends on neither.
    ///
    /// `--assert-userns-disabled` is what makes the option an observation instead of a request:
    /// without it a backend that accepted `--disable-userns` and did nothing would prove the
    /// floor. The pair is asserted together for that reason.
    #[test]
    fn the_confinement_floor_probe_asks_for_and_asserts_a_non_nestable_user_namespace() {
        let sentinel = tempfile::tempdir().expect("a sentinel root");
        let seccomp = crate::seccomp::profile().expect("the seccomp profile builds");
        let command = bubblewrap_probe_command(
            Path::new("/does/not/exist"),
            sentinel.path(),
            seccomp.as_raw_fd(),
            VSOCK_SENTINEL,
        );
        let argv: Vec<String> = command
            .get_args()
            .map(|part| part.to_string_lossy().into_owned())
            .collect();
        for option in crate::process::USER_NAMESPACE_ARGV
            .into_iter()
            .chain(["--assert-userns-disabled"])
        {
            assert!(
                argv.iter().any(|part| part == option),
                "the probe that gates every exec fact does not carry {option}, so a backend \
                 which cannot give a confined child a non-nestable user namespace still proves \
                 the confinement floor: {argv:?}"
            );
        }
    }

    /// ADR 0042 decision 4: the event stream's bounds are always published, the metrics
    /// stream's exactly when `metrics.stream` is, and the session attachment's exactly when exec
    /// is served. Each tie is asserted rather than a host-dependent value, so the case holds on a
    /// host that serves exec and on one that does not.
    #[test]
    fn the_stream_bound_facts_are_published_beside_the_streams_they_bound() {
        let facts = probe(&HostConfig::minimum("/does/not/exist"), false).facts;
        assert_eq!(
            facts.events_stream_bounds,
            Some(substrate_wire::StreamBoundsFacts::events())
        );
        assert_eq!(
            facts.metrics_stream_bounds.is_some(),
            facts.metrics_stream.is_some()
        );
        if facts.metrics_stream.is_some() {
            assert_eq!(
                facts.metrics_stream_bounds,
                Some(substrate_wire::StreamBoundsFacts::metrics())
            );
        }
        assert_eq!(
            facts.sessions_attachment_bounds.is_some(),
            facts.exec_argv_only.is_some()
        );
        if facts.exec_argv_only.is_some() {
            assert_eq!(
                facts.sessions_attachment_bounds,
                Some(substrate_wire::AttachmentBoundsFacts::sessions())
            );
        }
    }
}
