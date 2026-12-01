use std::collections::{HashMap, HashSet};
use std::ffi::CString;
use std::fs::{File, OpenOptions};
use std::io::{self, Write as _};
use std::os::fd::{AsRawFd as _, FromRawFd as _, OwnedFd, RawFd};
use std::os::unix::fs::{OpenOptionsExt as _, PermissionsExt as _};
use std::os::unix::process::{CommandExt as _, ExitStatusExt as _};
use std::path::{Path, PathBuf};
use std::process::{ExitStatus, Stdio};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use base64::Engine as _;
use chrono::Utc;
use parking_lot::Mutex;
use substrate_wire::{
    AppliedConfinement, AppliedExecutionCapsule, AppliedFilesystem, AppliedNetwork, Base64Content,
    Base64Encoding, CapabilitySnapshot, EXECUTION_CAPSULE_MOUNT, Exec, ExecExit, ExecKind,
    ExecOutputQuery, ExecSignalInput, ExecStartInput, ExecState, ExecutionCapsuleInput,
    OutputSlice, OutputStream, PipeSessionStartInput, PtyWindow, ResourceUsage, SandboxProfile,
    SessionMode, Signal,
};
use tokio::io::{AsyncRead, AsyncReadExt as _, AsyncWriteExt as _};
use tokio::process::{Child, ChildStdin, Command};
use tokio::sync::{Notify, mpsc};

use crate::confinement::{AdmittedProfile, RunUsage};
use crate::environment::baseline_value;
use crate::exec_gate::ExecGate;
use crate::observation::EndOfRun;
pub use crate::observation::{ExecObservation, PipeFrame, PipeStream};
use crate::output_retention::{KeptOutput, OutputRetention, Retention, RetentionBuffer};
use crate::{DispatchOutcome, DriverError, HostConfig};

const TRUNCATION_MARKER: &[u8] = b"\n[substrate: output truncated]\n";
const PIPE_FRAME_BYTES: usize = 64 * 1024;
const PIPE_QUEUED_FRAMES: usize = 16;
// A full queue is transient until its consumer stalls for this long (ADR 0031).
const PIPE_OUTPUT_STALL_TIMEOUT: Duration = Duration::from_secs(1);
// Proof attempts, 25 ms apart, that one retry of an unproven exec tree makes before it leaves the
// rest to the next maintenance round.
const UNPROVEN_PROOF_ATTEMPTS: usize = 4;
// The deepest a cgroup nested under an exec's own may sit, the exec's own at depth 0, for the
// removal walk to descend to it. Past this the walk refuses and removes nothing.
const MAX_EXEC_CGROUP_DEPTH: usize = 32;
// The most cgroups nested under an exec's own that one removal walk visits.
const MAX_EXEC_NESTED_CGROUPS: usize = 256;

/// The user-namespace posture of every sandbox this crate opens, in one place.
///
/// `--unshare-user` puts a confined child in a fresh user namespace, where it holds a full
/// capability set — including `CAP_SYS_ADMIN` over any *further* user namespace it creates. The
/// first option alone therefore leaves nesting open, and nesting a user namespace is the entry
/// point of most unprivileged kernel privilege escalations. `--disable-userns` closes it by
/// setting that namespace's `max_user_namespaces` to 1, so the two belong together and never
/// apart.
///
/// Spliced into every argv rather than written out at each: this crate builds eight bubblewrap
/// command lines — the exec below, three probes in `probe.rs`, two in `pty.rs`, the egress probe
/// and the egress cases' throwaway sandbox — and each used to state the posture on its own, which
/// is how the exec argv came to say less than it was meant to.
///
/// **What guards that is an observation of the argv, not a reading of this file.** A constant
/// declared here and spliced nowhere would leave every sandbox exactly as the finding found it,
/// so `the_exec_argv_carries_the_user_namespace_posture` and
/// `every_probe_sandbox_carries_the_user_namespace_posture` — here and in `probe.rs` — assert on
/// the argv each site actually builds, seven of the eight through a recording backend or through
/// the builder itself. `the_user_namespace_posture_is_written_in_exactly_one_place` is the
/// secondary guard and covers only what those cannot reach: a *new* site, and the three other
/// spellings of a user namespace bubblewrap accepts.
///
/// The matching `--assert-userns-disabled` is deliberately *not* here. It belongs to
/// `probe::probe_bubblewrap`, where a backend that cannot honour the option becomes a withheld
/// capability fact and a named refusal, rather than a spawn error no contract declares
/// (invariant 3).
pub(crate) const USER_NAMESPACE_ARGV: [&str; 2] = ["--unshare-user", "--disable-userns"];

/// The host's system paths the base view binds read-only, which an image view replaces (ADR 0055
/// decision 7).
const BASE_SYSTEM_BINDS: [&str; 15] = [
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
    // Links into the system paths above, which a Debian-family host's `/usr/bin` names point
    // through (`/usr/bin/cc -> /etc/alternatives/cc`); without it they dangle. The only part of
    // `/etc` the base view carries (ADR 0049 decision 1).
    "--ro-bind-try",
    "/etc/alternatives",
    "/etc/alternatives",
];

/// Moves the calling process into the cgroup whose `cgroup.procs` is open at `procs`.
///
/// Runs inside `pre_exec`, before anything else: one async-signal-safe `write`, no allocation.
/// Writing `0` names the writer itself, so the forked child is in the exec's cgroup before it
/// executes the confinement backend. Every process the backend forks is born there, whether it
/// lives for the whole run or ends before the driver's next instruction, and the driver never
/// names a process of the run to the kernel by an id that may already be gone.
fn join_cgroup(procs: RawFd) -> io::Result<()> {
    // SAFETY: one byte from a static to a descriptor the parent holds open across the fork.
    if unsafe { libc::write(procs, b"0".as_ptr().cast(), 1) } != 1 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

/// Clears `FD_CLOEXEC` on each pinned descriptor so bubblewrap inherits it to mount.
///
/// Runs inside `pre_exec`: async-signal-safe `fcntl` only, no allocation. Bubblewrap's descriptor
/// binds close each one again before the program starts.
pub(crate) fn inherit(descriptors: &[RawFd]) -> io::Result<()> {
    for descriptor in descriptors {
        // SAFETY: `fcntl` reads and updates the flags of a plain descriptor number.
        let flags = unsafe { libc::fcntl(*descriptor, libc::F_GETFD) };
        // SAFETY: as above.
        if flags < 0
            || unsafe { libc::fcntl(*descriptor, libc::F_SETFD, flags & !libc::FD_CLOEXEC) } != 0
        {
            return Err(io::Error::last_os_error());
        }
    }
    Ok(())
}

/// A shell fragment for a probe sandbox that fails unless the program holds no descriptor
/// resolving to any of `paths`, then writes through every non-stdio descriptor it does hold, at
/// `<descriptor><write_through>`, so the host side can prove the write changed nothing.
///
/// `test A -ef A` first: a shell whose `test` lacked `-ef` would otherwise pass the loop unread.
pub(crate) fn no_descriptor_resolves_to(paths: &[&str], write_through: &str) -> String {
    use std::fmt::Write as _;
    let mut controls = String::new();
    let mut refusals = String::new();
    for path in paths {
        // Writing to a `String` cannot fail.
        let _ = write!(controls, "test {path} -ef {path} && ");
        let _ = write!(refusals, "if test \"$f\" -ef {path}; then exit 1; fi; ");
    }
    format!(
        "{controls}{{ for f in /proc/self/fd/*; do {refusals}case $f in /proc/self/fd/[012]) ;; \
         *) (printf x >\"$f{write_through}\") 2>/dev/null;; esac; :; done; }}"
    )
}

/// A `bwrap` that records the argv it was handed and refuses to be a sandbox, for the cases that
/// assert on what each site of this crate actually builds.
///
/// Recording rather than running is the point: the claim under test is what the argv *said*, and a
/// probe driven through this answers false, which every caller already handles. The log path is
/// baked into the script because every call site passes `env_clear`, so no variable survives to
/// carry it. Each invocation ends with a `.` line, so two of them cannot be read as one.
#[cfg(test)]
pub(crate) fn recording_backend(directory: &Path) -> (PathBuf, PathBuf) {
    let backend = directory.join("bwrap");
    let log = directory.join("argv.log");
    std::fs::write(
        &backend,
        format!(
            "#!/bin/sh\n{{ for argument in \"$@\"; do printf '%s\\n' \"$argument\"; done; \
             printf '.\\n'; }} >>'{}'\nexit 1\n",
            log.display()
        ),
    )
    .expect("write the recording backend");
    std::fs::set_permissions(&backend, std::fs::Permissions::from_mode(0o755))
        .expect("make the recording backend executable");
    (backend, log)
}

/// Every sandbox the recording backend was asked to open, oldest first.
#[cfg(test)]
pub(crate) fn recorded_sandboxes(log: &Path) -> Vec<Vec<String>> {
    let mut sandboxes = Vec::new();
    let mut argv = Vec::new();
    for line in std::fs::read_to_string(log).unwrap_or_default().lines() {
        if line == "." {
            sandboxes.push(std::mem::take(&mut argv));
        } else {
            argv.push(line.to_owned());
        }
    }
    sandboxes
}

/// Fails unless every recorded sandbox carried the whole posture — and unless one was recorded.
///
/// The empty check is not decoration: a site that stopped spawning, or a log written somewhere
/// else, would otherwise satisfy "every recorded sandbox" by recording none. It is a check on the
/// *caller* as much as on the log, because `expected` of zero would let this function state that
/// promise while asserting nothing at all.
#[cfg(test)]
pub(crate) fn assert_recorded_posture(site: &str, sandboxes: &[Vec<String>], expected: usize) {
    assert!(
        expected > 0,
        "{site} pinned zero sandboxes; a case that observes none proves nothing about any argv"
    );
    assert_eq!(
        sandboxes.len(),
        expected,
        "{site} opened {} sandboxes and this case pins {expected}; an unobserved site proves \
         nothing about its argv",
        sandboxes.len()
    );
    for argv in sandboxes {
        for option in USER_NAMESPACE_ARGV {
            assert!(
                argv.iter().any(|part| part == option),
                "{site} built a sandbox without {option}, so a confined child there can nest a \
                 user namespace: {argv:?}"
            );
        }
    }
}

struct Execution {
    observation: Mutex<ExecObservation>,
    notify: Notify,
    cancellation_requested: AtomicBool,
    delivered_signal: Mutex<Option<Signal>>,
    pipe_backpressure: AtomicBool,
    /// Set once `wait_for_child` reaped the child, whatever ended it, in the poll that reaped it
    /// and under `unreaped_child`'s lock.
    child_exited: AtomicBool,
    /// The child's pid while `wait_for_child` has neither reaped it nor begun to end it by a
    /// bound of its own. Its lock is held across each poll that may reap the child, so a stall
    /// that finds a pid here asks about this run's child and no other process (design 36 D5).
    unreaped_child: Mutex<Option<i32>>,
    /// Set by `end_by_bound` under `unreaped_child`'s lock: the supervision began to end the run
    /// by a bound of its own. From then no stall is marked after the exit, also once the
    /// supervision has reaped the child it killed (design 36 D5).
    ended_by_bound: AtomicBool,
    /// Set with `pipe_backpressure` where the child had already exited on its own when the stall
    /// was flagged, reaped (`child_exited`) or not (`unreaped_child`): the stall came after the
    /// program's exit and ended nothing (design 36 D5).
    backpressure_after_exit: AtomicBool,
    pipe: Option<PipeState>,
    started_at: Instant,
    scratch: Option<ScratchObservation>,
    /// Set when the terminal reconciliation could not prove this exec's cgroup empty.
    ///
    /// Only that cause: an `unknown` observation also comes from capsule, resolution, scratch and
    /// metrics failures, none of which leaves a process behind. While set, the tree is killed
    /// again on every signal and every maintenance round, and the entry is carried into
    /// [`ProcessRuntime::unproven`] when the daemon acknowledges the observation.
    cgroup_unproven: AtomicBool,
    /// The tree an image run is bound on, held while any process of the run may still use it:
    /// `run_child` releases it once the run's cgroup is proven empty, and an unproven run keeps
    /// it until this record goes (ADR 0055 decision 6).
    image: Mutex<Option<crate::image::ImageHold>>,
}

struct PipeState {
    stdin: tokio::sync::Mutex<Option<ChildStdin>>,
    output: tokio::sync::Mutex<mpsc::Receiver<PipeFrame>>,
    input_bytes: AtomicU64,
    input_limit: u64,
    frame_limit: usize,
    /// The master end, when this session carries a terminal rather than three pipes.
    ///
    /// Input goes here instead of to `stdin`, because a terminal has one descriptor and the line
    /// discipline on it is what turns a client's bytes into what the child reads.
    terminal: Option<Arc<crate::pty::PtyMaster>>,
}

/// What only the `linux` confinement adapter asks of a start beyond its wire request (design 29).
/// No daemon route and no session sets anything here, so neither changes what the wire answers.
#[derive(Debug, Clone, Copy, Default)]
pub(crate) struct AdapterStart {
    /// Which bytes of each recorded stream are kept within the bound (§ 6).
    pub(crate) retention: OutputRetention,
    /// Refuse a writable subtree that holds a submodule the workspace registers, as `.git`
    /// itself is refused: `confinement.writable-subtree-git` (§ 2).
    pub(crate) refuse_registered_submodules: bool,
    /// Pipe the run's standard input for the adapter's writer (design 32 § 5): three pipes, and
    /// without `live` no live output sender, so the output is recorded as for any exec and never
    /// stalls.
    pub(crate) stdin: bool,
    /// Queue the run's output for the adapter's reader, at most this many frames waiting (design
    /// 32 § 5): the session path's drain, backpressure included, with no truncation marker in the
    /// record, which then begins with exactly the bytes delivered.
    pub(crate) live: Option<usize>,
}

/// The executable lists of one start (design 35 D22): a required argument of every path that
/// builds a run's argv, of a type with no `Default` and no `Copy`, so no caller leaves the lists
/// out without writing so.
///
/// Two constructors and no public field. [`Self::of`] is the adapter's and carries every entry
/// of the admitted profile, refused at the profile's fields `exec_subpaths` and
/// `exec_denied_paths`. `requested` is what the three wire sites of [`ProcessRuntime`] write:
/// the lists of the start's `sandbox` (design 37 § 7), refused at the wire's members
/// `sandbox.exec_subpaths` and `sandbox.exec_denied_paths` (§ 6, amended); `argv` and a
/// declared mount's member are the same on both. **`requested` has no visibility modifier**, so
/// it is private to this module: `crate::confinement::linux` and the crate root, where the
/// adapter's path runs, cannot name it, and a call from either does not compile.
#[derive(Debug)]
pub(crate) struct ExecLists {
    subpaths: Vec<String>,
    denied: Vec<String>,
    caller: crate::exec_gate::Caller,
    /// A wire start's `sandbox`, which rows 3 and 4 of design 37 § 6 are answered from.
    sandbox: Option<Box<substrate_wire::ConfinementRequest>>,
}

impl ExecLists {
    /// The lists of an admitted profile, every entry of them.
    pub(crate) fn of(admitted: &AdmittedProfile) -> Self {
        Self {
            subpaths: admitted.profile().exec_subpaths.clone(),
            denied: admitted.profile().exec_denied_paths.clone(),
            caller: crate::exec_gate::Caller::Adapter,
            sandbox: None,
        }
    }

    /// The lists a wire start's `sandbox` names, as it names them. An absent allow-list is no
    /// list. A present and empty one is refused here, by the daemon's row 2 of design 37 § 6:
    /// the driver never takes it for no list, which would run every program of the view.
    ///
    /// Before that the lists are held to their wire bounds, row 1 of that table, as the driver
    /// holds every other member of a start to its lexical rule: a caller that is not the daemon
    /// gets the same answer, and no entry is located for a list over its bound.
    fn requested(sandbox: &substrate_wire::ConfinementRequest) -> Result<Self, DriverError> {
        use substrate_wire::WireValidationError::{
            ExecListEntryDuplicate, ExecListEntryInvalid, ExecListExceeded,
        };

        match substrate_wire::validate_exec_lists(sandbox) {
            Ok(()) => {}
            Err(
                ExecListExceeded { address }
                | ExecListEntryInvalid { address }
                | ExecListEntryDuplicate { address },
            ) => {
                return Err(DriverError::refused(
                    "request.schema-invalid",
                    "An executable list is over its bound, or holds an empty, over-long or \
                     repeated entry.",
                    address,
                ));
            }
            Err(_) => {
                return Err(DriverError::refused(
                    "request.schema-invalid",
                    "The executable lists are not valid.",
                    "input",
                ));
            }
        }
        if sandbox.exec_subpaths.as_ref().is_some_and(Vec::is_empty) {
            let [row, ..] = substrate_wire::EXEC_LIST_REFUSALS;
            return Err(DriverError::refused(
                row.code,
                row.message.unwrap_or_default(),
                substrate_wire::EXEC_SUBPATHS_ADDRESS,
            ));
        }
        Ok(Self {
            subpaths: sandbox.exec_subpaths.clone().unwrap_or_default(),
            denied: sandbox.exec_denied_paths.clone(),
            caller: crate::exec_gate::Caller::Wire,
            sandbox: Some(Box::new(sandbox.clone())),
        })
    }

    /// A list of `entries`, for the cases that have no admitted profile at hand.
    #[cfg(test)]
    pub(crate) fn listing(entries: &[&str]) -> Self {
        Self {
            subpaths: entries.iter().map(|entry| (*entry).to_owned()).collect(),
            denied: Vec::new(),
            caller: crate::exec_gate::Caller::Adapter,
            sandbox: None,
        }
    }

    /// [`Self::listing`], with `denied` as the deny-list.
    #[cfg(test)]
    pub(crate) fn listing_and_denying(entries: &[&str], denied: &[&str]) -> Self {
        Self {
            denied: denied.iter().map(|entry| (*entry).to_owned()).collect(),
            ..Self::listing(entries)
        }
    }

    /// Whether the start carries no list, and so runs as it did before the lists existed.
    pub(crate) fn is_empty(&self) -> bool {
        self.subpaths.is_empty() && self.denied.is_empty()
    }

    /// The deny-list entries, as the profile wrote them.
    pub(crate) fn denied(&self) -> &[String] {
        &self.denied
    }

    /// The allow-list entries, as the profile wrote them.
    pub(crate) fn subpaths(&self) -> &[String] {
        &self.subpaths
    }

    /// Whose start the lists are: the addresses a refused entry is answered at.
    pub(crate) fn caller(&self) -> crate::exec_gate::Caller {
        self.caller
    }
}

/// One start's executable gate (design 35 D20, D24): a fresh read-only descriptor of the helper's
/// sealed bytes for bubblewrap to bind, and the helper's options for this start's lists.
#[derive(Debug)]
pub(crate) struct GateStart {
    /// Above the secret-slot range and close-on-exec, as every descriptor bubblewrap consumes.
    descriptor: OwnedFd,
    /// What the run is held to: the helper's options once the start's variables are known.
    lists: substrate_exec_gate::Lists,
}

/// Design 35 D29: a start with an executable list and a controlling terminal. Taking the
/// terminal needs `setsid --ctty` between bubblewrap and the program, and on a listed start
/// nothing runs in the view before the helper applied the list. The code is the one a pty
/// start has always answered where the driver cannot give a confined process a terminal. The
/// text is the wire's, row 5 of design 37 § 6.
fn listed_terminal_unserved() -> DriverError {
    let [_, _, _, row, ..] = substrate_wire::EXEC_LIST_REFUSALS;
    DriverError::unserved(row.code, row.message.unwrap_or_default(), "mode")
}

/// Design 35 D29: on a start with an executable list the driver owns one more mount of the
/// view, the helper's at [`crate::exec_gate::GATE_MOUNT`], bound after every declared one. A
/// declared read-only root, read-only file or writable root at or beneath it is refused here,
/// before admission, by the code its kind has for a mount the driver owns:
/// `exec.read-only-root-invalid`, `exec.read-only-file-mount-reserved` and
/// `exec.writable-root-mount-reserved`. The comparison is of the text: another spelling of the
/// path is not canonical, and admission refuses it for that. The one mount above the helper's
/// is `/`, which admission refuses for every start, with or without a list, as a path no
/// declared mount may have: `exec.read-only-root-invalid`, `exec.read-only-file-path-invalid`
/// and `exec.writable-root-mount-invalid`. A start without a list has no helper and no such
/// mount, and the wire crate's rules alone decide there.
fn listed_mounts_leave_the_helpers(
    lists: &ExecLists,
    input: &ExecStartInput,
) -> Result<(), DriverError> {
    const GATE: &str = crate::exec_gate::GATE_MOUNT;
    if lists.is_empty() {
        return Ok(());
    }
    let taken = |mount: &str| {
        mount
            .strip_prefix(GATE)
            .is_some_and(|rest| rest.is_empty() || rest.starts_with('/'))
    };
    let refused = |code: &'static str, what: &str, address: &'static str| {
        DriverError::refused(
            code,
            format!(
                "A declared {what} is mounted at or beneath {GATE}, which a run held to an \
                 executable list keeps for the helper that applies the list."
            ),
            address,
        )
    };
    if input.read_only_roots.iter().any(|root| taken(&root.mount)) {
        return Err(refused(
            substrate_wire::READ_ONLY_ROOT_INVALID,
            "read-only root",
            "read_only_roots",
        ));
    }
    if input.read_only_files.iter().any(|file| taken(&file.mount)) {
        return Err(refused(
            substrate_wire::READ_ONLY_FILE_MOUNT_RESERVED,
            "read-only file",
            "read_only_files",
        ));
    }
    if input.writable_roots.iter().any(|root| taken(root.mount())) {
        return Err(refused(
            substrate_wire::EXEC_WRITABLE_ROOT_MOUNT_RESERVED,
            "writable root",
            "writable_roots",
        ));
    }
    Ok(())
}

/// The program's whole environment on a start with a list (design 35 D28), which the helper is
/// given as operands: one value per name, and the same variables a start without a list gets
/// from bubblewrap's `--setenv` options and the `env` stage after them. Later sources replace
/// earlier ones in that order (the baseline, the request, the slot mapping, the trust anchor),
/// and `PWD` is the request's own or absent, never the directory bubblewrap changed to.
fn listed_environment(
    environment: &substrate_wire::ExecEnvironment,
    slot_mapping: Option<String>,
    ca_bundle: bool,
) -> Vec<(String, String)> {
    let mut variables = std::collections::BTreeMap::new();
    for name in &environment.allow {
        variables.insert(name.as_str().to_owned(), baseline_value(*name).to_owned());
    }
    for (name, value) in &environment.set {
        variables.insert(name.clone(), value.clone());
    }
    if let Some(mapping) = slot_mapping {
        variables.insert(substrate_wire::SECRET_SLOTS_ENV.to_owned(), mapping);
    }
    if ca_bundle {
        variables.insert(
            "SSL_CERT_FILE".to_owned(),
            substrate_wire::APERTURE_CA_BUNDLE_PATH.to_owned(),
        );
    }
    match environment.set.get("PWD") {
        Some(value) => variables.insert("PWD".to_owned(), value.clone()),
        None => variables.remove("PWD"),
    };
    variables.into_iter().collect()
}

#[derive(Debug, Clone, Copy)]
struct PipeSettings {
    capture: substrate_wire::CaptureMode,
    input_limit: u64,
    frame_limit: usize,
    queued_frames: usize,
    /// The initial window, present exactly when this start asked for `mode: "pty"`.
    window: Option<PtyWindow>,
}

/// What the confined child's three standard descriptors are.
enum ChildChannel {
    /// No live channel: stdin is `/dev/null` and output is captured through pipes.
    Quiet,
    /// Three separately attributed pipes (ADR 0007).
    Pipes,
    /// One terminal, inherited as descriptors 0, 1 and 2. Stdout and stderr *are* the same file
    /// here, which is the mechanical reason ADR 0007 forbids running a machine protocol on one.
    Terminal(Box<[OwnedFd; 3]>),
}

struct PreparedCapsule {
    directory: tempfile::TempDir,
    applied: AppliedExecutionCapsule,
}

#[derive(Clone)]
struct ScratchObservation {
    path: PathBuf,
    limit: substrate_wire::StorageLimit,
    quotas: Arc<crate::quota::ProjectQuotas>,
}

impl ScratchObservation {
    fn usage(&self) -> Result<substrate_wire::StorageUsage, DriverError> {
        self.quotas.usage(&self.path, self.limit)
    }
}

struct PreparedScratch {
    observation: ScratchObservation,
    active: bool,
}

impl PreparedScratch {
    fn close(mut self) -> bool {
        let removed = std::fs::remove_dir_all(&self.observation.path).is_ok()
            && !self.observation.path.exists();
        let released = removed
            && self
                .observation
                .quotas
                .release(&self.observation.path)
                .is_ok();
        self.active = !released;
        released
    }
}

impl Drop for PreparedScratch {
    fn drop(&mut self) {
        if self.active {
            let _ = std::fs::remove_dir_all(&self.observation.path);
            let _ = self.observation.quotas.release(&self.observation.path);
        }
    }
}

/// What admission pinned: the workspace directory, then each declared read-only root and each
/// writable host root, every one an open descriptor the mounts bind (design 26 § 3, ADR 0038).
type Admitted = (
    OwnedFd,
    Vec<crate::read_only_roots::PinnedRoot>,
    Vec<crate::writable_roots::PinnedWritableRoot>,
);

/// Stable directory objects for every workspace mount, the read-write default included.
///
/// The workspace root is pinned at admission beneath the configured workspace root without
/// following a link (`crate::fs::pin_workspace_directory`), and each narrower subtree is opened
/// component by component from it the same way. Bubblewrap mounts each descriptor itself
/// (`--bind-fd`/`--ro-bind-fd`), so neither a concurrent rename nor an adopted entry swapped for a
/// symlink after adopt can redirect an admitted mount. No workspace is ever bound by path.
pub(crate) struct PreparedWorkspaceAccess {
    root: OwnedFd,
    /// `true` for the read-write default: the root is bound writable and there are no subtrees.
    writable_root: bool,
    subtrees: Vec<(OwnedFd, String)>,
}

impl PreparedWorkspaceAccess {
    /// The pinned workspace directory itself, which `/workspace` binds.
    pub(crate) fn root(&self) -> &OwnedFd {
        &self.root
    }

    /// Every pinned descriptor, which the confinement backend must inherit to mount.
    pub(crate) fn raw_fds(&self) -> Vec<RawFd> {
        std::iter::once(self.root.as_raw_fd())
            .chain(
                self.subtrees
                    .iter()
                    .map(|(directory, _)| directory.as_raw_fd()),
            )
            .collect()
    }

    /// The read-write root at `/workspace`; or, for a narrower access, the root read-only at
    /// `/workspace`, then each admitted subtree read-write over it.
    ///
    /// Descriptor binds, never `/proc/self/fd/<n>` as a path: bubblewrap mounts the pinned object,
    /// checks the mount is that object, and closes the descriptor before the program starts. A
    /// descriptor bound by path stays open in the program, which reopens it through
    /// `/proc/self/fd/<n>` on the host's writable mount and writes the read-only workspace.
    pub(crate) fn bind_args(&self) -> Vec<String> {
        if self.writable_root {
            return vec![
                "--bind-fd".to_owned(),
                self.root.as_raw_fd().to_string(),
                "/workspace".to_owned(),
            ];
        }
        let mut argv = vec![
            "--ro-bind-fd".to_owned(),
            self.root.as_raw_fd().to_string(),
            "/workspace".to_owned(),
        ];
        for (directory, subtree) in &self.subtrees {
            argv.push("--bind-fd".to_owned());
            argv.push(directory.as_raw_fd().to_string());
            argv.push(format!("/workspace/{subtree}"));
        }
        argv
    }
}

/// Moves a pinned descriptor above every descriptor a secret slot may be placed at, so placing one
/// in the child can never replace it (ADR 0012's range is `3..=MAX_SECRET_SLOT_FD`).
pub(crate) fn above_secret_slots(descriptor: &OwnedFd) -> Option<OwnedFd> {
    let floor = RawFd::try_from(substrate_wire::MAX_SECRET_SLOT_FD + 1).ok()?;
    // SAFETY: duplicates a live descriptor; the result is owned below.
    let raised = unsafe { libc::fcntl(descriptor.as_raw_fd(), libc::F_DUPFD_CLOEXEC, floor) };
    // SAFETY: `fcntl` returned a new descriptor owned by this scope.
    (raised >= 0).then(|| unsafe { OwnedFd::from_raw_fd(raised) })
}

/// Moves a driver-owned descriptor that bubblewrap consumes — the launch barrier, the info pipe,
/// the seccomp program — above the slot range, close-on-exec, and closes the original.
///
/// A secret slot is `dup2`ed onto its declared number in `pre_exec`, so a driver descriptor left
/// at a low number would be replaced by the slot's bytes: bubblewrap would install the slot as the
/// seccomp program, or never block on the barrier (ADR 0012, ADR 0033).
pub(crate) fn bubblewrap_descriptor(
    descriptor: OwnedFd,
    role: &str,
) -> Result<OwnedFd, DriverError> {
    let raised = above_secret_slots(&descriptor).ok_or_else(|| {
        DriverError::failed(
            "exec.spawn-failed",
            format!(
                "{role} descriptor could not be moved above the secret-slot range: {}",
                io::Error::last_os_error()
            ),
        )
    });
    // The low original goes now: only the raised copy may reach bubblewrap.
    drop(descriptor);
    raised
}

/// Refuses a start in which any descriptor bubblewrap inherits could be replaced by a slot.
///
/// Every descriptor in `inherited` must lie above `MAX_SECRET_SLOT_FD`, where no slot can be
/// declared, and so be distinct from every placement target. [`bubblewrap_descriptor`] and
/// [`above_secret_slots`] put them there; this is the check that a new descriptor added without
/// them is refused by name before the spawn rather than silently replaced after it.
pub(crate) fn inherited_clear_of_slots(
    inherited: &[RawFd],
    placements: &[(RawFd, RawFd)],
) -> Result<(), DriverError> {
    let ceiling = RawFd::try_from(substrate_wire::MAX_SECRET_SLOT_FD).unwrap_or(RawFd::MAX);
    for descriptor in inherited {
        if *descriptor <= ceiling
            || placements
                .iter()
                .any(|(source, target)| source == descriptor || target == descriptor)
        {
            return Err(DriverError::failed(
                "exec.spawn-failed",
                format!(
                    "driver descriptor {descriptor} lies in the secret-slot range \
                     3..={ceiling}, where a slot placement could replace it"
                ),
            ));
        }
    }
    Ok(())
}

impl Execution {
    fn new(
        observation: ExecObservation,
        pipe: Option<PipeState>,
        started_at: Instant,
        scratch: Option<ScratchObservation>,
    ) -> Self {
        Self {
            observation: Mutex::new(observation),
            notify: Notify::new(),
            cancellation_requested: AtomicBool::new(false),
            delivered_signal: Mutex::new(None),
            pipe_backpressure: AtomicBool::new(false),
            child_exited: AtomicBool::new(false),
            unreaped_child: Mutex::new(None),
            ended_by_bound: AtomicBool::new(false),
            backpressure_after_exit: AtomicBool::new(false),
            pipe,
            started_at,
            scratch,
            cgroup_unproven: AtomicBool::new(false),
            image: Mutex::new(None),
        }
    }
}

pub struct ProcessRuntime {
    config: HostConfig,
    capability: CapabilitySnapshot,
    backend_binding: Option<crate::probe::ProbedBackend>,
    executions: Arc<Mutex<HashMap<String, Arc<Execution>>>>,
    reservations: Arc<Mutex<HashSet<String>>>,
    /// Exec id to cgroup name, for every acknowledged exec whose cgroup was never proven empty.
    ///
    /// The observation is gone from `executions`, but the tree may not be: `Cgroup` has no `Drop`,
    /// so nothing else kills it before the next start's `reconcile_orphans`. Each entry holds one
    /// tracking slot, so the map is bounded by `max_tracked_execs` and an id in it cannot be
    /// started again. An entry leaves only when its cgroup is proven empty and removed, or is gone.
    unproven: Arc<Mutex<HashMap<String, String>>>,
    active: Arc<AtomicUsize>,
    quotas: Option<Arc<crate::quota::ProjectQuotas>>,
    /// The workspaces-root descriptor the driver pinned at open: every exec resolves its
    /// workspace beneath it, as the file routes do, never by re-opening the root's path. `None`
    /// only when no root could be opened, which no workspace can then be resolved beneath.
    workspace_root: Option<Arc<OwnedFd>>,
    /// The executable gate the driver read and sealed at open, and whether its probe proved the
    /// allow-list with it (design 35 D15, D20). A start with a list needs both; nothing runs with
    /// a weaker list (invariant 3).
    exec_gate: Option<Arc<ExecGate>>,
    exec_subpaths_proved: bool,
    /// Whether the probe proved the deny-list with the helper (design 35 § 9).
    exec_denied_paths_proved: bool,
    /// The local endpoint sockets live runs hold (ADR 0054 decision 6).
    local_endpoint_claims: crate::local_endpoint::Claims,
    /// The image store, only where the open's probe proved the image view (ADR 0055 decision
    /// 8). `None` refuses every start that names an image `image.archive-unserved`.
    images: Option<crate::image::ImageStore>,
}

impl ProcessRuntime {
    #[cfg(test)]
    pub fn new(config: HostConfig, capability: CapabilitySnapshot) -> Result<Self, DriverError> {
        let root = File::open(&config.workspace_root)
            .ok()
            .map(|root| Arc::new(OwnedFd::from(root)));
        Self::new_with_quotas(config, capability, None, root, None, false)
    }

    pub(crate) fn new_with_quotas(
        config: HostConfig,
        capability: CapabilitySnapshot,
        quotas: Option<Arc<crate::quota::ProjectQuotas>>,
        workspace_root: Option<Arc<OwnedFd>>,
        exec_gate: Option<Arc<ExecGate>>,
        exec_subpaths_proved: bool,
    ) -> Result<Self, DriverError> {
        // The deny-list's proof is given afterwards, by [`Self::proving_exec_denied_paths`].
        let backend_binding =
            crate::probe::probe_backend(&config, exec_gate.as_deref().map(ExecGate::sha256));
        let runtime = Self {
            config,
            capability,
            backend_binding,
            exec_gate,
            exec_subpaths_proved,
            exec_denied_paths_proved: false,
            local_endpoint_claims: crate::local_endpoint::Claims::default(),
            images: None,
            executions: Arc::new(Mutex::new(HashMap::new())),
            reservations: Arc::new(Mutex::new(HashSet::new())),
            unproven: Arc::new(Mutex::new(HashMap::new())),
            active: Arc::new(AtomicUsize::new(0)),
            quotas,
            workspace_root,
        };
        let process_trees_reconciled = runtime.reconcile_orphans()?;
        runtime.reconcile_capsules(process_trees_reconciled)?;
        runtime.reconcile_apertures(process_trees_reconciled)?;
        runtime.reconcile_scratch(process_trees_reconciled)?;
        Ok(runtime)
    }

    fn reconcile_orphans(&self) -> Result<bool, DriverError> {
        let Some(root) = self.config.cgroup_root.as_deref() else {
            return Ok(false);
        };
        let entries = std::fs::read_dir(root).map_err(|error| {
            DriverError::failed(
                "exec.cgroup-read-failed",
                format!("cgroup delegation: {error}"),
            )
        })?;
        for entry in entries {
            let entry = entry.map_err(|error| {
                DriverError::failed("exec.cgroup-read-failed", format!("cgroup entry: {error}"))
            })?;
            let Some(name) = entry.file_name().to_str().map(ToOwned::to_owned) else {
                continue;
            };
            if !name.starts_with("substrate-ex_") {
                continue;
            }
            let cgroup = Cgroup::existing(root, &name)?;
            cgroup.kill_all()?;
            let mut reconciled = false;
            for _ in 0..20 {
                if cgroup.prove_empty_and_remove().is_ok() {
                    reconciled = true;
                    break;
                }
                std::thread::sleep(Duration::from_millis(25));
            }
            if !reconciled {
                return Err(DriverError::failed(
                    "exec.cgroup-not-empty",
                    "An orphaned exec cgroup could not be proven empty.",
                ));
            }
        }
        Ok(true)
    }

    /// Kill and observe every tracked process tree before the daemon runtime is allowed to exit.
    pub async fn shutdown(&self) -> Result<(), DriverError> {
        let mut ids = self.executions.lock().keys().cloned().collect::<Vec<_>>();
        ids.sort_unstable();
        let mut first_error = None;
        for id in ids {
            let input = ExecSignalInput {
                signal: Signal::Kill,
                grace_ms: 0,
            };
            if let Err(error) = self.signal(&id, &input).await
                && error.code != "resource.not-found"
                && first_error.is_none()
            {
                first_error = Some(error);
            }
        }
        // Trees already acknowledged but never proven gone, so a clean stop leaves the next
        // start's `reconcile_orphans` as little as possible to refuse on.
        self.retry_unproven().await;
        if let Some(error) = first_error {
            Err(error)
        } else {
            Ok(())
        }
    }

    /// Kill again every exec tree whose cgroup was never proven empty, and forget each one that
    /// now is. The daemon runs this once per maintenance round.
    ///
    /// The observation each one recorded stays `unknown`; only the kill is retried.
    pub async fn retry_unproven(&self) {
        let mut targets = self
            .executions
            .lock()
            .iter()
            .filter(|(_, execution)| execution.cgroup_unproven.load(Ordering::Acquire))
            .filter_map(|(id, execution)| {
                let name = execution.observation.lock().cgroup.clone()?;
                Some((id.clone(), name))
            })
            .collect::<Vec<_>>();
        targets.extend(
            self.unproven
                .lock()
                .iter()
                .map(|(id, name)| (id.clone(), name.clone())),
        );
        if targets.is_empty() {
            return;
        }
        let proven = self.kill_unproven(targets).await;
        self.forget_proven(&proven);
    }

    fn reconcile_capsules(&self, process_trees_reconciled: bool) -> Result<(), DriverError> {
        let entries = match std::fs::read_dir(&self.config.capsule_root) {
            Ok(entries) => entries,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(()),
            Err(error) => {
                return Err(DriverError::failed(
                    "capsule.reconcile-failed",
                    format!("capsule root: {error}"),
                ));
            }
        };
        let mut reconciled = 0_usize;
        for entry in entries {
            if !process_trees_reconciled {
                return Err(DriverError::failed(
                    "capsule.reconcile-unproven",
                    "Stale capsule cleanup requires successful cgroup-root reconciliation.",
                ));
            }
            let entry = entry.map_err(|error| {
                DriverError::failed(
                    "capsule.reconcile-failed",
                    format!("capsule entry: {error}"),
                )
            })?;
            reconciled = reconciled.checked_add(1).ok_or_else(|| {
                DriverError::failed(
                    "capsule.reconcile-failed",
                    "Capsule reconciliation count overflowed.",
                )
            })?;
            if reconciled > self.config.max_tracked_execs {
                return Err(DriverError::failed(
                    "capsule.reconcile-limit",
                    "Stale capsule count exceeds the configured tracked-exec bound.",
                ));
            }
            let name = entry.file_name();
            let Some(name) = name.to_str() else {
                return Err(DriverError::failed(
                    "capsule.reconcile-invalid",
                    "A stale capsule has a non-UTF-8 name.",
                ));
            };
            if !name.starts_with("capsule-")
                || !name
                    .bytes()
                    .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-')
            {
                return Err(DriverError::failed(
                    "capsule.reconcile-invalid",
                    "The capsule root contains an unexpected entry.",
                ));
            }
            let path = entry.path();
            let metadata = std::fs::symlink_metadata(&path).map_err(|error| {
                DriverError::failed(
                    "capsule.reconcile-failed",
                    format!("stale capsule metadata: {error}"),
                )
            })?;
            if !metadata.file_type().is_dir() || metadata.file_type().is_symlink() {
                return Err(DriverError::failed(
                    "capsule.reconcile-invalid",
                    "A stale capsule is not a private directory.",
                ));
            }
            std::fs::remove_dir_all(&path).map_err(|error| {
                DriverError::failed(
                    "capsule.reconcile-failed",
                    format!("stale capsule cleanup: {error}"),
                )
            })?;
            if path.try_exists().map_err(|error| {
                DriverError::failed(
                    "capsule.reconcile-failed",
                    format!("stale capsule absence: {error}"),
                )
            })? {
                return Err(DriverError::failed(
                    "capsule.reconcile-failed",
                    "A stale capsule could not be proven absent.",
                ));
            }
        }
        Ok(())
    }

    fn reconcile_apertures(&self, process_trees_reconciled: bool) -> Result<(), DriverError> {
        let root = &self.config.aperture_root;
        let entries = match std::fs::read_dir(root) {
            Ok(entries) => entries,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(()),
            Err(error) => {
                return Err(DriverError::failed(
                    "aperture.reconcile-failed",
                    format!("aperture root: {error}"),
                ));
            }
        };
        for (index, entry) in entries.enumerate() {
            if !process_trees_reconciled {
                return Err(DriverError::failed(
                    "aperture.reconcile-unproven",
                    "Stale aperture cleanup requires successful cgroup-root reconciliation.",
                ));
            }
            if index >= self.config.max_tracked_execs {
                return Err(DriverError::failed(
                    "aperture.reconcile-limit",
                    "Stale aperture count exceeds the configured tracked-exec bound.",
                ));
            }
            let entry = entry.map_err(|error| {
                DriverError::failed(
                    "aperture.reconcile-failed",
                    format!("aperture entry: {error}"),
                )
            })?;
            let name = entry.file_name();
            let Some(name) = name.to_str() else {
                return Err(DriverError::failed(
                    "aperture.reconcile-invalid",
                    "The aperture root contains a non-UTF-8 entry.",
                ));
            };
            if !name.starts_with("aperture-")
                || !name
                    .bytes()
                    .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-')
            {
                return Err(DriverError::failed(
                    "aperture.reconcile-invalid",
                    "The aperture root contains an unexpected entry.",
                ));
            }
            let path = entry.path();
            let metadata = std::fs::symlink_metadata(&path).map_err(|error| {
                DriverError::failed(
                    "aperture.reconcile-failed",
                    format!("stale aperture metadata: {error}"),
                )
            })?;
            if !metadata.file_type().is_dir() || metadata.file_type().is_symlink() {
                return Err(DriverError::failed(
                    "aperture.reconcile-invalid",
                    "A stale aperture is not a private directory.",
                ));
            }
            std::fs::remove_dir_all(&path).map_err(|error| {
                DriverError::failed(
                    "aperture.reconcile-failed",
                    format!("stale aperture cleanup: {error}"),
                )
            })?;
        }
        Ok(())
    }

    fn reconcile_scratch(&self, process_trees_reconciled: bool) -> Result<(), DriverError> {
        let Some(quotas) = self.quotas.as_ref() else {
            return Ok(());
        };
        let root = self.config.scratch_root();
        for (index, entry) in std::fs::read_dir(&root)
            .map_err(|error| {
                DriverError::failed("scratch.reconcile-failed", format!("scratch root: {error}"))
            })?
            .enumerate()
        {
            if !process_trees_reconciled || index >= self.config.max_tracked_execs {
                return Err(DriverError::failed(
                    "scratch.reconcile-limit",
                    "Scratch cleanup is unproven or exceeds the tracked-exec bound.",
                ));
            }
            let entry = entry.map_err(|error| {
                DriverError::failed(
                    "scratch.reconcile-failed",
                    format!("scratch entry: {error}"),
                )
            })?;
            let name = entry.file_name();
            let Some(name) = name.to_str() else {
                return Err(DriverError::failed(
                    "scratch.reconcile-invalid",
                    "A scratch entry has a non-UTF-8 name.",
                ));
            };
            if !name.starts_with("scratch-ex_")
                || !name
                    .bytes()
                    .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-'))
                || !entry.file_type().is_ok_and(|kind| kind.is_dir())
            {
                return Err(DriverError::failed(
                    "scratch.reconcile-invalid",
                    "The scratch root contains an unexpected entry.",
                ));
            }
            std::fs::remove_dir_all(entry.path()).map_err(|error| {
                DriverError::failed(
                    "scratch.reconcile-failed",
                    format!("scratch cleanup: {error}"),
                )
            })?;
            quotas.release(&entry.path())?;
        }
        Ok(())
    }

    pub async fn start(
        &self,
        id: &str,
        workspace: &Path,
        input: &ExecStartInput,
    ) -> DispatchOutcome<ExecObservation> {
        let lists = match ExecLists::requested(&input.sandbox) {
            Ok(lists) => lists,
            Err(error) => return DispatchOutcome::NotDispatched(error),
        };
        self.start_inner(
            id,
            workspace,
            &[],
            input,
            None,
            AdapterStart::default(),
            &lists,
            None,
        )
        .await
    }

    /// [`Self::start`] with what only the `linux` confinement adapter asks beyond the wire
    /// request (design 29): another retention than the head, and the registered-submodule rule.
    /// No wire request can name either. `lists` is the admitted profile's executable lists
    /// (design 35 D22): required, so an adapter start cannot leave them out.
    pub(crate) async fn start_for_adapter(
        &self,
        id: &str,
        workspace: &Path,
        input: &ExecStartInput,
        adapter: AdapterStart,
        lists: ExecLists,
    ) -> DispatchOutcome<ExecObservation> {
        self.start_inner(id, workspace, &[], input, None, adapter, &lists, None)
            .await
    }

    /// [`Self::start`], also binding each writable Git root the daemon admitted (ADR 0038 kind 2).
    pub async fn start_with_git_roots(
        &self,
        id: &str,
        workspace: &Path,
        git_roots: &[crate::GitRootBinding],
        input: &ExecStartInput,
    ) -> DispatchOutcome<ExecObservation> {
        self.start_wire(id, workspace, git_roots, input, None).await
    }

    /// A wire exec start, on the host's base view or on `image`: the lists are the start's own.
    async fn start_wire(
        &self,
        id: &str,
        workspace: &Path,
        git_roots: &[crate::GitRootBinding],
        input: &ExecStartInput,
        image: Option<&str>,
    ) -> DispatchOutcome<ExecObservation> {
        let lists = match ExecLists::requested(&input.sandbox) {
            Ok(lists) => lists,
            Err(error) => return DispatchOutcome::NotDispatched(error),
        };
        self.start_inner(
            id,
            workspace,
            git_roots,
            input,
            None,
            AdapterStart::default(),
            &lists,
            image,
        )
        .await
    }

    /// [`Self::start_with_git_roots`] on the published tree `image` of the driver's image store
    /// (ADR 0055 decision 7): the tree's top-level entries replace the host's system paths in
    /// the view, read-only, and the tree is held until the run's cgroup is proven empty.
    pub async fn start_on_image(
        &self,
        id: &str,
        workspace: &Path,
        git_roots: &[crate::GitRootBinding],
        input: &ExecStartInput,
        image: &str,
    ) -> DispatchOutcome<ExecObservation> {
        self.start_wire(id, workspace, git_roots, input, Some(image))
            .await
    }

    /// [`Self::start_pipe_with_git_roots`] on the published tree `image`, as
    /// [`Self::start_on_image`] runs an exec. A `pty` session on an image is refused
    /// `session.pty-unserved`.
    pub async fn start_pipe_on_image(
        &self,
        id: &str,
        workspace: &Path,
        git_roots: &[crate::GitRootBinding],
        input: &PipeSessionStartInput,
        image: &str,
    ) -> DispatchOutcome<ExecObservation> {
        self.start_pipe_inner(id, workspace, git_roots, input, Some(image))
            .await
    }

    /// Starts a confined process with bounded live stdin/stdout/stderr pipes.
    pub async fn start_pipe(
        &self,
        id: &str,
        workspace: &Path,
        input: &PipeSessionStartInput,
    ) -> DispatchOutcome<ExecObservation> {
        self.start_pipe_with_git_roots(id, workspace, &[], input)
            .await
    }

    /// [`Self::start_pipe`], also binding each writable Git root the daemon admitted.
    pub async fn start_pipe_with_git_roots(
        &self,
        id: &str,
        workspace: &Path,
        git_roots: &[crate::GitRootBinding],
        input: &PipeSessionStartInput,
    ) -> DispatchOutcome<ExecObservation> {
        self.start_pipe_inner(id, workspace, git_roots, input, None)
            .await
    }

    async fn start_pipe_inner(
        &self,
        id: &str,
        workspace: &Path,
        git_roots: &[crate::GitRootBinding],
        input: &PipeSessionStartInput,
        image: Option<&str>,
    ) -> DispatchOutcome<ExecObservation> {
        // **The mode gate is outermost, and nothing precedes it at either entry point.** That is
        // the whole ordering rule, and it is a rule rather than a preference because the two ports
        // are two implementations of one contract: a request that earns several refusals must not
        // be told a different one by each. `0.10.0` states it in
        // `vectors/http/pty-session-unserved-outranks-a-missing-window.json` and in the
        // `session.pty-refusal-order` coverage requirement.
        //
        // Four checks exist at both ports. Their relative order agrees member for member —
        // `pty fact` < `window shape` < {`wait`, `session bounds`} — which is what
        // `the_two_entry_points_name_one_refusal_for_a_pty_start_that_earns_two` and
        // `the_overlapping_checks_rank_the_same_at_both_entry_points` assert. Everything after
        // those four is each port's own business: the daemon owns request shape, this owns host
        // capability, and the daemon is always reached first, so a driver refusal is only ever
        // visible for something the daemon admitted.
        //
        // `session.window-invalid` and `session.wait-invalid` both invite a client on a
        // terminal-less deployment to change the request and retry into a refusal it can never get
        // past; `session.pty-unserved` says stop. In no case is a pipe session started instead
        // (design 13, invariant 3).
        if input.capture == substrate_wire::CaptureMode::Unrecorded
            && self.capability.facts.sessions_unrecorded != Some(true)
        {
            return DispatchOutcome::NotDispatched(DriverError::unserved(
                substrate_wire::SESSION_CAPTURE_UNSERVED,
                "This driver does not support unrecorded sessions.",
                "capture",
            ));
        }
        if input.mode == SessionMode::Pty && self.capability.facts.sessions_pty != Some(true) {
            return DispatchOutcome::NotDispatched(DriverError::unserved(
                substrate_wire::SESSION_PTY_UNSERVED,
                "This driver did not prove it can give a confined process a controlling terminal.",
                "mode",
            ));
        }
        if substrate_wire::validate_session_window(input.mode, input.window.as_ref()).is_err() {
            return DispatchOutcome::NotDispatched(DriverError::refused(
                substrate_wire::SESSION_WINDOW_INVALID,
                "A pty session declares an initial window within the closed cell bounds, and a raw-pipe session declares none.",
                "window",
            ));
        }
        // Rank 3, to match the daemon. The driver used to reach this only inside `start_inner`,
        // after the exec shape, so the two ports ranked the confinement floor and the exec shape in
        // opposite orders — the same defect as the `wait` pair, one member over.
        if self.config.cgroup_root.is_none() {
            return DispatchOutcome::NotDispatched(sandbox_unavailable());
        }
        if input.exec.wait {
            return DispatchOutcome::NotDispatched(DriverError::refused(
                substrate_wire::SESSION_WAIT_INVALID,
                "A raw-pipe session cannot use synchronous exec wait.",
                "wait",
            ));
        }
        if input.input_limit_bytes == 0
            || input.frame_limit_bytes == 0
            || input.frame_limit_bytes > PIPE_FRAME_BYTES as u64
            || input.queued_frames == 0
            || input.queued_frames
                > u32::try_from(PIPE_QUEUED_FRAMES).expect("queue ceiling fits u32")
        {
            return DispatchOutcome::NotDispatched(DriverError::exhausted(
                substrate_wire::SESSION_LIMIT_UNSERVED,
                "Raw-pipe bounds exceed the host development profile.",
                "session",
            ));
        }
        let settings = PipeSettings {
            capture: input.capture,
            input_limit: input.input_limit_bytes,
            frame_limit: usize::try_from(input.frame_limit_bytes)
                .expect("bounded frame fits usize"),
            queued_frames: usize::try_from(input.queued_frames).expect("bounded queue fits usize"),
            window: match input.mode {
                SessionMode::Pipes => None,
                SessionMode::Pty => input.window,
            },
        };
        let lists = match ExecLists::requested(&input.exec.sandbox) {
            Ok(lists) => lists,
            Err(error) => return DispatchOutcome::NotDispatched(error),
        };
        // A session keeps the head of what it forwarded live (design 29 § 6).
        self.start_inner(
            id,
            workspace,
            git_roots,
            &input.exec,
            Some(settings),
            AdapterStart::default(),
            &lists,
            image,
        )
        .await
    }

    /// Refuses a start that carries an executable list on a driver that cannot hold a run to it:
    /// no helper was configured, the probe did not prove the list with it (design 35 D19), or
    /// the open withheld the fact and holds no helper (D27).
    /// The adapter's admission refuses such a profile first; this is the driver's own answer, so
    /// no caller starts a listed run without its list.
    fn exec_lists_served(&self, lists: &ExecLists) -> Result<(), DriverError> {
        if lists.is_empty() {
            return Ok(());
        }
        // Admission refuses a deny-list beside no allow-list (D13); this is the driver's own
        // answer, because on `linux` an empty allow-list runs every program of the view. A
        // wire start's is row 3 of design 37 § 6, with the table's message.
        if lists.subpaths().is_empty() {
            let [_, row, ..] = substrate_wire::EXEC_LIST_REFUSALS;
            let message = match lists.sandbox {
                Some(_) => row.message.unwrap_or_default(),
                None => "A run with an executable deny-list needs an allow-list beside it.",
            };
            return Err(DriverError::refused(
                crate::confinement::EXEC_DENIED_PATHS_WITHOUT_SUBPATHS,
                message,
                lists.caller().denied(),
            ));
        }
        // A wire start's row 4: the code, address and message `exec_lists_fact_refusal` gives
        // for what this driver proved, read as the facts a snapshot would publish.
        if let Some(sandbox) = &lists.sandbox {
            let subpaths = self.exec_gate.is_some() && self.exec_subpaths_proved;
            let facts = substrate_wire::CapabilityFacts {
                confinement_exec_subpaths: subpaths.then_some(true),
                confinement_exec_denied_paths: (subpaths && self.exec_denied_paths_proved)
                    .then_some(true),
                ..substrate_wire::CapabilityFacts::default()
            };
            return match substrate_wire::exec_lists_fact_refusal(sandbox, &facts) {
                Some((row, address, message)) => {
                    Err(DriverError::unserved(row.code, message, address))
                }
                None => Ok(()),
            };
        }
        if !(self.exec_gate.is_some() && self.exec_subpaths_proved) {
            return Err(DriverError::unserved(
                crate::confinement::FACT_UNSERVED,
                "This host did not prove an executable allow-list, so a run that carries one is \
                 not started.",
                lists.caller().entry(),
            ));
        }
        if !lists.denied().is_empty() && !self.exec_denied_paths_proved {
            return Err(DriverError::unserved(
                crate::confinement::FACT_UNSERVED,
                "This host did not prove an executable deny-list, so a run that carries one is \
                 not started.",
                lists.caller().denied(),
            ));
        }
        Ok(())
    }

    /// Records what the driver's probe proved of the deny-list (design 35 § 9): without it a
    /// start that carries one is refused before dispatch.
    #[must_use]
    pub(crate) fn proving_exec_denied_paths(mut self, proved: bool) -> Self {
        self.exec_denied_paths_proved = proved;
        self
    }

    /// Records the image store the open proved the image view for (ADR 0055 decision 8):
    /// without it every start that names an image is refused `image.archive-unserved`.
    #[must_use]
    pub(crate) fn serving_images(mut self, store: Option<crate::image::ImageStore>) -> Self {
        self.images = store;
        self
    }

    /// What a start that names an image is refused before anything is pinned (ADR 0055
    /// decisions 7 and 8), in this order: the digest's form, the store's fact, an executable
    /// list, `PWD` in `env.set`, and a controlling terminal, whose `setsid --ctty` stage is a
    /// host program the image view does not hold.
    fn admit_image_shape(
        &self,
        digest: &str,
        input: &ExecStartInput,
        lists: &ExecLists,
        terminal: bool,
    ) -> Result<(), DriverError> {
        use crate::image::view::ADDRESS;
        if crate::image::digest_hex(digest).is_err() {
            return Err(DriverError::refused(
                crate::image::IMAGE_DIGEST_INVALID,
                "An image is named by `sha256:` and 64 lower-case hex digits.",
                ADDRESS,
            ));
        }
        if self.images.is_none() {
            return Err(DriverError::unserved(
                crate::image::IMAGE_ARCHIVE_UNSERVED,
                "This host did not prove a run on an image, so a start that names one is not \
                 started.",
                ADDRESS,
            ));
        }
        if !lists.is_empty() || input.sandbox.exec_subpaths.is_some() {
            return Err(DriverError::unserved(
                crate::image::IMAGE_EXEC_LISTS_UNSERVED,
                "A run on an image is not held to an executable list: the driver judges a list \
                 against the host's system paths, which the image replaces.",
                ADDRESS,
            ));
        }
        if input.env.set.contains_key("PWD") {
            return Err(DriverError::refused(
                crate::image::IMAGE_ENV_PWD_UNSERVED,
                "A run on an image starts its program with no environment stage, so `PWD` is \
                 bubblewrap's and cannot be set.",
                "env.set",
            ));
        }
        if terminal {
            return Err(DriverError::unserved(
                substrate_wire::SESSION_PTY_UNSERVED,
                "A run on an image is given no controlling terminal: taking one needs a host \
                 program the image view does not hold.",
                "mode",
            ));
        }
        Ok(())
    }

    /// Holds the tree of `digest` and pins its view for one start, after every mount of the
    /// start was pinned: each mount target beneath a tree entry must be in the tree (ADR 0055
    /// decision 7).
    #[allow(clippy::too_many_arguments)] // Every mount the start pinned is a target to check.
    fn prepare_image(
        &self,
        digest: &str,
        input: &ExecStartInput,
        capsule: bool,
        read_only_roots: &[crate::read_only_roots::PinnedRoot],
        read_only_files: &[crate::read_only_files::PinnedFile],
        writable_roots: &[crate::writable_roots::PinnedWritableRoot],
    ) -> Result<(crate::image::ImageHold, crate::image::view::ImageView), DriverError> {
        use crate::image::view::{ImageView, MountTarget, TargetKind, shadowed_names};
        let Some(store) = self.images.as_ref() else {
            return Err(DriverError::unserved(
                crate::image::IMAGE_ARCHIVE_UNSERVED,
                "This host did not prove a run on an image, so a start that names one is not \
                 started.",
                crate::image::view::ADDRESS,
            ));
        };
        let hold = store.hold(digest).map_err(|error| match error {
            crate::image::ImageError::NotFound => DriverError {
                class: crate::DriverErrorClass::NotFound,
                code: crate::image::IMAGE_NOT_FOUND,
                message: "The image store holds no tree of this digest.".to_owned(),
                address: Some(crate::image::view::ADDRESS.to_owned()),
                retriable: false,
            },
            crate::image::ImageError::DigestInvalid => DriverError::refused(
                crate::image::IMAGE_DIGEST_INVALID,
                "An image is named by `sha256:` and 64 lower-case hex digits.",
                crate::image::view::ADDRESS,
            ),
            other => DriverError::failed("image.view-failed", format!("image view: {other}")),
        })?;
        let view = ImageView::pin(
            hold.root(),
            shadowed_names(capsule, input.scratch.is_some()),
        )?;
        let listed =
            (!input.sandbox.apertures.is_empty()).then_some(input.sandbox.apertures.as_slice());
        let apertures = Self::select_apertures(
            &self.config,
            self.capability.facts.exec_egress_apertures.as_ref(),
            &input.sandbox,
            listed,
        )
        .is_ok_and(|apertures| !apertures.is_empty());
        let mut targets = Vec::new();
        targets.extend(read_only_roots.iter().map(|root| MountTarget {
            path: root.mount(),
            kind: TargetKind::Directory,
            address: "read_only_roots",
        }));
        targets.extend(writable_roots.iter().map(|root| MountTarget {
            path: root.mount(),
            kind: TargetKind::Directory,
            address: "writable_roots",
        }));
        targets.extend(read_only_files.iter().map(|file| MountTarget {
            path: file.mount(),
            kind: TargetKind::File,
            address: "read_only_files",
        }));
        if apertures {
            targets.push(MountTarget {
                path: substrate_wire::APERTURE_HOSTS_PATH,
                kind: TargetKind::File,
                address: "sandbox.apertures",
            });
            if self.config.ca_bundle.is_some() {
                targets.push(MountTarget {
                    path: substrate_wire::APERTURE_CA_BUNDLE_PATH,
                    kind: TargetKind::File,
                    address: "sandbox.apertures",
                });
            }
        }
        view.require_targets(&targets)?;
        Ok((hold, view))
    }

    /// This start's executable gate, or `None` for a start without a list, whose argv is then
    /// what it was before the lists existed (design 35 D5). Every entry and the program are
    /// located in the mounts the start pinned, and each one the view cannot carry is its named
    /// refusal here, before anything is dispatched (D3).
    fn gate_start(
        &self,
        lists: &ExecLists,
        input: &ExecStartInput,
        workspace_access: &PreparedWorkspaceAccess,
        read_only_roots: &[crate::read_only_roots::PinnedRoot],
        read_only_files: &[crate::read_only_files::PinnedFile],
        writable_roots: &[crate::writable_roots::PinnedWritableRoot],
    ) -> Result<Option<GateStart>, DriverError> {
        self.exec_lists_served(lists)?;
        let (false, Some(gate)) = (lists.is_empty(), self.exec_gate.as_deref()) else {
            return Ok(None);
        };
        let unresolved = |what: &str, error: &io::Error| {
            DriverError::failed(
                "exec.spawn-failed",
                format!("executable gate {what}: {error}"),
            )
        };
        let program = input.argv.first().map_or("", String::as_str);
        let planned = crate::exec_gate::plan(
            gate,
            lists.caller(),
            lists.subpaths(),
            lists.denied(),
            program,
            &crate::exec_gate::View {
                workspace: workspace_access.root(),
                read_only_roots,
                read_only_files,
                writable_roots,
                scratch: input.scratch.is_some(),
            },
            &self.config,
        )?;
        // A fresh open file description per start: bubblewrap reads the bytes to their end.
        let descriptor = gate
            .reopen()
            .map_err(|error| unresolved("descriptor", &error))
            .and_then(|descriptor| bubblewrap_descriptor(descriptor, "executable gate"))?;
        Ok(Some(GateStart {
            descriptor,
            lists: planned,
        }))
    }

    #[allow(clippy::too_many_arguments)] // The lists are a required argument of their own (D22).
    #[allow(clippy::too_many_lines)] // Admission, spawn barrier, and durable observation stay adjacent.
    async fn start_inner(
        &self,
        id: &str,
        workspace: &Path,
        git_roots: &[crate::GitRootBinding],
        input: &ExecStartInput,
        pipe_settings: Option<PipeSettings>,
        adapter: AdapterStart,
        lists: &ExecLists,
        image: Option<&str>,
    ) -> DispatchOutcome<ExecObservation> {
        // ADR 0055 decision 7, before the executable lists are judged: a run on an image is
        // never held to one, whatever this host proved of them.
        if let Some(digest) = image
            && let Err(error) = self.admit_image_shape(
                digest,
                input,
                lists,
                pipe_settings.is_some_and(|settings| settings.window.is_some()),
            )
        {
            return DispatchOutcome::NotDispatched(error);
        }
        if let Err(error) = self.exec_lists_served(lists) {
            return DispatchOutcome::NotDispatched(error);
        }
        // Design 35 D29, before anything is pinned or allocated: a run held to a list is given
        // no controlling terminal. The argv builder refuses the same pair.
        if !lists.is_empty() && pipe_settings.is_some_and(|settings| settings.window.is_some()) {
            return DispatchOutcome::NotDispatched(listed_terminal_unserved());
        }
        // And no declared mount lands on the helper's own (D29).
        if let Err(error) = listed_mounts_leave_the_helpers(lists, input) {
            return DispatchOutcome::NotDispatched(error);
        }
        let retention = adapter.retention;
        let (pinned, read_only_roots, writable_roots) =
            match self.admit(id, workspace, git_roots, input) {
                Ok(admitted) => admitted,
                Err(error) => return DispatchOutcome::NotDispatched(error),
            };
        // In the directory the run binds, after every subtree was shown to exist (design 29 § 2).
        if adapter.refuse_registered_submodules
            && let Err(error) =
                crate::submodules::refuse_registered_submodules(&pinned, &input.workspace_access)
        {
            return DispatchOutcome::NotDispatched(error);
        }
        let workspace_access =
            match Self::prepare_workspace_access(&pinned, &input.workspace_access) {
                Ok(value) => value,
                Err(error) => return DispatchOutcome::NotDispatched(error),
            };
        // Only the raised copy inside `workspace_access` reaches bubblewrap.
        drop(pinned);
        // Pinned at admission: the object bound is the object inspected (ADR 0033).
        let read_only_files = match crate::read_only_files::pin(&input.read_only_files) {
            Ok(value) => value,
            Err(error) => return DispatchOutcome::NotDispatched(error),
        };
        let capsule = match self.prepare_capsule(input.capsule.as_ref()) {
            Ok(value) => value,
            Err(error) => return DispatchOutcome::NotDispatched(error),
        };
        // Before the permit, the cgroup and the spawn: an absent or symlinked directory is
        // refused without running anything (design 26 § 1), in the objects the mounts bind.
        if let Err(error) = crate::workdir::check_present(
            input,
            &workspace_access.root,
            capsule.as_ref().map(|capsule| capsule.directory.path()),
            &read_only_roots,
            &writable_roots,
        ) {
            return DispatchOutcome::NotDispatched(error);
        }
        // Before the permit, the cgroup and the spawn, in the objects the mounts bind: an entry
        // or a program the view cannot carry is refused without running anything (design 35 D3).
        let gate = match self.gate_start(
            lists,
            input,
            &workspace_access,
            &read_only_roots,
            &read_only_files,
            &writable_roots,
        ) {
            Ok(value) => value,
            Err(error) => return DispatchOutcome::NotDispatched(error),
        };
        // Held from here to the end of the run, and pinned in the objects the mounts bind: a
        // mount target the read-only tree does not hold is refused without running anything.
        let (image_hold, image_view) = match image {
            Some(digest) => match self.prepare_image(
                digest,
                input,
                capsule.is_some(),
                &read_only_roots,
                &read_only_files,
                &writable_roots,
            ) {
                Ok((hold, view)) => (Some(hold), Some(view)),
                Err(error) => return DispatchOutcome::NotDispatched(error),
            },
            None => (None, None),
        };
        let permit =
            match ActivePermit::acquire(Arc::clone(&self.active), self.config.max_concurrent_execs)
            {
                Ok(value) => value,
                Err(error) => return DispatchOutcome::NotDispatched(error),
            };
        let mut tracking = match TrackingReservation::acquire(
            Arc::clone(&self.executions),
            Arc::clone(&self.reservations),
            &self.unproven,
            id,
            self.config.max_tracked_execs,
        ) {
            Ok(value) => value,
            Err(error) => return DispatchOutcome::NotDispatched(error),
        };
        let Some(cgroup_root) = self.config.cgroup_root.as_deref() else {
            return DispatchOutcome::NotDispatched(sandbox_unavailable());
        };
        let cgroup = match Cgroup::create(cgroup_root, id, input, self.config.exec_cpu_cores) {
            Ok(value) => value,
            Err(outcome) => {
                // Created but not proven empty again: the group is this exec's to retry.
                if matches!(outcome, DispatchOutcome::OutcomeUnknown(_)) {
                    tracking.carry(cgroup_root, exec_cgroup_name(id));
                }
                return outcome;
            }
        };
        // Every containment from here on that cannot prove this group empty ends the dispatch
        // `OutcomeUnknown` without tracking it; the reservation carries the group into the
        // unproven retry instead of forgetting it.
        tracking.carry(cgroup_root, cgroup.name().to_owned());
        let scratch = match self.prepare_scratch(id, input.scratch) {
            Ok(scratch) => scratch,
            Err(error) => return contain_cgroup(&cgroup, error),
        };
        // Selected again rather than carried out of `admit`, because it is a pure function of the
        // request and the configuration and re-asking is cheaper than threading a borrow through
        // every early return above.
        // An absent list and an empty one are the same request on the wire; `Some(&[])` would be
        // a list that selects nothing, which `select_apertures` refuses.
        let listed =
            (!input.sandbox.apertures.is_empty()).then_some(input.sandbox.apertures.as_slice());
        let apertures = match Self::select_apertures(
            &self.config,
            self.capability.facts.exec_egress_apertures.as_ref(),
            &input.sandbox,
            listed,
        ) {
            Ok(value) => value,
            Err(error) => return contain_cgroup(&cgroup, error),
        };
        // ADR 0054 decision 6: every local endpoint socket this run relays to is held from here,
        // before anything is spawned, until its apertures are torn down.
        let local_claims = match self.claim_local_endpoints(id, &apertures) {
            Ok(value) => value,
            Err(error) => return contain_cgroup(&cgroup, error),
        };
        // Generated before the spawn because bubblewrap binds it, and installed after, because the
        // namespace it points into does not exist yet.
        let resolution = if apertures.is_empty() {
            None
        } else {
            match crate::egress::GeneratedResolution::prepare(
                &apertures,
                self.config.ca_bundle.as_deref(),
                &self.config.aperture_root,
            ) {
                Ok(value) => Some(value),
                Err(error) => return contain_cgroup(&cgroup, error),
            }
        };
        // The end bubblewrap reads sits above the slot range, so no slot placement can replace it.
        let (sync_read, sync_write) = match pipe()
            .and_then(|(read, write)| Ok((bubblewrap_descriptor(read, "launch barrier")?, write)))
        {
            Ok(pipe) => pipe,
            Err(error) => {
                return contain_cgroup(&cgroup, error);
            }
        };
        let sync_fd = sync_read.as_raw_fd();
        // Trap 2: the namespace to bind the aperture in belongs to the pid bubblewrap *reports*,
        // never to the bubblewrap process itself. The end bubblewrap writes sits above the slot
        // range, as the barrier does.
        let info = if apertures.is_empty() {
            None
        } else {
            match pipe()
                .and_then(|(read, write)| Ok((read, bubblewrap_descriptor(write, "info pipe")?)))
            {
                Ok(pipe) => Some(pipe),
                Err(error) => return contain_cgroup(&cgroup, error),
            }
        };
        let info_fd = info.as_ref().map(|(_, write)| write.as_raw_fd());
        // Last thing before spawn, first thing released after it. Every admission check and the
        // backend recheck are behind us, so a start that will not run never reads a credential
        // (`docs/design/11-sealed-secret-slots.md` § 4).
        let slots = match crate::secrets::SecretSlotSet::acquire(
            &self.config.secret_slots,
            &input.secret_slots,
        ) {
            Ok(slots) => slots,
            Err(error) => return contain_cgroup(&cgroup, error),
        };
        // Allocated last, so a start that will not run never takes a pty off the host's global
        // count. Failure is `exhausted` and retriable: that count is a resource other tenants can
        // fill and free, which is not the same claim as "this host cannot do terminals".
        let terminal = match pipe_settings.and_then(|settings| settings.window) {
            Some(window) => match crate::pty::open(window) {
                Ok(pair) => Some(pair),
                Err(error) => {
                    return contain_cgroup(
                        &cgroup,
                        DriverError::exhausted(
                            substrate_wire::SESSION_PTY_EXHAUSTED,
                            format!("pty allocation: {error}"),
                            "session",
                        ),
                    );
                }
            },
            None => None,
        };
        let channel = match terminal.as_ref() {
            Some(pair) => match child_terminal_descriptors(pair) {
                Ok(descriptors) => ChildChannel::Terminal(descriptors),
                Err(error) => return contain_cgroup(&cgroup, error),
            },
            None if pipe_settings.is_some() || adapter.stdin => ChildChannel::Pipes,
            None => ChildChannel::Quiet,
        };
        let (mut command, seccomp) = match self.command(
            input,
            sync_fd,
            channel,
            capsule.as_ref(),
            &slots,
            resolution.as_ref(),
            info_fd,
            scratch.as_ref(),
            &workspace_access,
            &read_only_files,
            &read_only_roots,
            &writable_roots,
            gate.as_ref(),
            image_view.as_ref(),
        ) {
            Ok(value) => value,
            Err(error) => return contain_cgroup(&cgroup, error),
        };
        let write_fd = sync_write.as_raw_fd();
        let placements = slots.placements();
        let mut retained = slots.retained(Some(sync_fd));
        if let Some(fd) = info_fd.and_then(|fd| u32::try_from(fd).ok()) {
            retained.push(fd);
            retained.sort_unstable();
            retained.dedup();
        }
        retained.push(u32::try_from(seccomp.as_raw_fd()).expect("seccomp descriptor fits u32"));
        // Inherited by bubblewrap only: it mounts each through its descriptor bind and closes it
        // before the program starts, so none is open in the confined program (ADR 0023, ADR 0033,
        // design 26 § 3).
        let workspace_fds = workspace_access
            .raw_fds()
            .into_iter()
            .chain(
                read_only_files
                    .iter()
                    .map(crate::read_only_files::PinnedFile::raw_fd),
            )
            .chain(
                read_only_roots
                    .iter()
                    .map(crate::read_only_roots::PinnedRoot::raw_fd),
            )
            .chain(
                writable_roots
                    .iter()
                    .map(crate::writable_roots::PinnedWritableRoot::raw_fd),
            )
            // The helper's sealed bytes, which bubblewrap copies into the view and closes.
            .chain(gate.as_ref().map(|gate| gate.descriptor.as_raw_fd()))
            // The image's top-level entries, which bubblewrap binds and closes.
            .chain(
                image_view
                    .iter()
                    .flat_map(crate::image::view::ImageView::raw_fds),
            )
            .collect::<Vec<_>>();
        retained.extend(
            workspace_fds
                .iter()
                .map(|fd| u32::try_from(*fd).expect("workspace descriptor fits u32")),
        );
        retained.sort_unstable();
        retained.dedup();
        // Every descriptor bubblewrap consumes, and nothing else: the launch barrier, the info
        // pipe, the seccomp program and the pinned mounts. Each is close-on-exec in this process,
        // so no other spawn inherits it; this child clears the flag in `pre_exec`, and bubblewrap
        // closes each before the program starts. All of them lie above the slot range, which the
        // check below proves rather than assumes.
        let inherited = [Some(sync_fd), info_fd, Some(seccomp.as_raw_fd())]
            .into_iter()
            .flatten()
            .chain(workspace_fds)
            .collect::<Vec<_>>();
        if let Err(error) = inherited_clear_of_slots(&inherited, &placements) {
            return contain_cgroup(&cgroup, error);
        }
        // The child joins the exec's cgroup itself, as the first thing it does after the fork. The
        // descriptor is close-on-exec and not retained, so `place_and_close` closes it and
        // bubblewrap never holds it. A join that fails ends the child before `execve` and is the
        // spawn's own error below: nothing ran, inside the cgroup or outside it.
        let procs = match cgroup.open_procs() {
            Ok(procs) => procs,
            Err(error) => return contain_cgroup(&cgroup, error),
        };
        let procs_fd = procs.as_raw_fd();
        // SAFETY: pre_exec runs after fork; it invokes only async-signal-safe libc calls and does
        // not allocate. The captured descriptors are plain integers owned by the parent until spawn,
        // and the vectors are built before the fork and only read after it.
        unsafe {
            command.as_std_mut().pre_exec(move || {
                join_cgroup(procs_fd)?;
                if libc::close(write_fd) != 0 {
                    return Err(std::io::Error::last_os_error());
                }
                inherit(&inherited)?;
                crate::secrets::place_and_close(&placements, &retained)?;
                if libc::prctl(libc::PR_SET_NO_NEW_PRIVS, 1, 0, 0, 0) != 0 {
                    return Err(std::io::Error::last_os_error());
                }
                Ok(())
            });
        }
        let spawned = command.spawn();
        drop(procs);
        // The parent's copies of the terminal go with the builder: while any of them is open the
        // master never sees the child's exit, so a session that ended would read as one that stalled.
        drop(command);
        // bubblewrap holds its own copies now; the driver keeps none for the life of a waited exec.
        drop(read_only_roots);
        drop(image_view);
        // What was bound, taken from the pinned roots before they go, never from the request:
        // the host path is the declared one the descriptor was opened from (ADR 0038 decision 6).
        let applied_writable_roots = writable_roots
            .iter()
            .map(crate::writable_roots::PinnedWritableRoot::applied)
            .collect::<Vec<_>>();
        drop(writable_roots);
        let mut child = match spawned {
            Ok(child) => child,
            // The forked child reports one error number and not the step it came from: joining
            // the exec's cgroup, preparing its descriptors, or executing the backend.
            Err(error) => {
                return contain_cgroup(
                    &cgroup,
                    DriverError::failed(
                        "exec.spawn-failed",
                        format!(
                            "The forked child ended before the confinement backend executed \
                             (joining the exec's cgroup, preparing descriptors, or executing \
                             the backend): {error}"
                        ),
                    ),
                );
            }
        };
        drop(sync_read);
        let terminal = match terminal {
            Some(pair) => {
                drop(pair.slave);
                match crate::pty::PtyMaster::new(pair.master) {
                    Ok(master) => Some(Arc::new(master)),
                    Err(error) => {
                        return contain_spawned(
                            child,
                            cgroup,
                            DriverError::failed(
                                substrate_wire::SESSION_PTY_FAILED,
                                format!("pty master: {error}"),
                            ),
                        )
                        .await;
                    }
                }
            }
            None => None,
        };
        // The child now holds the only copy. A memfd has no name in any filesystem, so this is the
        // whole release: when the last descriptor goes, the kernel frees the memory.
        let applied_slots = slots.applied();
        drop(slots);
        let Some(leader_pid) = child.id() else {
            let error =
                DriverError::failed("exec.spawn-failed", "spawn returned no process identity");
            return contain_spawned(child, cgroup, error).await;
        };
        // The leader put itself in the cgroup before it executed (`join_cgroup`), so there is no
        // process of this run to move here and none to look for.
        //
        // Between the namespace existing and the child running: every aperture is there for every
        // instruction the child executes, and for none before it (ADR 0013). The info pipe exists
        // exactly when there are apertures to install.
        let installed = match info {
            Some((info_read, info_write)) => {
                drop(info_write);
                let mut reader = std::fs::File::from(info_read);
                let Some(sandbox_pid) = crate::egress::read_sandbox_pid(&mut reader) else {
                    return contain_spawned(
                        child,
                        cgroup,
                        DriverError::failed(
                            "exec.aperture-install-failed",
                            "The confinement backend reported no sandbox process identity.",
                        ),
                    )
                    .await;
                };
                match crate::egress::install_all(&apertures, id, sandbox_pid, Some(&cgroup.procs()))
                {
                    Ok(mut installed) => {
                        installed.hold(local_claims);
                        Some(installed)
                    }
                    // Nothing partial: every aperture exists exactly as declared, or the dispatch
                    // is refused with the forwarders already started reaped and the sandbox torn
                    // down around them.
                    Err(error) => return contain_spawned(child, cgroup, error).await,
                }
            }
            None => None,
        };
        let started_at = Instant::now();
        if let Err(error) = release_barrier(&sync_write) {
            return contain_spawned(child, cgroup, error).await;
        }
        drop(sync_write);

        let applied_capsule = capsule.as_ref().map(|value| value.applied.clone());
        let applied = AppliedConfinement {
            // ADR 0055 decision 8: the digest of the tree the run is bound on, as the store
            // observed it.
            image: image_hold.as_ref().map(|hold| substrate_wire::ImageRef {
                digest: hold.digest(),
            }),
            requires: input.sandbox.requires.clone(),
            writable_roots: applied_writable_roots,
            capability_snapshot: self.capability.snapshot.clone(),
            cgroup: Some(cgroup.name().to_owned()),
            filesystem: if applied_capsule.is_some() {
                AppliedFilesystem::WorkspaceReadWriteCapsuleReadOnlySystemReadOnly
            } else {
                AppliedFilesystem::WorkspaceReadWriteSystemReadOnly
            },
            // Reported, never inferred: what is here is what the forwarder was actually given,
            // and the destination is the pinned address rather than the configured host string.
            network: installed
                .as_ref()
                .map_or(AppliedNetwork::None, applied_network),
            profile: SandboxProfile::Workspace,
            workspace_access: input.workspace_access.clone(),
            capsule: applied_capsule,
            // What was mounted, not what was asked for: `admit` refused anything it could not
            // mount exactly as declared, so by here the two are the same list — and a reader gets
            // it from the record rather than from the fact that a build happened to succeed.
            read_only_roots: input.read_only_roots.clone(),
            // Bound, as roots are mounted: `pin` refused anything it could not bind exactly as
            // declared (ADR 0033).
            read_only_files: input.read_only_files.clone(),
            // Placed, not requested: this list is taken from the acquired set, so it names what
            // actually crossed into the child.
            secret_slots: applied_slots,
            // The directory bubblewrap was told to start the program in, which `check_present`
            // found before the spawn. One removed after it is named on the observation by
            // `record_workdir_missing`, beside this record.
            workdir: input.workdir.clone(),
            // Held to, as sent (design 37 § 4): `gate_start` refused every list this run could
            // not be held to. An adapter start's lists are its profile's, which its own record
            // names, and its wire request names none.
            exec_subpaths: input.sandbox.exec_subpaths.clone(),
            exec_denied_paths: input.sandbox.exec_denied_paths.clone(),
        };
        let resource = Exec {
            unrecorded_output: pipe_settings
                .filter(|s| s.capture == substrate_wire::CaptureMode::Unrecorded)
                .map(|_| substrate_wire::UnrecordedOutput::default()),
            id: id.to_owned(),
            kind: ExecKind::Exec,
            workspace: input.workspace.clone(),
            state: ExecState::Running,
            observed_at: Utc::now(),
            requested: input.sandbox.clone(),
            applied: Some(applied),
            exit: None,
            usage: input
                .measurements
                .contains(&substrate_wire::ExecMeasurement::ResourceUsage)
                .then(|| substrate_wire::ExecUsage::Pending {
                    observed_at: Utc::now(),
                }),
            lease: None,
            refusal: None,
        };
        let observation = ExecObservation {
            resource,
            stdout: Vec::new(),
            stderr: Vec::new(),
            stdout_truncated: false,
            stderr_truncated: false,
            // Nothing kept yet, and the total unknown until each stream is read to its end.
            stdout_kept: Some(RetentionBuffer::new(retention.stdout, 0).kept()),
            stderr_kept: Some(RetentionBuffer::new(retention.stderr, 0).kept()),
            output_complete: false,
            cgroup: Some(cgroup.name().to_owned()),
            leader_pid: Some(leader_pid),
            end_of_run: None,
        };
        let (pipe_sender, pipe) = if let Some(settings) = pipe_settings {
            let stdin = if terminal.is_some() {
                None
            } else if let Some(stdin) = child.stdin.take() {
                Some(stdin)
            } else {
                let error = DriverError::failed(
                    substrate_wire::SESSION_STDIN_MISSING,
                    "Raw-pipe process did not expose stdin.",
                );
                return contain_spawned(child, cgroup, error).await;
            };
            let (sender, receiver) = mpsc::channel(settings.queued_frames);
            (
                Some(sender),
                Some(PipeState {
                    stdin: tokio::sync::Mutex::new(stdin),
                    output: tokio::sync::Mutex::new(receiver),
                    input_bytes: AtomicU64::new(0),
                    input_limit: settings.input_limit,
                    frame_limit: settings.frame_limit,
                    terminal: terminal.clone(),
                }),
            )
        } else if adapter.stdin || adapter.live.is_some() {
            let stdin = if adapter.stdin {
                let Some(stdin) = child.stdin.take() else {
                    let error = DriverError::failed(
                        substrate_wire::SESSION_STDIN_MISSING,
                        "The adapter's piped process did not expose stdin.",
                    );
                    return contain_spawned(child, cgroup, error).await;
                };
                Some(stdin)
            } else {
                None
            };
            // Without live output the receiver's sender is dropped here, so nothing is ever
            // queued, and the output is recorded through `drain_capped` without a sender.
            let (sender, receiver) = match adapter.live {
                Some(queued) => {
                    let (sender, receiver) = mpsc::channel(queued.clamp(1, PIPE_QUEUED_FRAMES));
                    (Some(sender), receiver)
                }
                None => (None, mpsc::channel(1).1),
            };
            (
                sender,
                Some(PipeState {
                    stdin: tokio::sync::Mutex::new(stdin),
                    output: tokio::sync::Mutex::new(receiver),
                    input_bytes: AtomicU64::new(0),
                    input_limit: crate::confinement::MAX_STDIN_BYTES,
                    frame_limit: PIPE_FRAME_BYTES,
                    terminal: None,
                }),
            )
        } else {
            (None, None)
        };
        let output_bound = Arc::new(AtomicBool::new(false));
        let execution = Arc::new(Execution::new(
            observation.clone(),
            pipe,
            started_at,
            scratch.as_ref().map(|scratch| scratch.observation.clone()),
        ));
        *execution.image.lock() = image_hold;
        tracking.install(Arc::clone(&execution));
        let timeout = Duration::from_millis(input.limits.timeout_ms);
        let cpu_budget_micros = input.limits.cpu_millis.saturating_mul(1_000);
        let output_limit = usize::try_from(input.limits.output_bytes)
            .unwrap_or(usize::MAX)
            .min(usize::try_from(self.config.output_limit_bytes).unwrap_or(usize::MAX));
        tokio::spawn(run_child(
            child,
            cgroup,
            Arc::clone(&execution),
            timeout,
            cpu_budget_micros,
            output_limit,
            retention,
            pipe_sender,
            pipe_settings.map_or(PIPE_FRAME_BYTES, |settings| settings.frame_limit),
            capsule,
            installed,
            resolution,
            permit,
            terminal,
            output_bound,
            started_at,
            scratch,
            // The adapter's live record begins with exactly the bytes it delivered (design 32
            // § 3), so no marker replaces its last ones.
            adapter.live.is_none(),
        ));
        if input.wait {
            if let Err(error) =
                wait_terminal(&execution, timeout.saturating_add(Duration::from_secs(5))).await
            {
                return DispatchOutcome::OutcomeUnknown(error);
            }
            DispatchOutcome::Observed(execution.observation.lock().clone())
        } else {
            DispatchOutcome::Observed(observation)
        }
    }

    pub async fn write_pipe(&self, id: &str, bytes: &[u8]) -> Result<(), DriverError> {
        let execution = self.execution(id)?;
        let pipe = execution.pipe.as_ref().ok_or_else(|| {
            DriverError::refused(
                substrate_wire::SESSION_NOT_PIPE,
                "Exec is not a raw-pipe session.",
                "session",
            )
        })?;
        if bytes.is_empty() || bytes.len() > pipe.frame_limit {
            return Err(DriverError::exhausted(
                substrate_wire::SESSION_FRAME_LIMIT,
                "Raw-pipe input frame is outside the admitted bounds.",
                "frame",
            ));
        }
        let count = u64::try_from(bytes.len()).expect("usize fits u64");
        let admitted =
            pipe.input_bytes
                .fetch_update(Ordering::AcqRel, Ordering::Acquire, |current| {
                    current
                        .checked_add(count)
                        .filter(|next| *next <= pipe.input_limit)
                });
        if admitted.is_err() {
            return Err(DriverError::exhausted(
                substrate_wire::SESSION_INPUT_LIMIT,
                "Raw-pipe input exceeds the admitted byte limit.",
                "stdin",
            ));
        }
        if let Some(terminal) = pipe.terminal.as_ref() {
            // The same guard `resize_pty` carries, for the same reason: the master outlives the
            // child, so its input queue keeps accepting bytes with no slave left to read them.
            // Reporting that as delivered tells a client its input reached a process that has
            // finished. The raw-pipe branch below gets this for free — its descriptor is gone — and
            // a terminal has to be asked.
            if is_terminal(execution.observation.lock().resource.state) {
                return Err(DriverError::refused(
                    substrate_wire::SESSION_PTY_ENDED,
                    "The pty session has ended; its child already finished, so nothing can read this input.",
                    "session",
                ));
            }
            // Straight at the master: the line discipline between it and the child is what turns
            // these bytes into what the child reads, and into the echo the client sees back.
            return terminal.write_all(bytes).await.map_err(|error| {
                DriverError::failed(
                    substrate_wire::SESSION_WRITE_FAILED,
                    format!("pty input: {error}"),
                )
            });
        }
        let mut stdin = pipe.stdin.lock().await;
        let Some(stdin) = stdin.as_mut() else {
            return Err(DriverError::refused(
                substrate_wire::SESSION_INPUT_CLOSED,
                "Raw-pipe stdin is already closed.",
                "stdin",
            ));
        };
        stdin.write_all(bytes).await.map_err(|error| {
            DriverError::failed(
                substrate_wire::SESSION_WRITE_FAILED,
                format!("raw-pipe stdin: {error}"),
            )
        })?;
        stdin.flush().await.map_err(|error| {
            DriverError::failed(
                substrate_wire::SESSION_WRITE_FAILED,
                format!("raw-pipe stdin: {error}"),
            )
        })
    }

    pub async fn close_pipe_input(&self, id: &str) -> Result<(), DriverError> {
        let execution = self.execution(id)?;
        let pipe = execution.pipe.as_ref().ok_or_else(|| {
            DriverError::refused(
                substrate_wire::SESSION_NOT_PIPE,
                "Exec is not a raw-pipe session.",
                "session",
            )
        })?;
        if pipe.terminal.is_some() {
            // A pty has no half-close (design 13). A client ends input by sending the terminal's
            // own end-of-file character as ordinary input bytes, which is line-discipline
            // behaviour and not a frame.
            return Err(DriverError::refused(
                substrate_wire::SESSION_INPUT_CLOSE_UNSERVED,
                "A pty session has no half-close; send the terminal's own end-of-file character as input.",
                "session",
            ));
        }
        pipe.stdin.lock().await.take();
        Ok(())
    }

    /// Applies a new window to a live terminal.
    ///
    /// The kernel signals the foreground process group; the child observes the change with
    /// `TIOCGWINSZ` the way any process does. Nothing is injected into the environment: `COLUMNS`
    /// and `LINES` would go stale at exactly this call (design 13).
    ///
    /// Both guards are here rather than only in the daemon, because this is the driver port and a
    /// port is a contract. The cell bound is a bound on the *terminal*, and the terminal lives
    /// here: `TIOCSWINSZ` takes an `unsigned short`, so a caller that skipped the frame decoder
    /// could hand the child a 65535x65535 window, which is not a display but an amplification knob
    /// — programs allocate per-cell buffers when the size changes, and that allocation is spent
    /// from the run's own memory bound (`substrate_wire::MAX_PTY_WINDOW_COLUMNS`). And the master
    /// descriptor outlives the child, so the ioctl succeeds long after anything can observe it;
    /// reporting that as applied would tell a client a child saw a window no process will ever
    /// read.
    ///
    /// # Errors
    ///
    /// Returns [`substrate_wire::SESSION_RESIZE_INVALID`] for a window outside the closed cell
    /// bounds, [`substrate_wire::SESSION_NOT_PTY`] when the exec is not a pty session at all,
    /// [`substrate_wire::SESSION_PTY_ENDED`] when it is one whose child has finished, and
    /// [`substrate_wire::SESSION_RESIZE_FAILED`] when the kernel refuses the resize.
    pub fn resize_pty(&self, id: &str, window: PtyWindow) -> Result<(), DriverError> {
        if substrate_wire::validate_session_window(SessionMode::Pty, Some(&window)).is_err() {
            return Err(DriverError::refused(
                substrate_wire::SESSION_RESIZE_INVALID,
                "A resize names 1 to 1000 cells on each axis of a pty session.",
                "window",
            ));
        }
        let execution = self.execution(id)?;
        let terminal = execution
            .pipe
            .as_ref()
            .and_then(|pipe| pipe.terminal.as_ref())
            .ok_or_else(|| {
                DriverError::refused(
                    substrate_wire::SESSION_NOT_PTY,
                    "Exec is not a pty session.",
                    "session",
                )
            })?;
        // Its own code, because it is its own condition: this exec *is* a pty session, and what is
        // wrong is that nothing is left to observe the new window. `session.not-pty` next door means
        // the caller named the wrong kind of thing, which is a different mistake with a different
        // fix.
        if is_terminal(execution.observation.lock().resource.state) {
            return Err(DriverError::refused(
                substrate_wire::SESSION_PTY_ENDED,
                "The pty session has ended; its child already finished, so no process can observe a new window.",
                "session",
            ));
        }
        terminal.resize(window).map_err(|error| {
            DriverError::failed(
                substrate_wire::SESSION_RESIZE_FAILED,
                format!("pty resize: {error}"),
            )
        })
    }

    pub async fn read_pipe(
        &self,
        id: &str,
        timeout: Duration,
    ) -> Result<Option<PipeFrame>, DriverError> {
        if timeout.is_zero() {
            return Err(DriverError::refused(
                substrate_wire::SESSION_TIMEOUT_INVALID,
                "Raw-pipe read timeout must be nonzero.",
                "timeout",
            ));
        }
        let execution = self.execution(id)?;
        let pipe = execution.pipe.as_ref().ok_or_else(|| {
            DriverError::refused(
                substrate_wire::SESSION_NOT_PIPE,
                "Exec is not a raw-pipe session.",
                "session",
            )
        })?;
        let mut output = pipe.output.lock().await;
        let frame = tokio::time::timeout(timeout, output.recv())
            .await
            .map_err(|_| {
                DriverError::failed(
                    substrate_wire::SESSION_READ_TIMEOUT,
                    "Raw-pipe read deadline elapsed.",
                )
            })?;
        drop(output);
        if frame.is_none() {
            // The output senders close just before the child task records its cgroup-reconciled
            // terminal observation. Never let an attachment turn that narrow ordering window into
            // a premature EOF claim.
            wait_terminal(&execution, Duration::from_secs(5)).await?;
        }
        Ok(frame)
    }

    /// Returns once exec `id` is in a terminal state, or at once when it is not tracked: the
    /// moment the `linux` adapter takes as its run's end for standard input (design 32 § 2).
    pub(crate) async fn wait_ended(&self, id: &str) {
        let Ok(execution) = self.execution(id) else {
            return;
        };
        loop {
            let notified = execution.notify.notified();
            tokio::pin!(notified);
            notified.as_mut().enable();
            if is_terminal(execution.observation.lock().resource.state) {
                return;
            }
            notified.await;
        }
    }

    /// Whether exec `id`'s live output stopped at the stall deadline: what the `linux` adapter
    /// reports as `output_stalled` (design 32 § 3). `false` for an exec not tracked.
    pub(crate) fn output_stalled(&self, id: &str) -> bool {
        self.executions
            .lock()
            .get(id)
            .is_some_and(|execution| execution.pipe_backpressure.load(Ordering::Acquire))
    }

    /// The process creations exec `id`'s process bound refused so far, read from its cgroup's
    /// `pids.events` at this moment: what the `linux` adapter's `observe` reports for a running
    /// run (design 36 D13). `None` for an exec not tracked or without a cgroup, for a cgroup that
    /// is gone, and where the counter cannot be read; never an error.
    pub(crate) fn running_process_limit_hits(&self, id: &str) -> Option<u64> {
        let name = self.execution(id).ok()?.observation.lock().cgroup.clone()?;
        let root = self.config.cgroup_root.as_deref()?;
        Cgroup::existing(root, &name)
            .ok()?
            .process_limit_hits()
            .ok()
    }

    /// Whether exec `id` still holds the tree of the image it runs on: `false` for an exec not
    /// tracked, one started on no image, and one whose run released its tree.
    pub(crate) fn holds_image(&self, id: &str) -> bool {
        let tracked = self.executions.lock().get(id).cloned();
        tracked.is_some_and(|execution| execution.image.lock().is_some())
    }

    fn execution(&self, id: &str) -> Result<Arc<Execution>, DriverError> {
        self.executions
            .lock()
            .get(id)
            .cloned()
            .ok_or_else(DriverError::not_found)
    }

    pub fn observe(&self, id: &str) -> Result<ExecObservation, DriverError> {
        let tracked = self.executions.lock().get(id).cloned();
        let Some(execution) = tracked else {
            // Not "not found" while its tree is carried: the daemon records an `unknown` exec the
            // driver cannot find as physically absent, which releases its workspace.
            if self.unproven.lock().contains_key(id) {
                return Err(unproven_tree_error());
            }
            return Err(DriverError::not_found());
        };
        let mut observation = execution.observation.lock().clone();
        if !is_terminal(observation.resource.state)
            && observation.resource.usage.is_some()
            && let (Some(root), Some(name)) = (
                self.config.cgroup_root.as_deref(),
                observation.cgroup.as_deref(),
            )
        {
            let cgroup = Cgroup::existing(root, name)?;
            let mut usage = cgroup.resource_usage(false, execution.started_at)?;
            if let Some(scratch) = execution.scratch.as_ref() {
                usage.scratch = Some(scratch.usage()?);
            }
            observation.resource.usage = Some(substrate_wire::ExecUsage::Observed(usage));
        }
        Ok(observation)
    }

    pub fn acknowledge(&self, persisted: &ExecObservation) {
        if !is_terminal(persisted.resource.state) {
            return;
        }
        let mut executions = self.executions.lock();
        let exact_terminal_match = executions
            .get(&persisted.resource.id)
            .is_some_and(|execution| *execution.observation.lock() == *persisted);
        if exact_terminal_match {
            self.retire(&mut executions, &persisted.resource.id);
        }
    }

    pub fn discard_terminal(&self, id: &str) {
        let mut executions = self.executions.lock();
        if executions
            .get(id)
            .is_some_and(|execution| is_terminal(execution.observation.lock().resource.state))
        {
            self.retire(&mut executions, id);
        }
    }

    /// Stop tracking a terminal exec. A cgroup that was never proven empty is carried into
    /// `unproven` rather than forgotten with the observation.
    fn retire(&self, executions: &mut HashMap<String, Arc<Execution>>, id: &str) {
        let Some(execution) = executions.remove(id) else {
            return;
        };
        if !execution.cgroup_unproven.load(Ordering::Acquire) {
            return;
        }
        let cgroup = execution.observation.lock().cgroup.clone();
        if let Some(name) = cgroup {
            self.unproven.lock().insert(id.to_owned(), name);
        }
    }

    /// Kill each named exec cgroup again and return the ids whose cgroup is now proven empty and
    /// removed, or is already gone.
    ///
    /// The kill reaches exactly the exec's own cgroup subtree: `Cgroup::existing` admits only a
    /// `substrate-ex_` name beneath the configured root. A bounded number of short proof attempts
    /// per call keeps one maintenance round short; an entry not proven here is retried next round.
    async fn kill_unproven(&self, targets: Vec<(String, String)>) -> Vec<String> {
        let Some(root) = self.config.cgroup_root.as_deref() else {
            return Vec::new();
        };
        let mut proven = Vec::new();
        let mut pending = Vec::new();
        for (id, name) in targets {
            match Cgroup::existing(root, &name) {
                Ok(cgroup) => {
                    let _ = cgroup.kill_all();
                    pending.push((id, cgroup));
                }
                // `Cgroup::existing` answers NotFound for anything that is not a readable regular
                // `cgroup.procs`; only the kernel's own ENOENT proves the group is gone. Any other
                // answer keeps the entry, and its tracking slot, for the next round.
                Err(error) if error.class == crate::DriverErrorClass::NotFound => {
                    if std::fs::symlink_metadata(root.join(&name).join("cgroup.procs"))
                        .is_err_and(|error| error.kind() == std::io::ErrorKind::NotFound)
                    {
                        proven.push(id);
                    }
                }
                Err(_) => {}
            }
        }
        for _ in 0..UNPROVEN_PROOF_ATTEMPTS {
            if pending.is_empty() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
            pending.retain(|(id, cgroup)| {
                if cgroup.prove_empty_and_remove().is_ok() {
                    proven.push(id.clone());
                    false
                } else {
                    let _ = cgroup.kill_all();
                    true
                }
            });
        }
        proven
    }

    /// Forget every id whose tree `kill_unproven` proved gone, tracked or carried.
    fn forget_proven(&self, proven: &[String]) {
        if proven.is_empty() {
            return;
        }
        {
            let executions = self.executions.lock();
            for id in proven {
                if let Some(execution) = executions.get(id) {
                    execution.cgroup_unproven.store(false, Ordering::Release);
                }
            }
        }
        let mut unproven = self.unproven.lock();
        for id in proven {
            unproven.remove(id);
        }
    }

    pub fn completed(&self) -> Vec<ExecObservation> {
        self.executions
            .lock()
            .values()
            .filter_map(|execution| {
                let observation = execution.observation.lock();
                is_terminal(observation.resource.state).then(|| observation.clone())
            })
            .collect()
    }

    pub fn set_lease(&self, id: &str, lease: Option<substrate_wire::LeaseObservation>) {
        if let Some(execution) = self.executions.lock().get(id) {
            execution.observation.lock().resource.lease = lease;
        }
    }

    pub fn output(&self, id: &str, query: &ExecOutputQuery) -> Result<OutputSlice, DriverError> {
        if query.limit_bytes > self.config.output_limit_bytes {
            return Err(DriverError::exhausted(
                "exec.output-limit",
                "Requested output range exceeds the probed limit.",
                "limit",
            ));
        }
        let observation = self.observe(id)?;
        if observation.resource.unrecorded_output.is_some() {
            return Err(DriverError::refused(
                "exec.output-unrecorded",
                "Terminal content was intentionally not recorded; no replay is available.",
                "output",
            ));
        }
        let (source, truncated) = match query.stream {
            OutputStream::Stdout => (&observation.stdout, observation.stdout_truncated),
            OutputStream::Stderr => (&observation.stderr, observation.stderr_truncated),
        };
        let start = usize::try_from(query.offset)
            .unwrap_or(usize::MAX)
            .min(source.len());
        let limit = usize::try_from(query.limit_bytes).unwrap_or(usize::MAX);
        let end = start.saturating_add(limit).min(source.len());
        let next_offset = u64::try_from(end).expect("usize fits u64");
        Ok(OutputSlice {
            exec: id.to_owned(),
            stream: query.stream,
            offset: query.offset,
            returned_bytes: u64::try_from(end - start).expect("usize fits u64"),
            next_offset,
            eof: observation.output_complete && end == source.len(),
            truncated,
            content: Base64Content {
                encoding: Base64Encoding::Base64,
                data: base64::engine::general_purpose::STANDARD.encode(&source[start..end]),
            },
            observed_at: Utc::now(),
        })
    }

    pub async fn signal(
        &self,
        id: &str,
        input: &ExecSignalInput,
    ) -> Result<ExecObservation, DriverError> {
        let tracked = self.executions.lock().get(id).cloned();
        let Some(execution) = tracked else {
            // A tree the driver never proved gone is killed again on the way, which is what lease
            // cleanup's KILL reaches. The answer is `NotFound` only once that tree is proven gone;
            // until then it is the same failure `observe` gives, so workspace-lease cleanup keeps
            // the workspace and retries instead of ending it over a live process.
            let carried = self.unproven.lock().get(id).cloned();
            if let Some(name) = carried {
                let proven = self.kill_unproven(vec![(id.to_owned(), name)]).await;
                self.forget_proven(&proven);
                if !proven.iter().any(|gone| gone == id) {
                    return Err(unproven_tree_error());
                }
            }
            return Err(DriverError::not_found());
        };
        if is_terminal(execution.observation.lock().resource.state) {
            let unproven_cgroup = execution
                .cgroup_unproven
                .load(Ordering::Acquire)
                .then(|| execution.observation.lock().cgroup.clone())
                .flatten();
            if let Some(name) = unproven_cgroup {
                // The observation stays what it is: `unknown`, whether or not this kill proves
                // the tree gone.
                let proven = self.kill_unproven(vec![(id.to_owned(), name)]).await;
                self.forget_proven(&proven);
            }
            return Ok(execution.observation.lock().clone());
        }
        if let Some(pipe) = &execution.pipe {
            // A disconnected or backpressured attachment may no longer drain the bounded output
            // queue. Close its receiver before signalling so output pumps can finish draining the
            // kernel pipes and terminal reconciliation cannot deadlock behind a full queue.
            pipe.output.lock().await.close();
        }
        let cgroup_name = execution
            .observation
            .lock()
            .cgroup
            .clone()
            .ok_or_else(|| DriverError::failed("exec.cgroup-missing", "Exec has no cgroup"))?;
        let cgroup_root = self
            .config
            .cgroup_root
            .as_deref()
            .ok_or_else(sandbox_unavailable)?;
        // A run's cgroup is removed only once it is proved empty, a moment before its record turns
        // terminal. A signal in that moment has no process left to reach: it records no delivery
        // and answers with the observation the record turns to, like a signal after the end.
        if let Some(cgroup) = Cgroup::existing_or_removed(cgroup_root, &cgroup_name)? {
            match input.signal {
                Signal::Kill => {
                    if cgroup.reached(cgroup.kill_all())? {
                        execution
                            .cancellation_requested
                            .store(true, Ordering::Release);
                        *execution.delivered_signal.lock() = Some(Signal::Kill);
                    }
                }
                signal => {
                    let leader = execution.observation.lock().leader_pid;
                    if cgroup.reached(cgroup.signal_all(signal, leader))? {
                        *execution.delivered_signal.lock() = Some(signal);
                        let grace = Duration::from_millis(input.grace_ms);
                        if wait_terminal(&execution, grace).await.is_err()
                            && cgroup.reached(cgroup.kill_all())?
                        {
                            execution
                                .cancellation_requested
                                .store(true, Ordering::Release);
                            *execution.delivered_signal.lock() = Some(Signal::Kill);
                        }
                    }
                }
            }
        }
        wait_terminal(&execution, Duration::from_secs(5)).await?;
        let observation = execution.observation.lock().clone();
        Ok(observation)
    }

    /// Every rule ADR 0010 names, checked before dispatch, and every root pinned.
    ///
    /// Textual rules first, because they are the caller's mistake to hear about; then the
    /// filesystem question, answered by opening each root once without following a symlink at any
    /// component. The descriptor is what bubblewrap mounts, so nothing renamed at the declared
    /// path afterwards changes what is bound (design 26 § 3).
    fn admit_read_only_roots(
        roots: &[substrate_wire::ReadOnlyRoot],
        published: Option<&substrate_wire::ReadOnlyRootFacts>,
    ) -> Result<Vec<crate::read_only_roots::PinnedRoot>, DriverError> {
        crate::read_only_roots::admit(roots, published)
    }

    /// Validates both the wire shape and the live workspace objects ADR 0023 will mount.
    fn admit_workspace_access(
        access: &substrate_wire::WorkspaceAccess,
        published: Option<bool>,
    ) -> Result<(), DriverError> {
        substrate_wire::validate_workspace_access(access).map_err(|error| {
            DriverError::refused(
                substrate_wire::EXEC_WORKSPACE_ACCESS_INVALID,
                format!("The requested workspace access is invalid: {error}"),
                "workspace_access",
            )
        })?;
        if access.is_read_write() {
            return Ok(());
        }
        if published != Some(true) {
            return Err(DriverError::unserved(
                substrate_wire::EXEC_WORKSPACE_SCOPED_WRITE_UNSERVED,
                "The active host has not proved read-only and scoped workspace mounts.",
                "workspace_access",
            ));
        }
        Ok(())
    }

    /// Checks each writable subtree beneath the pinned workspace directory, one component at a
    /// time with `openat2` (beneath, no symlinks), so the answer is about the object that will be
    /// bound and never about whatever a swapped path leads to.
    fn admit_writable_subtrees(
        pinned: &OwnedFd,
        access: &substrate_wire::WorkspaceAccess,
    ) -> Result<(), DriverError> {
        let Some(subtrees) = access.writable_subtrees() else {
            return Ok(());
        };
        for subtree in subtrees {
            let refuse = |code: &'static str, what: &str| {
                DriverError::refused(
                    code,
                    format!("Writable workspace subtree {subtree} {what}."),
                    "workspace_access.writable_subtrees",
                )
            };
            let mut current: Option<OwnedFd> = None;
            for component in subtree.split('/') {
                let directory = current.as_ref().unwrap_or(pinned);
                let next =
                    crate::fs::open_component_beneath(directory, component).map_err(|error| {
                        match error.code {
                            "resource.not-found" => {
                                refuse(substrate_wire::EXEC_WORKSPACE_SUBTREE_ABSENT, "is absent")
                            }
                            "workspace.path-escape" => refuse(
                                substrate_wire::EXEC_WORKSPACE_SUBTREE_SYMLINK,
                                "crosses a symlink",
                            ),
                            _ => error,
                        }
                    })?;
                // SAFETY: `fstat` fills the zeroed struct for a live descriptor.
                let mut status: libc::stat = unsafe { std::mem::zeroed() };
                // SAFETY: as above; `next` is live and `status` is a valid out pointer.
                if unsafe { libc::fstat(next.as_raw_fd(), &raw mut status) } != 0 {
                    return Err(refuse(
                        substrate_wire::EXEC_WORKSPACE_SUBTREE_NOT_DIRECTORY,
                        "is not a directory",
                    ));
                }
                // `O_PATH | O_NOFOLLOW` opens a final symlink itself rather than refusing it.
                if status.st_mode & libc::S_IFMT == libc::S_IFLNK {
                    return Err(refuse(
                        substrate_wire::EXEC_WORKSPACE_SUBTREE_SYMLINK,
                        "crosses a symlink",
                    ));
                }
                if status.st_mode & libc::S_IFMT != libc::S_IFDIR {
                    return Err(refuse(
                        substrate_wire::EXEC_WORKSPACE_SUBTREE_NOT_DIRECTORY,
                        "is not a directory",
                    ));
                }
                current = Some(next);
            }
        }
        Ok(())
    }

    /// Pins every workspace mount to the directory object admission pinned: `root` is the
    /// workspace directory [`crate::fs::pin_workspace_directory`] opened, and each narrower
    /// subtree is opened from it.
    pub(crate) fn prepare_workspace_access(
        root: &OwnedFd,
        access: &substrate_wire::WorkspaceAccess,
    ) -> Result<PreparedWorkspaceAccess, DriverError> {
        let root = above_secret_slots(root).ok_or_else(|| {
            DriverError::failed(
                "exec.workspace-pin-failed",
                "The admitted workspace root could not be pinned above the secret-slot range.",
            )
        })?;
        let mut subtrees = Vec::new();
        if let Some(paths) = access.writable_subtrees() {
            for path in paths {
                // Start from a separate open description so walking one subtree never changes the
                // root used by another. `openat` is component-wise and refuses every symlink.
                // SAFETY: fcntl duplicates the live root descriptor.
                let duplicate = unsafe { libc::fcntl(root.as_raw_fd(), libc::F_DUPFD_CLOEXEC, 3) };
                if duplicate < 0 {
                    return Err(DriverError::failed(
                        "exec.workspace-pin-failed",
                        "The admitted workspace root could not be duplicated.",
                    ));
                }
                // SAFETY: fcntl returned a new descriptor owned by this scope.
                let mut current = unsafe { OwnedFd::from_raw_fd(duplicate) };
                for component in path.split('/') {
                    let component = CString::new(component).map_err(|_| {
                        DriverError::refused(
                            substrate_wire::EXEC_WORKSPACE_ACCESS_INVALID,
                            "A writable workspace subtree contains a NUL byte.",
                            "workspace_access.writable_subtrees",
                        )
                    })?;
                    // SAFETY: both the directory descriptor and C string are live for this call.
                    let next = unsafe {
                        libc::openat(
                            current.as_raw_fd(),
                            component.as_ptr(),
                            libc::O_PATH | libc::O_DIRECTORY | libc::O_CLOEXEC | libc::O_NOFOLLOW,
                        )
                    };
                    if next < 0 {
                        return Err(DriverError::refused(
                            substrate_wire::EXEC_WORKSPACE_SUBTREE_CHANGED,
                            format!(
                                "Writable workspace subtree {path} changed before it could be pinned."
                            ),
                            "workspace_access.writable_subtrees",
                        ));
                    }
                    // SAFETY: openat returned a new descriptor owned by this scope.
                    current = unsafe { OwnedFd::from_raw_fd(next) };
                }
                let pinned = above_secret_slots(&current).ok_or_else(|| {
                    DriverError::failed(
                        "exec.workspace-pin-failed",
                        "An admitted workspace subtree could not be pinned above the secret-slot range.",
                    )
                })?;
                subtrees.push((pinned, path.clone()));
            }
        }
        Ok(PreparedWorkspaceAccess {
            root,
            writable_root: access.is_read_write(),
            subtrees,
        })
    }

    /// Every rule ADR 0012 names about *which* slots a start may ask for, before anything is read.
    ///
    /// Order matters. Shape first, because it is the caller's mistake and does not depend on this
    /// host; then the capability, because a slot asked for where none can be delivered is
    /// `unserved` and never a weaker delivery; then whether the operator declared this name.
    pub(crate) fn admit_secret_slots(
        config: &HostConfig,
        published: Option<&Vec<String>>,
        requested: &[substrate_wire::SecretSlotRequest],
    ) -> Result<(), DriverError> {
        if requested.is_empty() {
            return Ok(());
        }
        substrate_wire::validate_secret_slots(requested).map_err(|error| {
            DriverError::refused(
                "exec.secret-slot-descriptor-invalid",
                format!("A named secret slot is not admissible: {error}"),
                "secret_slots",
            )
        })?;
        if published.is_none() {
            return Err(DriverError::unserved(
                "exec.secret-slots-unserved",
                "Sealed secret slots are not served by this host.",
                "secret_slots",
            ));
        }
        for slot in requested {
            if !config
                .secret_slots
                .iter()
                .any(|declaration| declaration.name == slot.slot)
            {
                return Err(DriverError::refused(
                    "exec.secret-slot-unknown",
                    format!("Secret slot {} is not declared on this host.", slot.slot),
                    "secret_slots",
                ));
            }
        }
        Ok(())
    }

    /// Which declared apertures this start selected, in the order it named them, and why it may
    /// not have them (ADR 0013; design 26 § 2). Empty for a start that names none.
    ///
    /// Shape, then capability, then declaration — the order `admit_secret_slots` uses, so a caller
    /// hears the same answer whichever layer sees the request first — then, for a list, whether
    /// every member can be reached by its own name. Nothing here reads a destination out of the
    /// request, because there is no destination in a request: a name is the only thing a caller
    /// may say, and configuration owns everything the name stands for.
    ///
    /// A name may select a local endpoint (ADR 0054), held to the same rules; a declared local
    /// endpoint whose mechanism was not proved is `exec.local-endpoints-unserved` before the
    /// apertures fact is read. The key is held to its shape first, and a key beside no selected
    /// local endpoint is refused once the names are known.
    #[allow(clippy::too_many_lines)] // Refusal precedence is clearer in one admission sequence.
    pub(crate) fn admit_egress_aperture(
        config: &HostConfig,
        published: Option<&Vec<substrate_wire::EgressApertureFact>>,
        sandbox: &substrate_wire::ConfinementRequest,
    ) -> Result<Vec<crate::egress::RunAperture>, DriverError> {
        const KEY_ADDRESS: &str = "sandbox.local_endpoint_key";
        if sandbox
            .local_endpoint_key
            .as_deref()
            .is_some_and(|key| !substrate_wire::valid_local_endpoint_key(key))
        {
            return Err(DriverError::refused(
                "request.schema-invalid",
                format!(
                    "A local endpoint key is 1 to {} bytes of [a-z0-9] then [a-z0-9-].",
                    substrate_wire::MAX_LOCAL_ENDPOINT_KEY_BYTES
                ),
                KEY_ADDRESS,
            ));
        }
        let local_refusal = |code: &str, address: &str| {
            let refusal = substrate_wire::exec_start_refusal(code)
                .unwrap_or(substrate_wire::LOCAL_ENDPOINT_REFUSALS[1]);
            match refusal.class {
                substrate_wire::ErrorClass::Unserved => {
                    DriverError::unserved(refusal.code, refusal.message, address)
                }
                _ => DriverError::refused(refusal.code, refusal.message, address),
            }
        };
        let without_endpoint = || {
            local_refusal(
                substrate_wire::EXEC_LOCAL_ENDPOINT_KEY_WITHOUT_ENDPOINT,
                KEY_ADDRESS,
            )
        };
        let listed = !sandbox.apertures.is_empty();
        // A list is held to the same per-name rules as one `aperture`, answered at the list's
        // address (design 26 § 2).
        let name_address = if listed {
            "sandbox.apertures"
        } else {
            "sandbox.network.aperture"
        };
        substrate_wire::validate_aperture_selection(sandbox).map_err(|error| match error {
            // Design 26 § 2: the list's own length and uniqueness rules.
            substrate_wire::WireValidationError::AperturesTooFew
            | substrate_wire::WireValidationError::AperturesTooMany
            | substrate_wire::WireValidationError::ApertureListedTwice => {
                let refusal = substrate_wire::exec_start_refusal_for(&error)
                    .unwrap_or(substrate_wire::APERTURE_LIST_REFUSALS[0]);
                DriverError::refused(refusal.code, refusal.message, "sandbox.apertures")
            }
            // A *name* that parses as a destination is a rejected escalation, not a typo, and
            // saying so is the difference between "you may not" and "no such thing".
            substrate_wire::WireValidationError::ApertureDestinationInRequest => {
                DriverError::refused(
                    "exec.aperture-destination-in-request",
                    "An egress aperture is selected by name; a destination may not appear in a request.",
                    name_address,
                )
            }
            // A ceiling is declared where reach is declared. Named apart from the destination
            // refusal so a rejected escalation reads as one and not as a typo (ADR 0014).
            substrate_wire::WireValidationError::ApertureCeilingInRequest => DriverError::refused(
                "exec.aperture-ceiling-in-request",
                "An egress aperture byte ceiling is declared by the operator; it may not appear in a request.",
                name_address,
            ),
            substrate_wire::WireValidationError::InvalidApertureName => DriverError::refused(
                "exec.aperture-name-invalid",
                "An egress aperture name must match [a-z][a-z0-9_]{0,63}.",
                name_address,
            ),
            _ if listed => DriverError::refused(
                "exec.aperture-mode-mismatch",
                "A sandbox with an aperture list asks for network \"aperture\" and names no single aperture beside it.",
                "sandbox.apertures",
            ),
            _ => DriverError::refused(
                "exec.aperture-mode-mismatch",
                "A sandbox asks for network \"aperture\" with a name, or \"none\" without one.",
                "sandbox.network",
            ),
        })?;
        let names: Vec<&str> = if listed {
            sandbox.apertures.iter().map(String::as_str).collect()
        } else {
            sandbox.aperture.as_deref().into_iter().collect()
        };
        if names.is_empty() {
            if sandbox.local_endpoint_key.is_some() {
                return Err(without_endpoint());
            }
            return Ok(Vec::new());
        }
        let is_published = |name: &str| {
            published.is_some_and(|published| published.iter().any(|fact| fact.name == name))
        };
        // ADR 0054 decision 9: a declared local endpoint the mechanism did not prove is absent
        // from the fact, so it is named here from the configuration, before the fact is read.
        if names.iter().any(|name| {
            config
                .local_endpoints
                .iter()
                .any(|endpoint| endpoint.name == *name)
                && !is_published(name)
        }) {
            return Err(local_refusal(
                substrate_wire::EXEC_LOCAL_ENDPOINTS_UNSERVED,
                name_address,
            ));
        }
        // Configured intent is not a fact. An unverified mechanism leaves the capability absent,
        // and every aperture request is then `unserved` rather than quietly getting no network.
        if published.is_none() {
            return Err(DriverError::unserved(
                "exec.egress-apertures-unserved",
                "Egress apertures are not served by this host.",
                "exec.network-aperture",
            ));
        }
        let declared = |name: &str| {
            if !is_published(name) {
                return None;
            }
            config
                .egress_apertures
                .iter()
                .find(|aperture| aperture.name == name)
                .map(|aperture| crate::egress::RunAperture::tcp(aperture.clone()))
                .or_else(|| {
                    config
                        .local_endpoints
                        .iter()
                        .find(|endpoint| endpoint.name == name)
                        .map(|endpoint| {
                            crate::egress::RunAperture::local(
                                endpoint.clone(),
                                sandbox.local_endpoint_key.clone(),
                            )
                        })
                })
        };
        let undeclared = |name: &str| {
            DriverError::unserved(
                // The name, because an operator debugging a harness needs to know which one was
                // asked for, and a name is deployment vocabulary rather than secret material.
                "exec.aperture-undeclared",
                format!("Egress aperture {name} is not declared on this host."),
                "exec.network-aperture",
            )
        };
        let selected = names
            .iter()
            .map(|name| declared(name).ok_or_else(|| undeclared(name)))
            .collect::<Result<Vec<_>, _>>()?;
        // A host the generated mapping would hold twice is reached by its first line only, so the
        // later aperture would be installed and unreachable by its name: refused before anything
        // exists. The published fact names destinations, not hosts, so this is the driver's.
        if sandbox.local_endpoint_key.is_some()
            && !selected.iter().any(crate::egress::RunAperture::is_local)
        {
            return Err(without_endpoint());
        }
        if crate::egress::a_host_is_mapped_twice(selected.iter()) {
            let refusal =
                substrate_wire::exec_start_refusal(substrate_wire::EXEC_APERTURE_HOST_LISTED_TWICE)
                    .unwrap_or(substrate_wire::APERTURE_LIST_REFUSALS[3]);
            return Err(DriverError::refused(
                refusal.code,
                refusal.message,
                "sandbox.apertures",
            ));
        }
        Ok(selected)
    }

    /// Claims the socket of every local endpoint in `apertures` for the run `id` (ADR 0054
    /// decision 6): the start's key, else the run id.
    ///
    /// # Errors
    ///
    /// `exec.local-endpoint-key-in-use` (class `conflict`) when another live run holds the socket
    /// on the same local endpoint. Every claim made before it is released on return.
    fn claim_local_endpoints(
        &self,
        id: &str,
        apertures: &[crate::egress::RunAperture],
    ) -> Result<Vec<crate::local_endpoint::Claim>, DriverError> {
        let mut claims = Vec::new();
        for aperture in apertures {
            let Some(socket) = aperture.local_socket(id) else {
                continue;
            };
            let Some(claim) = self.local_endpoint_claims.claim(&aperture.name, socket) else {
                let refusal = substrate_wire::exec_start_refusal(
                    substrate_wire::EXEC_LOCAL_ENDPOINT_KEY_IN_USE,
                )
                .unwrap_or(substrate_wire::LOCAL_ENDPOINT_REFUSALS[2]);
                return Err(DriverError {
                    class: crate::DriverErrorClass::Conflict,
                    code: refusal.code,
                    message: refusal.message.to_owned(),
                    address: Some("sandbox.local_endpoint_key".to_owned()),
                    retriable: false,
                });
            };
            claims.push(claim);
        }
        Ok(claims)
    }

    /// Every aperture this start runs with, in the order that gives each its listen address.
    ///
    /// `listed` is a start's list of names (design 26 § 2), admitted as a list by exactly the
    /// rules [`Self::admit_egress_aperture`] applies to `sandbox.apertures`, so a listed name is
    /// refused for the same reasons and with the same code. Without a list, the start's own
    /// `aperture` selects at most one, as it always has. A list that names nothing is refused
    /// here as well as by the wire, because selecting nothing for it would run a start that asked
    /// for network `aperture` with no network and no refusal (invariant 3).
    pub(crate) fn select_apertures(
        config: &HostConfig,
        published: Option<&Vec<substrate_wire::EgressApertureFact>>,
        sandbox: &substrate_wire::ConfinementRequest,
        listed: Option<&[String]>,
    ) -> Result<Vec<crate::egress::RunAperture>, DriverError> {
        let Some(listed) = listed else {
            return Self::admit_egress_aperture(config, published, sandbox);
        };
        if listed.is_empty() {
            let refusal =
                substrate_wire::exec_start_refusal(substrate_wire::EXEC_APERTURES_TOO_FEW)
                    .unwrap_or(substrate_wire::APERTURE_LIST_REFUSALS[0]);
            return Err(DriverError::refused(
                refusal.code,
                refusal.message,
                "sandbox.apertures",
            ));
        }
        let request = substrate_wire::ConfinementRequest {
            network: substrate_wire::NetworkMode::Aperture,
            aperture: None,
            apertures: listed.to_vec(),
            ..sandbox.clone()
        };
        Self::admit_egress_aperture(config, published, &request)
    }

    /// Admits a start and returns the pinned workspace directory and read-only roots it binds.
    #[allow(clippy::too_many_lines)] // Refusal precedence is clearer in one admission sequence.
    fn admit(
        &self,
        id: &str,
        workspace: &Path,
        git_roots: &[crate::GitRootBinding],
        input: &ExecStartInput,
    ) -> Result<Admitted, DriverError> {
        if !id.starts_with("ex_")
            || !id
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || byte == b'_')
        {
            return Err(DriverError::refused(
                "exec.identity-invalid",
                "Exec identity is invalid.",
                "exec",
            ));
        }
        // The applied record echoes `sandbox.requires`, so the driver checks it too: a caller that
        // reaches the driver without the daemon is never told a requirement held unchecked. In
        // the daemon's order: its shape, then the stale snapshot, then what the snapshot serves,
        // before every field-specific check, so both name the same refusal for one start.
        admit_requires_shape(&input.sandbox)?;
        if input.sandbox.capability_snapshot != self.capability.snapshot {
            return Err(DriverError::refused(
                "exec.capability-stale",
                "The admitted capability snapshot is stale.",
                "capability_snapshot",
            ));
        }
        admit_confinement_requires(&input.sandbox, &self.capability.facts)?;
        let read_only_roots = Self::admit_read_only_roots(
            &input.read_only_roots,
            self.capability.facts.exec_read_only_roots.as_ref(),
        )?;
        crate::read_only_files::admit(
            &input.read_only_files,
            &input.read_only_roots,
            self.capability.facts.exec_read_only_files.as_ref(),
        )?;
        Self::admit_workspace_access(
            &input.workspace_access,
            self.capability.facts.exec_workspace_scoped_write,
        )?;
        Self::admit_secret_slots(
            &self.config,
            self.capability.facts.secrets_slots.as_ref(),
            &input.secret_slots,
        )?;
        // Where `workspace.is_dir()` stood, which followed a link. The pinned directory is the one
        // bubblewrap binds, so an entry replaced after adopt is refused by name before any mount,
        // and the writable subtrees are checked beneath it, never by walking the path.
        let root = self
            .workspace_root
            .as_deref()
            .ok_or_else(DriverError::not_found)?;
        let pinned = crate::fs::pin_workspace_directory_beneath(root, workspace)?;
        Self::admit_writable_subtrees(&pinned, &input.workspace_access)?;
        if !input.sandbox.required || input.sandbox.profile != SandboxProfile::Workspace {
            return Err(DriverError::refused(
                "exec.sandbox-invalid",
                "Phase 2 requires the workspace sandbox.",
                "sandbox",
            ));
        }
        Self::admit_egress_aperture(
            &self.config,
            self.capability.facts.exec_egress_apertures.as_ref(),
            &input.sandbox,
        )?;
        // ADR 0038: every lexical rule, then the fact of each kind, in the daemon's order, so a
        // named root this host does not serve is refused by name even when a caller reaches the
        // driver without the daemon; it is never silently left unbound. Then each host root is
        // opened once, by descriptor, and checked on that descriptor: the object bound is the
        // object checked, and one gone, swapped for a symlink or not owned is refused by name.
        // A Git root is the workspace directory the daemon resolved, pinned beneath the same
        // workspace-root descriptor as this start's own, and only with a Git baseline beside it.
        admit_writable_roots(input, &self.capability.facts)?;
        crate::check_writable_git_roots(input)?;
        let writable_roots = crate::writable_roots::pin(
            &self.config.writable_roots,
            &input.writable_roots,
            Some(&crate::writable_roots::GitRoots {
                root,
                root_path: &self.config.workspace_root,
                baseline_root: &self.config.git_baseline_root(),
                own_root_name: workspace.file_name().and_then(std::ffi::OsStr::to_str),
                bindings: git_roots,
            }),
        )?;
        // Shape, then the fact: the daemon's order (design 26 § 1). Existence is asked in
        // `start_inner`, once the objects the mounts bind are pinned.
        crate::workdir::admit(input, self.capability.facts.exec_workdir)?;
        if self.capability.facts.exec_namespaces.is_none()
            || self.capability.facts.exec_cgroup_limits.is_none()
            || self.capability.facts.exec_cgroup_kill.is_none()
        {
            return Err(sandbox_unavailable());
        }
        if !input.measurements.is_empty() && self.capability.facts.exec_resource_usage.is_none() {
            return Err(DriverError::unserved(
                substrate_wire::EXEC_METRICS_UNSERVED,
                "The active host has not proved the requested execution resource counters.",
                "measurements",
            ));
        }
        if let Some(scratch) = input.scratch {
            let Some(fact) = self.capability.facts.exec_scratch_quota.as_ref() else {
                return Err(DriverError::unserved(
                    substrate_wire::EXEC_SCRATCH_QUOTA_UNSERVED,
                    "The active host has not proved hard per-exec scratch quotas.",
                    "scratch",
                ));
            };
            if !scratch.within_contract_bounds()
                || scratch.max_bytes % fact.allocation_unit_bytes != 0
                || scratch.max_bytes > fact.max_bytes
                || scratch.max_inodes > fact.max_inodes
            {
                return Err(DriverError::exhausted(
                    substrate_wire::EXEC_SCRATCH_QUOTA_LIMIT,
                    "The requested scratch quota exceeds or misaligns with the proved host limit.",
                    "scratch",
                ));
            }
        }
        self.admit_command_shape(input)?;
        self.recheck_backend()?;
        Ok((pinned, read_only_roots, writable_roots))
    }

    /// The start's checks of the command itself, in admission's order: argv bounds, the capsule
    /// entrypoint, the limits against the host's bounds and the closed environment. Both
    /// [`Self::admit`] and [`Self::render`] run them, so a render never returns an argv for a
    /// command a start refuses.
    fn admit_command_shape(&self, input: &ExecStartInput) -> Result<(), DriverError> {
        if input.argv.is_empty()
            || input.argv.len() > 256
            || input.argv.iter().any(|argument| {
                argument.is_empty() || argument.contains('\0') || argument.len() > 4096
            })
        {
            return Err(DriverError::refused(
                "exec.argv-invalid",
                "Exec argv is outside the closed bounds.",
                "argv",
            ));
        }
        if let Some(capsule) = &input.capsule {
            let expected = format!("{EXECUTION_CAPSULE_MOUNT}/{}", capsule.entrypoint);
            if input.argv.first() != Some(&expected) {
                return Err(DriverError::refused(
                    "capsule.entrypoint-mismatch",
                    "Exec argv does not start with the declared capsule entrypoint.",
                    "argv",
                ));
            }
        }
        if input.limits.timeout_ms == 0
            || input.limits.timeout_ms > 86_400_000
            || input.limits.output_bytes == 0
            || input.limits.output_bytes > self.config.output_limit_bytes
            || input.limits.processes == 0
            || input.limits.processes > 4096
            || input.limits.memory_bytes < 1_048_576
            || input.limits.memory_bytes > 1_099_511_627_776
            || input.limits.cpu_millis == 0
            || input.limits.cpu_millis > 86_400_000
        {
            return Err(DriverError::exhausted(
                "exec.limit-unserved",
                "Exec bounds exceed the probed host limits.",
                "limits",
            ));
        }
        validate_environment(input)
    }

    /// The program and argv `start` would hand bubblewrap for `input` in `workspace`, built by the
    /// same [`Self::command`] and spawning nothing (the confinement contract's `render`).
    ///
    /// Every check admission makes on the request alone runs here too, in admission's order:
    /// workspace access, the capability snapshot, the sandbox profile, the working directory, and
    /// [`Self::admit_command_shape`] (argv, limits, environment). The workspace, its writable
    /// subtrees (absent, not a directory, a symlink, or holding a registered submodule),
    /// read-only roots and read-only files are pinned and refused exactly as a start pins and
    /// refuses them, and
    /// the descriptors are closed when this returns, so a number in the argv names nothing
    /// afterwards. What a render does not ask is what only a start acquires: the host's
    /// confinement facts and backend identity. What a start acquires only to run — secret slots, a
    /// capsule, scratch, writable roots, an aperture's resolution — is not acquired for a render:
    /// a request naming any of it is refused `confinement.render-unserved` rather than rendered
    /// without it.
    pub(crate) fn render(
        &self,
        workspace: &Path,
        input: &ExecStartInput,
        lists: &ExecLists,
    ) -> Result<(PathBuf, Vec<String>), DriverError> {
        self.exec_lists_served(lists)?;
        listed_mounts_leave_the_helpers(lists, input)?;
        if !input.writable_roots.is_empty()
            || !input.secret_slots.is_empty()
            || input.capsule.is_some()
            || input.scratch.is_some()
            || input.sandbox.network != substrate_wire::NetworkMode::None
        {
            return Err(DriverError::unserved(
                crate::confinement::RENDER_UNSERVED,
                "A render does not acquire writable roots, secret slots, a capsule, scratch or an \
                 aperture, so a request naming one is not rendered.",
                "render",
            ));
        }
        let read_only_roots = Self::admit_read_only_roots(
            &input.read_only_roots,
            self.capability.facts.exec_read_only_roots.as_ref(),
        )?;
        crate::read_only_files::admit(
            &input.read_only_files,
            &input.read_only_roots,
            self.capability.facts.exec_read_only_files.as_ref(),
        )?;
        Self::admit_workspace_access(
            &input.workspace_access,
            self.capability.facts.exec_workspace_scoped_write,
        )?;
        if input.sandbox.capability_snapshot != self.capability.snapshot {
            return Err(DriverError::refused(
                "exec.capability-stale",
                "The admitted capability snapshot is stale.",
                "capability_snapshot",
            ));
        }
        if !input.sandbox.required || input.sandbox.profile != SandboxProfile::Workspace {
            return Err(DriverError::refused(
                "exec.sandbox-invalid",
                "Phase 2 requires the workspace sandbox.",
                "sandbox",
            ));
        }
        crate::workdir::admit(input, self.capability.facts.exec_workdir)?;
        self.admit_command_shape(input)?;
        let read_only_files = crate::read_only_files::pin(&input.read_only_files)?;
        let root = self
            .workspace_root
            .as_deref()
            .ok_or_else(DriverError::not_found)?;
        let pinned = crate::fs::pin_workspace_directory_beneath(root, workspace)?;
        // The start's own subtree admission and, as the `linux` adapter's start applies it (that
        // adapter is this function's only caller), the registered-submodule rule, so a render
        // names the refusal a start names (design 29 §§ 1-2).
        Self::admit_writable_subtrees(&pinned, &input.workspace_access)?;
        crate::submodules::refuse_registered_submodules(&pinned, &input.workspace_access)?;
        let access = Self::prepare_workspace_access(&pinned, &input.workspace_access)?;
        drop(pinned);
        // The start's own entry rules and the helper's place in the argv (design 35 D22): a
        // render of a listed profile shows the helper, or names the refusal a start names.
        let gate = self.gate_start(
            lists,
            input,
            &access,
            &read_only_roots,
            &read_only_files,
            &[],
        )?;
        let slots = crate::secrets::SecretSlotSet::acquire(&[], &[])?;
        let barrier = File::open("/dev/null").map_err(|error| {
            DriverError::failed("exec.render-failed", format!("render barrier: {error}"))
        })?;
        let (command, _seccomp) = self.command(
            input,
            barrier.as_raw_fd(),
            ChildChannel::Quiet,
            None,
            &slots,
            None,
            None,
            None,
            &access,
            &read_only_files,
            &read_only_roots,
            &[],
            gate.as_ref(),
            None,
        )?;
        let command = command.as_std();
        Ok((
            PathBuf::from(command.get_program()),
            command
                .get_args()
                .map(|part| part.to_string_lossy().into_owned())
                .collect(),
        ))
    }

    fn recheck_backend(&self) -> Result<(), DriverError> {
        let Some(probed) = self.backend_binding.as_ref() else {
            return Err(sandbox_unavailable());
        };
        if !crate::probe::backend_unchanged(&self.config, probed) {
            return Err(DriverError::refused(
                "exec.capability-stale",
                "The admitted confinement backend identity or configuration changed after probing.",
                "capability_snapshot",
            ));
        }
        Ok(())
    }

    // Nine, because nine separate things shape one argv and a struct of them would be a second
    // name for this function's parameter list.
    #[allow(clippy::too_many_arguments)]
    fn command(
        &self,
        input: &ExecStartInput,
        sync_fd: RawFd,
        channel: ChildChannel,
        capsule: Option<&PreparedCapsule>,
        slots: &crate::secrets::SecretSlotSet,
        resolution: Option<&crate::egress::GeneratedResolution>,
        info_fd: Option<RawFd>,
        scratch: Option<&PreparedScratch>,
        workspace_access: &PreparedWorkspaceAccess,
        read_only_files: &[crate::read_only_files::PinnedFile],
        read_only_roots: &[crate::read_only_roots::PinnedRoot],
        writable_roots: &[crate::writable_roots::PinnedWritableRoot],
        gate: Option<&GateStart>,
        image: Option<&crate::image::view::ImageView>,
    ) -> Result<(Command, File), DriverError> {
        self.command_with(
            input,
            sync_fd,
            channel,
            capsule,
            slots,
            resolution,
            info_fd,
            scratch,
            Some(workspace_access),
            read_only_files,
            read_only_roots,
            writable_roots,
            gate,
            image,
            None,
        )
    }

    /// [`Self::command`], where a run without a workspace (a workload, ADR 0056 decision 6)
    /// passes `None` and so binds nothing at `/workspace`.
    #[allow(clippy::too_many_arguments)]
    #[allow(clippy::too_many_lines)] // One argv, built in one place, in the order bwrap reads it.
    fn command_with(
        &self,
        input: &ExecStartInput,
        sync_fd: RawFd,
        channel: ChildChannel,
        capsule: Option<&PreparedCapsule>,
        slots: &crate::secrets::SecretSlotSet,
        resolution: Option<&crate::egress::GeneratedResolution>,
        info_fd: Option<RawFd>,
        scratch: Option<&PreparedScratch>,
        workspace_access: Option<&PreparedWorkspaceAccess>,
        read_only_files: &[crate::read_only_files::PinnedFile],
        read_only_roots: &[crate::read_only_roots::PinnedRoot],
        writable_roots: &[crate::writable_roots::PinnedWritableRoot],
        gate: Option<&GateStart>,
        image: Option<&crate::image::view::ImageView>,
        user: Option<substrate_wire::WorkloadUser>,
    ) -> Result<(Command, File), DriverError> {
        // Above the slot range, close-on-exec: a slot declared at the profile's original number
        // would otherwise become the program bubblewrap installs. `start` clears the flag in the
        // one child that must inherit it.
        let seccomp = File::from(bubblewrap_descriptor(
            OwnedFd::from(crate::seccomp::profile()?),
            "seccomp program",
        )?);
        let seccomp_fd = seccomp.as_raw_fd();
        let mut command = Command::new(&self.config.bubblewrap);
        let mut terminal = false;
        command.env_clear().kill_on_drop(true);
        match channel {
            ChildChannel::Quiet => {
                command
                    .stdin(Stdio::null())
                    .stdout(Stdio::piped())
                    .stderr(Stdio::piped());
            }
            ChildChannel::Pipes => {
                command
                    .stdin(Stdio::piped())
                    .stdout(Stdio::piped())
                    .stderr(Stdio::piped());
            }
            ChildChannel::Terminal(descriptors) => {
                // ADR 0055 decision 7: `setsid --ctty` below is a host program, which an image
                // view does not hold. `admit_image_shape` refused the pair first.
                if image.is_some() {
                    return Err(DriverError::unserved(
                        substrate_wire::SESSION_PTY_UNSERVED,
                        "A run on an image is given no controlling terminal.",
                        "mode",
                    ));
                }
                // Design 35 D29: on a start with a list the helper is the first program of the
                // view. `setsid --ctty` below would be a program before it, started by the
                // host's loader, so this argv is never built.
                if gate.is_some() {
                    return Err(listed_terminal_unserved());
                }
                let [input, output, diagnostics] = *descriptors;
                command
                    .stdin(Stdio::from(input))
                    .stdout(Stdio::from(output))
                    .stderr(Stdio::from(diagnostics));
                terminal = true;
            }
        }
        command.args(USER_NAMESPACE_ARGV);
        // A workload's user (ADR 0059 decision 5): the namespace maps that one uid and gid to the
        // daemon's own, one line of length 1 each, and the program runs as them.
        if let Some(user) = user {
            command.args([
                "--uid".to_owned(),
                user.uid.to_string(),
                "--gid".to_owned(),
                user.gid.to_string(),
            ]);
        }
        command.args([
            "--unshare-ipc",
            "--unshare-pid",
            "--unshare-net",
            "--unshare-uts",
            "--new-session",
            "--die-with-parent",
            "--clearenv",
        ]);
        // An image run's view holds the tree's top-level entries in place of the host's system
        // paths, and nothing of the host's `/usr`, `/bin`, `/lib`, `/lib64` or
        // `/etc/alternatives` (ADR 0055 decision 7). The fixed mounts below come after.
        if let Some(image) = image {
            command.args(image.args());
        } else {
            command.args(BASE_SYSTEM_BINDS);
        }
        command.args(["--proc", "/proc", "--dev", "/dev"]);
        // The operator's size, else the kernel default (ADR 0049 decision 2). `HostDriver::open`
        // refused a bubblewrap that does not take `--size`, so it is applied or nothing starts.
        if let Some(bytes) = self.config.tmp_bytes {
            command.arg("--size").arg(bytes.to_string());
        }
        command.args(["--tmpfs", "/tmp"]);
        command.arg("--seccomp").arg(seccomp_fd.to_string());
        if let Some(capsule) = capsule {
            command
                .arg("--ro-bind")
                .arg(capsule.directory.path())
                .arg(EXECUTION_CAPSULE_MOUNT);
        }
        // `--ro-bind-fd` and never `--bind-fd`: a declared root is readable and never writable, so
        // a process cannot alter the toolchain it was given any more than it can alter `/usr`, and
        // the workspace stays the only writable path. Through the descriptor admission opened and
        // never the path, which bubblewrap would resolve again, so a rename or symlink swap after
        // admission cannot redirect it (design 26 § 3). Before the workspace bind, so a root can
        // never shadow it — though `admit` has already refused that mount point by name.
        for root in read_only_roots {
            command.args(root.bind_args());
        }
        // `--bind-fd`, writable, and only for a directory the operator declared by name: the one
        // place outside the workspace a program may write (ADR 0038 kind 1). Through the
        // descriptor admission opened and checked, never the declared path, for the same reason
        // as the read-only roots above. Bubblewrap creates the mount point in the sandbox root;
        // `admit` has refused a mount that overlaps any other.
        for root in writable_roots {
            command.args(root.bind_args());
        }
        // One file each, through its pinned descriptor rather than its path, so a rename after
        // admission cannot redirect it. Bubblewrap creates the mount point and its parents in the
        // sandbox root, so nothing else from the host directory appears (ADR 0033).
        for file in read_only_files {
            command.args(file.bind_args());
        }
        // The whole of `/etc` a run ever gets, and only when it has an aperture: exactly the
        // declared name mapped to the forwarder, and — where the operator configured one — a
        // snapshot of a trust anchor. Read-only, generated, and gone with the run.
        if let Some(resolution) = resolution {
            for (source, mount) in resolution.binds() {
                command.arg("--ro-bind").arg(source).arg(mount);
            }
        }
        if let Some(scratch) = scratch {
            command
                .arg("--bind")
                .arg(&scratch.observation.path)
                .arg(substrate_wire::EXEC_SCRATCH_MOUNT);
        }
        // By descriptor only, the read-write default included: the workspace is never bound by
        // path, so a link swapped in after admission cannot choose what is mounted.
        if let Some(workspace_access) = workspace_access {
            command.args(workspace_access.bind_args());
        }
        // The helper's bytes, never its file: bubblewrap copies them from the sealed memory into
        // a read-only file of mode 0555 (design 35 D20). After every other mount, so no declared
        // mount can stand where the helper is started from; absent for a start without a list.
        if let Some(gate) = gate {
            command.args(crate::exec_gate::bind_args(gate.descriptor.as_raw_fd()));
        }
        // After every mount, so the requested directory is resolved inside the sandbox it names
        // (design 26 § 1). Absent is the workspace, as it always was.
        command
            .arg("--chdir")
            .arg(crate::workdir::chdir_target(input))
            .arg("--block-fd")
            .arg(sync_fd.to_string());
        if let Some(info_fd) = info_fd {
            command.arg("--info-fd").arg(info_fd.to_string());
        }
        // The mapping and nothing else: names and descriptors, sorted, ASCII. Absent when this
        // start named no slot, so a child can tell "no slots" from "an empty list".
        let slot_mapping = slots.environment();
        // Where the generated anchor is, because the conventional path is not a convention every
        // TLS stack follows. Absent when no anchor was generated: a child that cannot verify must
        // find out by failing to verify, never by being pointed at an empty file.
        let ca_bundle = resolution.is_some_and(crate::egress::GeneratedResolution::has_ca_bundle);
        // Design 35 D28: on a start with a list bubblewrap sets no variable of the run. Every
        // process bubblewrap starts before the helper applied the ruleset would have it, and a
        // loader acts on `LD_PRELOAD` and its like before the first instruction of its program.
        if gate.is_none() {
            for name in &input.env.allow {
                command.args(["--setenv", name.as_str(), baseline_value(*name)]);
            }
            for (name, value) in &input.env.set {
                command.args(["--setenv", name, value]);
            }
            if let Some(mapping) = &slot_mapping {
                command.args(["--setenv", substrate_wire::SECRET_SLOTS_ENV, mapping]);
            }
            if ca_bundle {
                command.args([
                    "--setenv",
                    "SSL_CERT_FILE",
                    substrate_wire::APERTURE_CA_BUNDLE_PATH,
                ]);
            }
        }
        command.arg("--");
        // Design 13: after bubblewrap's own `setsid`, and never instead of it. `--new-session`
        // stays on every exec; this takes the inherited slave as the controlling terminal from
        // inside the sandbox, which is what gives the child a foreground process group — and so a
        // `SIGWINCH` on a resize and a hangup when the master closes.
        if terminal {
            command.args(crate::pty::CONTROLLING_TERMINAL_ARGV);
        }
        if let Some(gate) = gate {
            // Design 35 D4, D28 and D29: the helper is the first program bubblewrap starts in
            // the view and the last before the run's own, and the first that is given the
            // run's variables, as operands. It starts with `PWD`
            // alone, which bubblewrap sets, and hands the operands to the program's `execve`
            // only, after the ruleset. So no `env` stage runs here: what the two stages below
            // do to `PWD` is in [`listed_environment`].
            command.arg(crate::exec_gate::GATE_MOUNT).args(
                gate.lists
                    .options_with(&listed_environment(&input.env, slot_mapping, ca_bundle)),
            );
        } else if image.is_some() {
            // ADR 0055 decision 7: `/usr/bin/env` is a host program the image view does not
            // hold, so the program starts with no stage before it and `PWD` is bubblewrap's.
            // `admit_image_shape` refused a start whose `env.set` names `PWD`.
        } else {
            // Bubblewrap injects PWD after `--clearenv`; remove that implementation detail
            // before exec, then restore it only when the closed request explicitly supplied PWD.
            command.args(["/usr/bin/env", "-u", "PWD", "--"]);
            if let Some(value) = input.env.set.get("PWD") {
                command.args(["/usr/bin/env", "--"]);
                command.arg(format!("PWD={value}"));
            }
        }
        command.args(&input.argv);
        Ok((command, seccomp))
    }

    fn prepare_capsule(
        &self,
        capsule: Option<&ExecutionCapsuleInput>,
    ) -> Result<Option<PreparedCapsule>, DriverError> {
        let Some(capsule) = capsule else {
            return Ok(None);
        };
        let validation = substrate_wire::validate_execution_capsule(capsule).map_err(|error| {
            DriverError::refused(
                "capsule.invalid",
                format!("Execution capsule validation failed: {error}"),
                "capsule",
            )
        })?;
        let directory = tempfile::Builder::new()
            .prefix("capsule-")
            .tempdir_in(&self.config.capsule_root)
            .map_err(|error| {
                DriverError::failed(
                    "capsule.materialization-failed",
                    format!("create private capsule: {error}"),
                )
            })?;
        for file in &capsule.files {
            let destination = directory.path().join(&file.path);
            if let Some(parent) = destination.parent() {
                std::fs::create_dir_all(parent).map_err(|error| {
                    DriverError::failed(
                        "capsule.materialization-failed",
                        format!("create capsule directory: {error}"),
                    )
                })?;
            }
            let bytes = file.content.decode().map_err(|error| {
                DriverError::refused(
                    "capsule.invalid",
                    format!("decode capsule file: {error}"),
                    "capsule.files.content",
                )
            })?;
            let mut output = OpenOptions::new()
                .write(true)
                .create_new(true)
                .mode(if file.executable { 0o500 } else { 0o400 })
                .open(&destination)
                .map_err(|error| {
                    DriverError::failed(
                        "capsule.materialization-failed",
                        format!("create capsule file: {error}"),
                    )
                })?;
            output.write_all(&bytes).map_err(|error| {
                DriverError::failed(
                    "capsule.materialization-failed",
                    format!("write capsule file: {error}"),
                )
            })?;
            output.sync_all().map_err(|error| {
                DriverError::failed(
                    "capsule.materialization-failed",
                    format!("sync capsule file: {error}"),
                )
            })?;
            std::fs::set_permissions(
                &destination,
                std::fs::Permissions::from_mode(if file.executable { 0o500 } else { 0o400 }),
            )
            .map_err(|error| {
                DriverError::failed(
                    "capsule.materialization-failed",
                    format!("set capsule file mode: {error}"),
                )
            })?;
        }
        Ok(Some(PreparedCapsule {
            directory,
            applied: AppliedExecutionCapsule {
                manifest_sha256: capsule.manifest_sha256.clone(),
                entrypoint: format!("{EXECUTION_CAPSULE_MOUNT}/{}", capsule.entrypoint),
                mount: EXECUTION_CAPSULE_MOUNT.to_owned(),
                file_count: validation.file_count,
                total_bytes: validation.total_bytes,
            },
        }))
    }

    fn prepare_scratch(
        &self,
        id: &str,
        limit: Option<substrate_wire::StorageLimit>,
    ) -> Result<Option<PreparedScratch>, DriverError> {
        let Some(limit) = limit else {
            return Ok(None);
        };
        let quotas = self.quotas.clone().ok_or_else(|| {
            DriverError::unserved(
                substrate_wire::EXEC_SCRATCH_QUOTA_UNSERVED,
                "The active host has not proved hard per-exec scratch quotas.",
                "scratch",
            )
        })?;
        let path = self.config.scratch_root().join(format!("scratch-{id}"));
        std::fs::create_dir(&path).map_err(|error| {
            DriverError::failed(
                "exec.scratch-create-failed",
                format!("scratch create: {error}"),
            )
        })?;
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o700)).map_err(
            |error| {
                let _ = std::fs::remove_dir(&path);
                DriverError::failed(
                    "exec.scratch-create-failed",
                    format!("scratch mode: {error}"),
                )
            },
        )?;
        if let Err(error) = quotas.apply(&path, limit) {
            let _ = std::fs::remove_dir(&path);
            return Err(error);
        }
        Ok(Some(PreparedScratch {
            observation: ScratchObservation {
                path,
                limit,
                quotas,
            },
            active: true,
        }))
    }
}

#[allow(clippy::too_many_arguments)]
#[allow(clippy::too_many_lines)] // Drain, wait and terminal observation stay in one audit unit.
async fn run_child(
    mut child: Child,
    cgroup: Cgroup,
    execution: Arc<Execution>,
    timeout: Duration,
    cpu_budget_micros: u64,
    output_limit: usize,
    retention: OutputRetention,
    pipe_sender: Option<mpsc::Sender<PipeFrame>>,
    frame_limit: usize,
    capsule: Option<PreparedCapsule>,
    apertures: Option<crate::egress::InstalledApertures>,
    resolution: Option<crate::egress::GeneratedResolution>,
    _permit: ActivePermit,
    terminal: Option<Arc<crate::pty::PtyMaster>>,
    output_bound: Arc<AtomicBool>,
    started_at: Instant,
    scratch: Option<PreparedScratch>,
    mark_truncation: bool,
) {
    let stdout = child.stdout.take();
    let stderr = child.stderr.take();
    // A terminal has one file. Stdout and stderr *are* the same descriptor on a pty, so the merged
    // stream is captured as `stdout` and the durable stderr is genuinely empty — reported, not
    // inferred (design 13).
    let (stdout_task, stderr_task) = if let Some(master) = terminal {
        let reached = Some(Arc::clone(&output_bound));
        let terminal_execution = pipe_sender.as_ref().map(|_| Arc::clone(&execution));
        let merged = tokio::spawn(async move {
            drain_capped(
                Some(crate::pty::PtyOutput(master)),
                output_limit,
                Retention::Head,
                pipe_sender,
                PipeStream::Stdout,
                frame_limit,
                terminal_execution,
                reached,
                false,
            )
            .await
        });
        let mut empty = RetentionBuffer::new(Retention::Head, output_limit);
        empty.finish();
        let empty = empty.kept();
        (
            merged,
            tokio::spawn(async move { (Vec::new(), false, empty) }),
        )
    } else {
        let unrecorded = execution
            .observation
            .lock()
            .resource
            .unrecorded_output
            .is_some();
        let stdout_bound = if unrecorded {
            Arc::clone(&output_bound)
        } else {
            Arc::new(AtomicBool::new(false))
        };
        let stderr_bound = Arc::clone(&stdout_bound);
        let stdout_sender = pipe_sender.clone();
        let stdout_execution = stdout_sender.as_ref().map(|_| Arc::clone(&execution));
        let stderr_execution = pipe_sender.as_ref().map(|_| Arc::clone(&execution));
        (
            tokio::spawn(async move {
                drain_capped(
                    stdout,
                    output_limit,
                    retention.stdout,
                    stdout_sender,
                    PipeStream::Stdout,
                    frame_limit,
                    stdout_execution,
                    Some(Arc::clone(&stdout_bound)),
                    mark_truncation,
                )
                .await
            }),
            tokio::spawn(async move {
                drain_capped(
                    stderr,
                    output_limit,
                    retention.stderr,
                    pipe_sender,
                    PipeStream::Stderr,
                    frame_limit,
                    stderr_execution,
                    Some(stderr_bound),
                    mark_truncation,
                )
                .await
            }),
        )
    };
    let (
        status,
        timed_out,
        cpu_exhausted,
        cpu_measurement_failed,
        aperture_exhausted,
        output_exhausted,
    ) = wait_for_child(
        &mut child,
        &cgroup,
        &execution,
        timeout,
        cpu_budget_micros,
        apertures.as_ref(),
        &output_bound,
    )
    .await;
    // The leader was reaped: its wall time stops here, before the drains (design 36 D32).
    let leader_exited_at = Instant::now();
    // A drain that did not finish read nothing to its end: its total is unknown.
    let lost = |retention| {
        let mut lost = RetentionBuffer::new(retention, 0);
        lost.fail();
        (Vec::new(), true, lost.kept())
    };
    let (stdout, stdout_truncated, stdout_kept) =
        stdout_task.await.unwrap_or_else(|_| lost(retention.stdout));
    let (stderr, stderr_truncated, stderr_kept) =
        stderr_task.await.unwrap_or_else(|_| lost(retention.stderr));
    let measured = execution.observation.lock().resource.usage.is_some();
    let terminal_usage = measured.then(|| {
        let mut usage = cgroup.resource_usage(true, started_at)?;
        if let Some(scratch) = scratch.as_ref() {
            usage.scratch = Some(scratch.observation.usage()?);
        }
        Ok::<_, DriverError>(usage)
    });
    let metrics_failed = terminal_usage.as_ref().is_some_and(Result::is_err);
    // The kernel's counters of every exec, measured or not, read here because `reconcile_cgroup`
    // below removes the directory they live in (design 36 D9). An unreadable counter is absent in
    // the record and is not raised into `exec.metrics-unavailable`: a run that requested no
    // counters was promised none, and the measured path above still reports its own.
    let mut end_of_run = cgroup.end_of_run(terminal_usage.as_ref());
    // The driver's own clock for every exec, measured or not: a measured exec's wire wall time
    // runs to its terminal sample and does not move (design 36 D32, D33).
    end_of_run.usage.wall_time_us = Some(wall_time_us(started_at, leader_exited_at));
    // Read after both drains ended, so no stall is flagged later.
    end_of_run.output_stall_after_exit = execution.backpressure_after_exit.load(Ordering::Acquire);
    // Quiesce the whole run tree after the terminal counter sample. The shared mappings remain
    // owned by `apertures`, so killing and reaping the relays cannot invalidate them and no relay
    // can increment a counter after the observation is built.
    let cgroup_reconciled = reconcile_cgroup(&cgroup).await;
    if cgroup_reconciled {
        // No process of the run is left to read the tree: the store may delete it once the
        // terminal observation is published (ADR 0055 decision 6).
        drop(execution.image.lock().take());
    } else {
        // Recorded before the observation is published, so no acknowledgement can forget the
        // tree before it is known to need another kill.
        execution.cgroup_unproven.store(true, Ordering::Release);
    }
    let scratch_reconciled = scratch.is_none_or(PreparedScratch::close);
    let aperture_exhausted = ceiling_reached(aperture_exhausted, apertures.as_ref());
    // Asked once more after the wait, for exactly the reason `ceiling_reached` is: the drain raises
    // this flag from its own task, and a child that crosses the bound on its **last** write and
    // then exits loses the `select!` to `child.wait()`, leaving the supervision tick no chance to
    // read it. The flag outlives that race — it is a shared page this process owns — so without
    // this re-read the run is reported byte for byte like one that finished on its own: `exited`,
    // code 0, no refusal, with the transcript silently stopped at exactly the declared bound. That
    // is the silent degradation invariant 3 forbids, and it is what
    // `vectors/driver/pty-session-output-bound-ends-the-session.json` says must not happen.
    let output_exhausted = output_exhausted || output_bound.load(Ordering::Acquire);
    let applied_apertures = apertures.as_ref().map(applied_network);
    drop(apertures);
    let forced_cancellation = timed_out
        || cpu_exhausted
        || aperture_exhausted
        || output_exhausted
        || execution.cancellation_requested.load(Ordering::Acquire);
    let capsule_reconciled = capsule.is_none_or(|capsule| capsule.directory.close().is_ok());
    let resolution_reconciled = resolution.is_none_or(crate::egress::GeneratedResolution::close);
    let mut observation = execution.observation.lock();
    observation.stdout = stdout;
    observation.stderr = stderr;
    observation.stdout_truncated = stdout_truncated;
    observation.stderr_truncated = stderr_truncated;
    observation.stdout_kept = Some(stdout_kept);
    observation.stderr_kept = Some(stderr_kept);
    observation.output_complete = true;
    observation.end_of_run = Some(end_of_run);
    observation.resource.observed_at = Utc::now();
    if let Some(usage) = terminal_usage {
        observation.resource.usage = Some(match usage {
            Ok(usage) => substrate_wire::ExecUsage::Observed(usage),
            Err(_) => substrate_wire::ExecUsage::Unavailable {
                observed_at: Utc::now(),
                code: "exec.metrics-unavailable".to_owned(),
                message: "Requested execution resource counters became unavailable.".to_owned(),
            },
        });
    }
    record_aperture(&mut observation, applied_apertures, aperture_exhausted);
    // Kept beside the record: a stall after the exit replaces the refusal below, and the
    // ceiling is still the limit that ended the run (design 36 D4, D5).
    if let Some(end_of_run) = observation.end_of_run.as_mut() {
        end_of_run.egress_ceiling_reached = aperture_exhausted;
    }
    record_pipe_backpressure(&mut observation, &execution);
    record_terminal_output_bound(&mut observation, output_exhausted);
    // Read for every exec, because the client's measurement set decides what is *published*,
    // never whether the execution's own ending is named (review finding 8). An unreadable
    // counter names no memory limit.
    let memory_exhausted = end_of_run.memory_oom_kills.is_some_and(|kills| kills > 0);
    record_resource_bound(
        &mut observation,
        timed_out,
        cpu_exhausted,
        memory_exhausted,
        metrics_failed || cpu_measurement_failed,
    );
    match status {
        _ if !cgroup_reconciled
            || !capsule_reconciled
            || !resolution_reconciled
            || !scratch_reconciled
            || cpu_measurement_failed
            || metrics_failed =>
        {
            observation.resource.state = ExecState::Unknown;
            observation.resource.exit = None;
        }
        Ok(status) => {
            let delivered = *execution.delivered_signal.lock();
            let signal = status.signal().and_then(signal_from_number).or_else(|| {
                delivered.filter(|delivered| status.code() == Some(128 + delivered.number()))
            });
            observation.resource.exit = Some(ExecExit {
                code: signal
                    .is_none()
                    .then(|| status.code().and_then(|code| u8::try_from(code).ok()))
                    .flatten(),
                signal,
            });
            observation.resource.state =
                if forced_cancellation || signal.is_some_and(|signal| Some(signal) == delivered) {
                    ExecState::Cancelled
                } else {
                    ExecState::Exited
                };
        }
        Err(_) => {
            observation.resource.state = ExecState::Unknown;
            observation.resource.exit = None;
        }
    }
    record_workdir_missing(&mut observation);
    drop(observation);
    execution.notify.notify_waiters();
}

/// The backstop for a working directory that `check_present` found and that was gone, or replaced
/// by a non-directory, when bubblewrap reached `--chdir` after the barrier (design 26 § 1).
///
/// Named only for exactly bubblewrap's diagnostic, alone on the one stream that carries it, after
/// an exit of 1 that nothing else ended: the program did not start. The stream is standard error
/// for pipes and the merged terminal stream for a pty; a run whose output is unrecorded keeps no
/// bytes to recognise, and its exit stays the bare exit.
fn record_workdir_missing(observation: &mut ExecObservation) {
    if observation.resource.refusal.is_some()
        || observation.resource.state != ExecState::Exited
        || observation
            .resource
            .exit
            .as_ref()
            .is_none_or(|exit| exit.code != Some(1))
    {
        return;
    }
    let Some(workdir) = observation
        .resource
        .applied
        .as_ref()
        .and_then(|applied| applied.workdir.as_deref())
    else {
        return;
    };
    let diagnostic = match (observation.stdout.is_empty(), observation.stderr.is_empty()) {
        (true, false) => &observation.stderr,
        (false, true) => &observation.stdout,
        _ => return,
    };
    if !crate::workdir::is_chdir_failure(diagnostic, workdir) {
        return;
    }
    let refusal = substrate_wire::WORKDIR_REFUSALS[2];
    observation.resource.refusal = Some(substrate_wire::ExecRefusal {
        class: refusal.class,
        code: refusal.code.to_owned(),
        message: refusal.message.to_owned(),
    });
}

#[allow(clippy::fn_params_excessive_bools)] // These are independent kernel termination facts.
fn record_resource_bound(
    observation: &mut ExecObservation,
    timed_out: bool,
    cpu_exhausted: bool,
    memory_exhausted: bool,
    metrics_failed: bool,
) {
    if observation.resource.refusal.is_some() {
        return;
    }
    let (class, code, message) = if metrics_failed {
        (
            substrate_wire::ErrorClass::Failed,
            "exec.metrics-unavailable",
            "Requested execution resource counters became unavailable.",
        )
    } else if memory_exhausted {
        (
            substrate_wire::ErrorClass::Exhausted,
            "exec.memory-limit",
            "The declared memory ceiling ended the execution.",
        )
    } else if cpu_exhausted {
        (
            substrate_wire::ErrorClass::Exhausted,
            "exec.cpu-limit",
            "The declared cumulative CPU-time budget ended the execution.",
        )
    } else if timed_out {
        (
            substrate_wire::ErrorClass::Exhausted,
            "exec.timeout",
            "The declared wall-time deadline ended the execution.",
        )
    } else {
        return;
    };
    observation.resource.refusal = Some(substrate_wire::ExecRefusal {
        class,
        code: code.to_owned(),
        message: message.to_owned(),
    });
}

fn record_pipe_backpressure(observation: &mut ExecObservation, execution: &Execution) {
    if execution.pipe_backpressure.load(Ordering::Acquire) {
        observation.resource.refusal = Some(substrate_wire::ExecRefusal {
            class: substrate_wire::ErrorClass::Exhausted,
            code: substrate_wire::SESSION_OUTPUT_BACKPRESSURE.to_owned(),
            message: "The raw-pipe live output queue was not drained within its declared bound."
                .to_owned(),
        });
    }
}

/// Whether this run reached its declared aperture ceiling — asked once more after the wait.
///
/// The supervision tick is not the only way to find out, and it must not be the only place that
/// looks. The relay stops the bytes and closes both halves of the connection
/// (`crate::egress::relay_body`); a child that notices the EOF and exits before the next 1 ms tick
/// wins the `child.wait()` arm of the `select!` below, so `wait_for_child` returns with the flag
/// still clear. The counters outlive that race — they are a shared page this process owns and the
/// forwarder is still alive here — so the run would otherwise be reported byte for byte like one
/// that finished on its own: `exited`, code 0, no refusal, with `bytes` summing to exactly the
/// declared ceiling. That is the silent degradation invariant 3 forbids, and the field ADR 0014
/// added exists precisely so it cannot happen. With several apertures, any one of them past its
/// own ceiling is the run's.
fn ceiling_reached(
    observed_on_a_tick: bool,
    apertures: Option<&crate::egress::InstalledApertures>,
) -> bool {
    observed_on_a_tick || apertures.is_some_and(crate::egress::InstalledApertures::ceiling_exceeded)
}

/// The applied network record for the apertures a run was given.
fn applied_network(installed: &crate::egress::InstalledApertures) -> AppliedNetwork {
    applied_network_of(
        installed
            .apertures()
            .iter()
            .map(crate::egress::InstalledAperture::applied)
            .collect(),
    )
}

/// The record's form for `applied`, in list order (design 26 § 2).
///
/// One aperture is the single object a `0.20.0` run records, byte for byte, so it states no listen
/// address. Several only come from a start that named `apertures`, which always names at least two,
/// and are the array form, every element with the address it listened on.
fn applied_network_of(mut applied: Vec<substrate_wire::AppliedAperture>) -> AppliedNetwork {
    match applied.len() {
        0 => AppliedNetwork::None,
        1 => {
            let mut only = applied.remove(0);
            // A local endpoint's single form states its listen address (ADR 0054 decision 8);
            // a TCP aperture's stays the `0.20.0` record.
            if only.mechanism != substrate_wire::ApertureMechanism::LocalEndpointForwarder {
                only.listen = None;
            }
            AppliedNetwork::Aperture(only)
        }
        _ => AppliedNetwork::Apertures(applied),
    }
}

/// What the apertures did, and the bound one hit, on the run's own observation.
///
/// The bytes that crossed, counted where they crossed. An aperture with no traffic still reports
/// itself: "installed and unused" and "never installed" are different observations. The refusal is
/// the one bound that names itself — `state` is `Cancelled` for a ceiling exactly as it is for a
/// timeout and a CPU budget, and what this adds is *which* bound, so an operator does not have to
/// tell a ceiling from a client cancel by reading the byte counts (ADR 0014).
fn record_aperture(
    observation: &mut ExecObservation,
    applied: Option<AppliedNetwork>,
    exhausted: bool,
) {
    if let Some(applied) = applied
        && let Some(confinement) = observation.resource.applied.as_mut()
    {
        confinement.network = applied;
    }
    if exhausted {
        observation.resource.refusal = Some(substrate_wire::ExecRefusal {
            class: substrate_wire::ErrorClass::Exhausted,
            code: "exec.aperture-byte-limit".to_owned(),
            message: "The declared egress aperture byte ceiling was reached.".to_owned(),
        });
    }
}

/// The bound a terminal session ends at, named on the run's own observation (ADR 0014's field).
///
/// `state` is already `Cancelled` here, exactly as for a timeout; what this adds is *which* bound.
/// The `exit` frame the attachment receives carries `state` and `exit` and no refusal — design 05
/// gave it no field for one — so this is read from the durable exec the client fetches afterwards
/// (`GET /v1/execs/{exec_id}`), which is the only place an output ceiling can be told from a client
/// cancel without counting bytes. An aperture ceiling keeps its own name where both could apply: it
/// is the bound that stopped the bytes first.
fn record_terminal_output_bound(observation: &mut ExecObservation, exhausted: bool) {
    if exhausted && observation.resource.refusal.is_none() {
        observation.resource.refusal = Some(substrate_wire::ExecRefusal {
            class: substrate_wire::ErrorClass::Exhausted,
            code: substrate_wire::SESSION_OUTPUT_LIMIT.to_owned(),
            message: "The declared output bound ended the terminal session.".to_owned(),
        });
    }
}

async fn wait_for_child(
    child: &mut Child,
    cgroup: &Cgroup,
    execution: &Execution,
    timeout: Duration,
    cpu_budget_micros: u64,
    apertures: Option<&crate::egress::InstalledApertures>,
    output_bound: &AtomicBool,
) -> (io::Result<ExitStatus>, bool, bool, bool, bool, bool) {
    let mut timed_out = false;
    let mut cpu_exhausted = false;
    let mut cpu_measurement_failed = false;
    let mut aperture_exhausted = false;
    let mut output_exhausted = false;
    // From here until the reap or a bound's kill, a stall asks whether the child exited on its
    // own (design 36 D5).
    *execution.unreaped_child.lock() = child.id().and_then(|pid| i32::try_from(pid).ok());
    let timeout_sleep = tokio::time::sleep(timeout);
    tokio::pin!(timeout_sleep);
    let mut cpu_poll = tokio::time::interval(Duration::from_millis(1));
    cpu_poll.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    let status = loop {
        tokio::select! {
            // In this order: a child that exited is never recorded ended by a bound that became
            // due beside its exit (design 36 D7).
            biased;
            result = reap(child, execution) => break result,
            () = &mut timeout_sleep => {
                // D4's order: a run past both its CPU budget and its deadline is CPU-exhausted.
                if cgroup
                    .cpu_usage_micros()
                    .is_ok_and(|usage| usage >= cpu_budget_micros)
                {
                    cpu_exhausted = true;
                } else {
                    timed_out = true;
                }
                end_by_bound(cgroup, execution);
                close_live_output(execution).await;
                break reap(child, execution).await;
            }
            _ = cpu_poll.tick() => {
                if execution.pipe_backpressure.load(Ordering::Acquire) {
                    end_by_bound(cgroup, execution);
                    close_live_output(execution).await;
                    break reap(child, execution).await;
                }
                // The ceiling before the CPU budget, on the same tick: a run that spends its
                // budget waiting on an aperture it has already exhausted hit the ceiling, and the
                // refusal has to say so (ADR 0014).
                if apertures.is_some_and(crate::egress::InstalledApertures::ceiling_exceeded) {
                    aperture_exhausted = true;
                    end_by_bound(cgroup, execution);
                    close_live_output(execution).await;
                    break reap(child, execution).await;
                }
                // Reaching the output bound *ends* a pty session; it does not truncate it. Design
                // 05 gave the pty no `truncated` frame to deliver the statement on, and a terminal
                // stream has no per-stream offset for a client to rejoin at, so a transcript that
                // silently stopped would be unrecoverable. The client declared this bound.
                if output_bound.load(Ordering::Acquire) {
                    output_exhausted = true;
                    end_by_bound(cgroup, execution);
                    close_live_output(execution).await;
                    break reap(child, execution).await;
                }
                match cgroup.cpu_usage_micros() {
                    Ok(usage) if usage >= cpu_budget_micros => {
                        cpu_exhausted = true;
                        end_by_bound(cgroup, execution);
                        close_live_output(execution).await;
                        break reap(child, execution).await;
                    }
                    Ok(_) => {}
                    Err(_) => {
                        cpu_measurement_failed = true;
                        end_by_bound(cgroup, execution);
                        close_live_output(execution).await;
                        break reap(child, execution).await;
                    }
                }
            }
        }
    };
    (
        status,
        timed_out,
        cpu_exhausted,
        cpu_measurement_failed,
        aperture_exhausted,
        output_exhausted,
    )
}

async fn close_live_output(execution: &Execution) {
    if let Some(pipe) = &execution.pipe {
        pipe.output.lock().await.close();
    }
}

struct ActivePermit {
    active: Arc<AtomicUsize>,
}

struct TrackingReservation {
    executions: Arc<Mutex<HashMap<String, Arc<Execution>>>>,
    reservations: Arc<Mutex<HashSet<String>>>,
    unproven: Arc<Mutex<HashMap<String, String>>>,
    id: String,
    installed: bool,
    /// The exec's own cgroup, once created: if the reservation ends uninstalled while that group
    /// is still there, a containment could not prove it empty, and the group moves into the
    /// unproven retry under the slot this reservation held.
    carried: Option<(PathBuf, String)>,
}

impl TrackingReservation {
    fn acquire(
        executions: Arc<Mutex<HashMap<String, Arc<Execution>>>>,
        reservations: Arc<Mutex<HashSet<String>>>,
        unproven: &Arc<Mutex<HashMap<String, String>>>,
        id: &str,
        maximum: usize,
    ) -> Result<Self, DriverError> {
        let executions_guard = executions.lock();
        let mut reservations_guard = reservations.lock();
        let unproven_guard = unproven.lock();
        if executions_guard
            .len()
            .saturating_add(reservations_guard.len())
            .saturating_add(unproven_guard.len())
            >= maximum
        {
            return Err(DriverError::exhausted(
                "exec.tracking-capacity",
                "The bounded exec observation capacity is exhausted.",
                "exec",
            ));
        }
        if executions_guard.contains_key(id)
            || unproven_guard.contains_key(id)
            || !reservations_guard.insert(id.to_owned())
        {
            return Err(DriverError {
                class: crate::DriverErrorClass::Conflict,
                code: "exec.already-exists",
                message: "Exec identity already exists.".to_owned(),
                address: Some("exec".to_owned()),
                retriable: false,
            });
        }
        drop(unproven_guard);
        drop(reservations_guard);
        drop(executions_guard);
        Ok(Self {
            executions,
            reservations,
            unproven: Arc::clone(unproven),
            id: id.to_owned(),
            installed: false,
            carried: None,
        })
    }

    fn carry(&mut self, root: &Path, name: String) {
        self.carried = Some((root.to_path_buf(), name));
    }

    fn install(mut self, execution: Arc<Execution>) {
        self.executions.lock().insert(self.id.clone(), execution);
        self.reservations.lock().remove(&self.id);
        self.installed = true;
    }
}

impl Drop for TrackingReservation {
    fn drop(&mut self) {
        if self.installed {
            return;
        }
        // A contained-absent dispatch removed its group, so only ENOENT on `cgroup.procs` lets
        // the reservation end without carrying it. The entry is in the map before the slot is
        // released, so the bound on tracked execs also bounds the map.
        if let Some((root, name)) = self.carried.take()
            && !std::fs::symlink_metadata(root.join(&name).join("cgroup.procs"))
                .is_err_and(|error| error.kind() == std::io::ErrorKind::NotFound)
        {
            self.unproven.lock().insert(self.id.clone(), name);
        }
        self.reservations.lock().remove(&self.id);
    }
}

impl ActivePermit {
    fn acquire(active: Arc<AtomicUsize>, maximum: usize) -> Result<Self, DriverError> {
        active
            .fetch_update(Ordering::AcqRel, Ordering::Acquire, |current| {
                (current < maximum).then_some(current + 1)
            })
            .map_err(|_| {
                DriverError::exhausted(
                    "exec.concurrency-limit",
                    "The bounded exec concurrency limit is exhausted.",
                    "exec",
                )
            })?;
        Ok(Self { active })
    }
}

impl Drop for ActivePermit {
    fn drop(&mut self) {
        self.active.fetch_sub(1, Ordering::AcqRel);
    }
}

async fn reconcile_cgroup(cgroup: &Cgroup) -> bool {
    for attempt in 0..10 {
        if cgroup.prove_empty_and_remove().is_ok() {
            return true;
        }
        let _ = cgroup.kill_all();
        if attempt < 9 {
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
    }
    false
}

async fn contain_spawned(
    child: Child,
    cgroup: Cgroup,
    error: DriverError,
) -> DispatchOutcome<ExecObservation> {
    contain_spawned_with_reconciliation(child, cgroup, error, |cgroup| async move {
        reconcile_cgroup(&cgroup).await
    })
    .await
}

async fn contain_spawned_with_reconciliation<F, Fut>(
    mut child: Child,
    cgroup: Cgroup,
    error: DriverError,
    reconcile: F,
) -> DispatchOutcome<ExecObservation>
where
    F: FnOnce(Cgroup) -> Fut,
    Fut: std::future::Future<Output = bool>,
{
    let _ = cgroup.kill_all();
    let _ = child.kill().await;
    let reaped = child.wait().await.is_ok();
    let absent = reconcile(cgroup).await;
    if reaped && absent {
        DispatchOutcome::ContainedAbsent(error)
    } else {
        DispatchOutcome::OutcomeUnknown(error)
    }
}

/// Three clones of the slave, one for each of the child's standard descriptors.
///
/// The master is not among them and never is: it is close-on-exec from allocation, so no fork of
/// this process can carry the terminal's other end into a sandbox.
fn child_terminal_descriptors(
    pair: &crate::pty::PtyPair,
) -> Result<Box<[OwnedFd; 3]>, DriverError> {
    let clone = || {
        pair.slave.try_clone().map_err(|error| {
            DriverError::failed(
                substrate_wire::SESSION_PTY_FAILED,
                format!("pty slave descriptor: {error}"),
            )
        })
    };
    Ok(Box::new([clone()?, clone()?, clone()?]))
}

fn contain_cgroup(cgroup: &Cgroup, error: DriverError) -> DispatchOutcome<ExecObservation> {
    if cgroup.prove_empty_and_remove().is_ok() {
        DispatchOutcome::ContainedAbsent(error)
    } else {
        DispatchOutcome::OutcomeUnknown(error)
    }
}

/// Drains one reader under the admitted output bound, live and durably.
///
/// `mark_truncation` is the raw-pipe truncation statement, and a terminal does not get one. Design
/// 13 removed truncation from the pty vocabulary on purpose — reaching the bound *ends* a terminal
/// session and names itself on the exec observation's refusal field — so writing
/// `[substrate: output truncated]` into a merged terminal transcript would both speak a statement
/// the published frame vocabulary has no branch for and destroy the last
/// `TRUNCATION_MARKER.len()` bytes the child actually wrote inside the bound.
///
/// `retention` chooses which bytes inside the bound are stored (design 29 § 6). It applies only
/// to recorded output with no live sender: a session's stored bytes are what it forwarded, so a
/// drain with a sender keeps the head whatever it is asked.
#[allow(clippy::too_many_arguments)] // Reader, durable bound, live channel and refusal facts are one drain contract.
async fn drain_capped<R>(
    reader: Option<R>,
    limit: usize,
    retention: Retention,
    sender: Option<mpsc::Sender<PipeFrame>>,
    stream: PipeStream,
    frame_limit: usize,
    execution: Option<Arc<Execution>>,
    bound_reached: Option<Arc<AtomicBool>>,
    mark_truncation: bool,
) -> (Vec<u8>, bool, KeptOutput)
where
    R: AsyncRead + Unpin,
{
    let retention = if sender.is_some() {
        Retention::Head
    } else {
        retention
    };
    let Some(mut reader) = reader else {
        let mut empty = RetentionBuffer::new(retention, limit);
        empty.finish();
        return (Vec::new(), false, empty.kept());
    };
    let unrecorded = execution
        .as_ref()
        .is_some_and(|e| e.observation.lock().resource.unrecorded_output.is_some());
    let mut kept = RetentionBuffer::new(retention, if unrecorded { 0 } else { limit });
    let mut accounted = 0usize;
    let mut buffer = [0_u8; 8192];
    let mut truncated = false;
    loop {
        let count = match reader.read(&mut buffer).await {
            Ok(0) => {
                kept.finish();
                break;
            }
            Ok(count) => count,
            Err(_) => {
                kept.fail();
                truncated = true;
                break;
            }
        };
        let remaining = limit.saturating_sub(accounted);
        let retained = remaining.min(count);
        accounted = accounted.saturating_add(retained);
        kept.push(&buffer[..count]);
        if let Some(e) = execution.as_ref()
            && let Some(stats) = e.observation.lock().resource.unrecorded_output.as_mut()
        {
            let observed = match stream {
                PipeStream::Stdout => &mut stats.stdout_observed_bytes,
                PipeStream::Stderr => &mut stats.stderr_observed_bytes,
            };
            *observed = observed.saturating_add(count as u64);
        }
        if retained < count {
            truncated = true;
            if unrecorded && let Some(e) = execution.as_ref() {
                e.cancellation_requested.store(true, Ordering::Release);
            }
            if let Some(reached) = bound_reached.as_ref() {
                reached.store(true, Ordering::Release);
            }
        }
        if let Some(sender) = &sender
            && execution
                .as_ref()
                .is_none_or(|e| !e.pipe_backpressure.load(Ordering::Acquire))
        {
            // Admission counts raw bytes independently of the optional capture accumulator.
            for chunk in buffer[..retained].chunks(frame_limit) {
                if !forward_frame(sender, stream, chunk, execution.as_ref(), unrecorded).await {
                    break;
                }
            }
        }
    }
    let (mut stored, mut record) = kept.snapshot();
    // The marker is written only under `Head`: under the other modes it would overwrite kept
    // bytes, and the record already says what is missing.
    if truncated && !unrecorded && retention == Retention::Head {
        if !mark_truncation {
            stored.truncate(limit);
        } else if limit >= TRUNCATION_MARKER.len() {
            stored.truncate(limit - TRUNCATION_MARKER.len());
            record.head_bytes = stored.len() as u64;
            stored.extend_from_slice(TRUNCATION_MARKER);
        } else {
            stored.truncate(limit);
        }
    }
    (stored, truncated, record)
}

/// Reserve a finite queue slot before copying payload. Occupancy includes reserved slots.
async fn forward_frame(
    sender: &mpsc::Sender<PipeFrame>,
    stream: PipeStream,
    chunk: &[u8],
    execution: Option<&Arc<Execution>>,
    unrecorded: bool,
) -> bool {
    match tokio::time::timeout(PIPE_OUTPUT_STALL_TIMEOUT, sender.reserve()).await {
        Ok(Ok(permit)) => {
            // Stdout and stderr share the refusal. A sibling can time out while this
            // reservation waits; newly freed capacity must not restart live forwarding.
            if execution.is_some_and(|e| e.pipe_backpressure.load(Ordering::Acquire)) {
                return false;
            }
            if let Some(e) = execution
                && let Some(stats) = e.observation.lock().resource.unrecorded_output.as_mut()
            {
                let queued = match stream {
                    PipeStream::Stdout => &mut stats.stdout_queued_bytes,
                    PipeStream::Stderr => &mut stats.stderr_queued_bytes,
                };
                *queued = queued.saturating_add(chunk.len() as u64);
                stats.queue_high_water_frames = stats.queue_high_water_frames.max(
                    u32::try_from(sender.max_capacity() - sender.capacity())
                        .expect("bounded queue"),
                );
            }
            permit.send(PipeFrame {
                stream,
                bytes: chunk.to_vec(),
            });
            true
        }
        Err(_) => {
            if let Some(e) = execution {
                if !e.pipe_backpressure.swap(true, Ordering::AcqRel) {
                    crate::OUTPUT_STALL_TERMINATIONS.fetch_add(1, Ordering::Relaxed);
                    e.backpressure_after_exit
                        .store(exited_on_its_own(e), Ordering::Release);
                }
                e.cancellation_requested.store(true, Ordering::Release);
            }
            false
        }
        Ok(Err(_)) => {
            if unrecorded && let Some(e) = execution {
                e.cancellation_requested.store(true, Ordering::Release);
            }
            false
        }
    }
}

/// Whether the child had exited on its own when a stall was flagged: `wait_for_child` reaped it,
/// or it is a zombie the supervision has not polled yet. Asked under `unreaped_child`'s lock,
/// which the reap holds, so the pid asked about is this run's unreaped child. A child the
/// supervision began to end by a bound of its own is not asked about, before or after its reap
/// (`ended_by_bound`, design 36 D5).
fn exited_on_its_own(execution: &Execution) -> bool {
    let unreaped = execution.unreaped_child.lock();
    if execution.ended_by_bound.load(Ordering::Acquire) {
        return false;
    }
    execution.child_exited.load(Ordering::Acquire)
        || (*unreaped).is_some_and(crate::confinement::live::exited_unreaped)
}

/// Reaps the child: marks it exited, and forgets its pid, in the poll that reaped it and under
/// `unreaped_child`'s lock, so `exited_on_its_own` never asks about a reaped pid.
async fn reap(child: &mut Child, execution: &Execution) -> io::Result<ExitStatus> {
    let wait = child.wait();
    tokio::pin!(wait);
    std::future::poll_fn(|context| {
        let mut unreaped = execution.unreaped_child.lock();
        let polled = wait.as_mut().poll(context);
        if polled.is_ready() {
            *unreaped = None;
            execution.child_exited.store(true, Ordering::Release);
        }
        polled
    })
    .await
}

/// Ends the run by a bound of the supervision: from here a stall is not asked whether the child
/// exited on its own, since the supervision's kill is what ends it, and the cgroup is killed.
fn end_by_bound(cgroup: &Cgroup, execution: &Execution) {
    {
        let mut unreaped = execution.unreaped_child.lock();
        *unreaped = None;
        execution.ended_by_bound.store(true, Ordering::Release);
    }
    let _ = cgroup.kill_all();
}

async fn wait_terminal(execution: &Execution, limit: Duration) -> Result<(), DriverError> {
    wait_terminal_with_hook(execution, limit, || {}).await
}

async fn wait_terminal_with_hook<F>(
    execution: &Execution,
    limit: Duration,
    after_state_check: F,
) -> Result<(), DriverError>
where
    F: FnOnce(),
{
    let deadline = tokio::time::Instant::now() + limit;
    let mut after_state_check = Some(after_state_check);
    loop {
        let notified = execution.notify.notified();
        tokio::pin!(notified);
        notified.as_mut().enable();
        if is_terminal(execution.observation.lock().resource.state) {
            return Ok(());
        }
        if let Some(hook) = after_state_check.take() {
            hook();
        }
        tokio::time::timeout_at(deadline, notified)
            .await
            .map_err(|_| {
                DriverError::failed("exec.observe-timeout", "Exec did not become observable")
            })?;
    }
}

const fn is_terminal(state: ExecState) -> bool {
    matches!(
        state,
        ExecState::Exited | ExecState::Cancelled | ExecState::Expired | ExecState::Unknown
    )
}

/// What `observe` and `signal` answer for an exec the driver no longer tracks whose cgroup it has
/// not yet proven gone: never `NotFound`, which the daemon reads as physically absent.
fn unproven_tree_error() -> DriverError {
    DriverError::failed(
        "exec.cgroup-not-empty",
        "The exec's cgroup has not been proven empty yet.",
    )
}

fn validate_environment(input: &ExecStartInput) -> Result<(), DriverError> {
    if input.env.allow.len() > 5 {
        return Err(crate::environment::refused());
    }
    crate::environment::check(&input.env.set)
}

fn signal_from_number(number: i32) -> Option<Signal> {
    match number {
        libc::SIGINT => Some(Signal::Int),
        libc::SIGTERM => Some(Signal::Term),
        libc::SIGKILL => Some(Signal::Kill),
        _ => None,
    }
}

fn sandbox_unavailable() -> DriverError {
    DriverError::unserved(
        "exec.sandbox-unavailable",
        "Required host confinement is not available.",
        "exec.namespaces",
    )
}

/// The lexical half of design 30 § 4.4, the wire crate's rule: request shape, so the driver
/// answers it before the stale snapshot, as the daemon does.
fn admit_requires_shape(sandbox: &substrate_wire::ConfinementRequest) -> Result<(), DriverError> {
    match sandbox.requires.as_ref() {
        Some(requires) if substrate_wire::validate_confinement_requires(requires).is_err() => {
            Err(DriverError::refused(
                "request.schema-invalid",
                "The confinement requirement is empty or names a family or fact twice.",
                "sandbox.requires",
            ))
        }
        _ => Ok(()),
    }
}

/// The serving half of design 30 § 4.4: the wire crate's refusal, as the daemon answers it, read
/// against the facts this driver published.
fn admit_confinement_requires(
    sandbox: &substrate_wire::ConfinementRequest,
    facts: &substrate_wire::CapabilityFacts,
) -> Result<(), DriverError> {
    let Some(requires) = sandbox.requires.as_ref() else {
        return Ok(());
    };
    match substrate_wire::confinement_requires_refusal(requires, facts) {
        Some((refusal, message)) => Err(DriverError::unserved(
            refusal.code,
            message,
            refusal.address.unwrap_or("sandbox.requires"),
        )),
        None => Ok(()),
    }
}

/// The driver's half of ADR 0038 admission: the wire crate's rule and refusal, as the daemon
/// answers it.
fn admit_writable_roots(
    input: &ExecStartInput,
    facts: &substrate_wire::CapabilityFacts,
) -> Result<(), DriverError> {
    let Err(error) = substrate_wire::admit_writable_roots(input, facts) else {
        return Ok(());
    };
    let Some((refusal, message)) = substrate_wire::writable_root_refusal(&error) else {
        return Err(DriverError::refused(
            substrate_wire::EXEC_WRITABLE_ROOT_NAME_INVALID,
            error.to_string(),
            "writable_roots",
        ));
    };
    Err(if refusal.class == substrate_wire::ErrorClass::Unserved {
        DriverError::unserved(refusal.code, message, "writable_roots")
    } else {
        DriverError::refused(refusal.code, message, "writable_roots")
    })
}

/// The `cpu.max` period every exec cgroup is written with, in microseconds.
const CPU_PERIOD_MICROS: u64 = 100_000;

/// The `cpu.max` quota for one exec: its declared CPU time spread over its declared wall time,
/// floored at 1 ms per period and capped at the operator's ceiling of `cores` whole periods.
///
/// The cap is `HostConfig::exec_cpu_cores`, so an exec runs on at most that many CPUs however
/// many `cpu_millis` it declared over however short a `timeout_ms`; with the default of one core
/// this is exactly the historical one-period clamp.
///
/// **Deliberately not stated on the capability fact**, and this is the third round that has
/// asked. `exec.cgroup-limits` is `{processes, memory, cpu}` with `additionalProperties: false` in
/// every released bundle through `contracts/substrate-wire/0.15.0/schemas/capability.json:38-56`;
/// a client-visible ceiling would be a new property there, so publishing it is a successor bundle
/// plus the ADR invariant 8 requires, never an edit to a frozen one (invariant 6). Making the
/// ceiling configurable changed no wire byte; stating it is its own story.
fn exec_cpu_quota(cpu_millis: u64, timeout_ms: u64, cores: u32) -> u64 {
    // `HostDriver::open` refuses a ceiling of 0, so the `max` only keeps `clamp` from ever
    // panicking on an unvalidated value; it is not a configuration path.
    let ceiling = CPU_PERIOD_MICROS
        .saturating_mul(u64::from(cores))
        .max(CPU_PERIOD_MICROS);
    cpu_millis
        .saturating_mul(CPU_PERIOD_MICROS)
        .checked_div(timeout_ms)
        .unwrap_or(CPU_PERIOD_MICROS)
        .clamp(1_000, ceiling)
}

/// The microseconds from a run's start to its leader's exit (design 36 D32): zero where `exited`
/// is not after `started`, and `u64::MAX` past it, never a wrapped value.
pub(crate) fn wall_time_us(started: Instant, exited: Instant) -> u64 {
    u64::try_from(exited.saturating_duration_since(started).as_micros()).unwrap_or(u64::MAX)
}

/// The name of an exec's own cgroup beneath the configured cgroup root, which the applied record
/// states as `applied.cgroup`. It is made of the exec id alone, never of the root, so it is at
/// most `"substrate-".len() + MAX_RESOURCE_ID_CHARS` characters, within
/// `MAX_APPLIED_CGROUP_CHARS` (ADR 0053 decision 7) whatever root the host is configured with.
pub(crate) fn exec_cgroup_name(id: &str) -> String {
    format!("substrate-{id}")
}

pub(crate) struct Cgroup {
    path: PathBuf,
    name: String,
}

impl Cgroup {
    #[allow(clippy::result_large_err)] // The error preserves the typed dispatch posture.
    fn create(
        root: &Path,
        id: &str,
        input: &ExecStartInput,
        exec_cpu_cores: u32,
    ) -> Result<Self, DispatchOutcome<ExecObservation>> {
        let name = exec_cgroup_name(id);
        let path = root.join(&name);
        std::fs::create_dir(&path).map_err(|error| {
            DispatchOutcome::NotDispatched(DriverError::failed(
                "exec.cgroup-create-failed",
                format!("cgroup create: {error}"),
            ))
        })?;
        let result = (|| {
            write_control(&path, "pids.max", &input.limits.processes.to_string())?;
            write_control(&path, "memory.max", &input.limits.memory_bytes.to_string())?;
            write_control(&path, "memory.swap.max", "0")?;
            // The bound ends the **tree**, not the one process the kernel picked as its victim.
            // Without this the other processes in the cgroup run on past their own memory
            // ceiling in a partly-killed state, which is the silent degradation invariant 3
            // forbids and not the whole-tree semantics the safety envelope names (`AGENTS.md`
            // § Safety envelope). A kernel or a delegation root that cannot take this write
            // fails the whole `create` into a named `exec.cgroup-*` refusal, and `probe_cgroup`
            // withholds every exec fact ahead of it, so an exec is never served in a cgroup
            // quietly missing it.
            write_control(&path, "memory.oom.group", "1")?;
            let quota = exec_cpu_quota(
                input.limits.cpu_millis,
                input.limits.timeout_ms,
                exec_cpu_cores,
            );
            write_control(&path, "cpu.max", &format!("{quota} {CPU_PERIOD_MICROS}"))?;
            if !path.join("cgroup.kill").is_file() {
                return Err(sandbox_unavailable());
            }
            Ok(())
        })();
        if let Err(error) = result {
            return Err(contain_cgroup(&Self { path, name }, error));
        }
        Ok(Self { path, name })
    }

    fn existing(root: &Path, name: &str) -> Result<Self, DriverError> {
        Self::existing_or_removed(root, name)?.ok_or_else(DriverError::not_found)
    }

    /// [`Self::existing`], or `None` where the cgroup's directory is gone.
    ///
    /// A directory that is there without its `cgroup.procs` is not a removed cgroup: it stays
    /// the error `existing` answers.
    fn existing_or_removed(root: &Path, name: &str) -> Result<Option<Self>, DriverError> {
        if !name.starts_with("substrate-ex_")
            || !name
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-'))
        {
            return Err(DriverError::refused(
                "exec.cgroup-invalid",
                "Stored cgroup identity is invalid.",
                "cgroup",
            ));
        }
        let cgroup = Self {
            path: root.join(name),
            name: name.to_owned(),
        };
        if cgroup.procs().is_file() {
            Ok(Some(cgroup))
        } else if cgroup.removed() {
            Ok(None)
        } else {
            Err(DriverError::not_found())
        }
    }

    /// Whether this cgroup's directory is gone.
    ///
    /// The kernel removes no cgroup that holds a process, and the driver removes a run's only
    /// through [`Self::prove_empty_and_remove`]: a removed cgroup has no process left in it.
    fn removed(&self) -> bool {
        matches!(
            std::fs::symlink_metadata(&self.path),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound
        )
    }

    /// Whether a signal or a kill reached this cgroup: `false` where the write or the read
    /// failed because the cgroup is removed, and the failure itself in every other case, a
    /// kernel without `cgroup.kill` among them.
    fn reached(&self, delivery: Result<(), DriverError>) -> Result<bool, DriverError> {
        match delivery {
            Ok(()) => Ok(true),
            Err(_) if self.removed() => Ok(false),
            Err(error) => Err(error),
        }
    }

    /// A handle on a cgroup another resource family created and named itself.
    ///
    /// The host-process driver (design 26 § S3) creates one cgroup per process under its own
    /// `substrate-hp_` prefix and reuses this type's `cgroup.kill`, CPU read and the removal of a
    /// cgroup no process ran in; its `SIGTERM` and its removal walk the record's nested cgroups,
    /// which these do not. It never reaches `existing`, whose prefix
    /// check is exec's own.
    pub(crate) const fn at(path: PathBuf, name: String) -> Self {
        Self { path, name }
    }

    fn name(&self) -> &str {
        &self.name
    }

    /// This cgroup's `cgroup.procs`, open for the one write by which the exec's leader joins it
    /// ([`join_cgroup`]): close-on-exec and above the secret-slot range.
    ///
    /// Never a standard descriptor. `std` puts the child's standard streams at 0 to 2 before
    /// `pre_exec` runs, so a join descriptor the daemon opened at one of those numbers, having
    /// been started with that stream closed, would be the child's own stream by the time the
    /// child writes to it: the write would succeed and join nothing. [`bubblewrap_descriptor`]
    /// moves it above `MAX_SECRET_SLOT_FD`, or refuses the start `exec.spawn-failed`.
    fn open_procs(&self) -> Result<OwnedFd, DriverError> {
        let procs = OpenOptions::new()
            .write(true)
            .custom_flags(libc::O_NOFOLLOW)
            .open(self.procs())
            .map_err(|error| {
                DriverError::failed("exec.cgroup-write-failed", format!("cgroup.procs: {error}"))
            })?;
        bubblewrap_descriptor(OwnedFd::from(procs), "cgroup join")
    }

    /// This cgroup's `cgroup.procs`, which is how a forked process joins it by writing `0`.
    fn procs(&self) -> PathBuf {
        self.path.join("cgroup.procs")
    }

    pub(crate) fn kill_all(&self) -> Result<(), DriverError> {
        write_control(&self.path, "cgroup.kill", "1")
    }

    pub(crate) fn cpu_usage_micros(&self) -> Result<u64, DriverError> {
        let stats = std::fs::read_to_string(self.path.join("cpu.stat")).map_err(|error| {
            DriverError::failed(
                "exec.cgroup-read-failed",
                format!("cgroup cpu.stat: {error}"),
            )
        })?;
        stats
            .lines()
            .find_map(|line| {
                let mut fields = line.split_whitespace();
                (fields.next() == Some("usage_usec"))
                    .then(|| fields.next()?.parse::<u64>().ok())
                    .flatten()
            })
            .ok_or_else(|| {
                DriverError::failed(
                    "exec.cgroup-read-failed",
                    "cgroup cpu.stat omitted usage_usec",
                )
            })
    }

    /// The kernel's own count of OOM kills in this cgroup, read on its own.
    ///
    /// `resource_usage` reads the same counter, but only for a run that asked for
    /// `measurements`. An OOM is a termination fact and not a measurement, so the refusal it
    /// earns cannot depend on what the client asked to observe (invariant 3).
    fn memory_oom_kills(&self) -> Result<u64, DriverError> {
        read_named_counter(&self.path.join("memory.events"), "oom_kill")
    }

    /// The kernel's own count of process creations this cgroup's `pids.max` refused, read on its
    /// own (design 36 D10). Like the OOM count, it is a fact of the run, not a measurement.
    fn process_limit_hits(&self) -> Result<u64, DriverError> {
        let path = self.path.join("pids.events");
        let contents = std::fs::read_to_string(&path).map_err(|error| {
            DriverError::failed(
                "exec.metrics-read-failed",
                format!("cgroup metric {}: {error}", path.display()),
            )
        })?;
        pids_events_max(&contents).ok_or_else(|| {
            DriverError::failed(
                "exec.metrics-read-failed",
                format!("cgroup metric {} omitted max", path.display()),
            )
        })
    }

    /// What this cgroup holds once the exec's leader exited, read once before the cgroup is
    /// removed (design 36 D9, D38). A measured exec's counts and usage figures are its terminal
    /// sample's, `terminal` (D33); every other exec, and one whose sample failed, reads each
    /// counter on its own. A counter that cannot be read is `None`, and the others are kept
    /// (D30). The wall time is no cgroup read: the caller sets it (D32).
    fn end_of_run(&self, terminal: Option<&Result<ResourceUsage, DriverError>>) -> EndOfRun {
        let (memory_oom_kills, process_limit_hits, usage) = match terminal {
            Some(Ok(sample)) => (
                Some(sample.memory_oom_kills),
                Some(sample.process_limit_hits),
                RunUsage {
                    wall_time_us: None,
                    cpu_time_us: Some(sample.cpu_time_us),
                    memory_peak_bytes: Some(sample.memory_peak_bytes),
                    processes_peak: Some(sample.processes_peak),
                },
            ),
            _ => (
                self.memory_oom_kills().ok(),
                self.process_limit_hits().ok(),
                RunUsage {
                    wall_time_us: None,
                    cpu_time_us: self.cpu_usage_micros().ok(),
                    memory_peak_bytes: read_decimal_counter(&self.path.join("memory.peak")).ok(),
                    processes_peak: read_decimal_counter(&self.path.join("pids.peak")).ok(),
                },
            ),
        };
        EndOfRun {
            memory_oom_kills,
            process_limit_hits,
            output_stall_after_exit: false,
            egress_ceiling_reached: false,
            usage,
        }
    }

    /// Whether the kernel enabled the io controller in this cgroup, which is what gives it an
    /// `io.stat`.
    fn has_io_controller(&self) -> Result<bool, DriverError> {
        let controllers =
            std::fs::read_to_string(self.path.join("cgroup.controllers")).map_err(|error| {
                DriverError::failed(
                    "exec.metrics-read-failed",
                    format!("cgroup controllers: {error}"),
                )
            })?;
        Ok(controllers.split_whitespace().any(|item| item == "io"))
    }

    fn resource_usage(
        &self,
        complete: bool,
        started_at: Instant,
    ) -> Result<ResourceUsage, DriverError> {
        let memory_current = read_decimal_counter(&self.path.join("memory.current"))?;
        let memory_peak = read_decimal_counter(&self.path.join("memory.peak"))?;
        let processes_current = read_decimal_counter(&self.path.join("pids.current"))?;
        let processes_peak = read_decimal_counter(&self.path.join("pids.peak"))?;
        let process_limit_hits = self.process_limit_hits()?;
        let memory_oom_kills = self.memory_oom_kills()?;
        // Block I/O is read only where this cgroup has the io controller; elsewhere both counters
        // are absent, never zero (ADR 0032). A listed controller whose `io.stat` cannot be read
        // stays a named failure.
        let (io_read_bytes, io_write_bytes) = if self.has_io_controller()? {
            let (read, written) = read_io_counters(&self.path.join("io.stat"))?;
            (Some(read), Some(written))
        } else {
            (None, None)
        };
        Ok(ResourceUsage {
            complete,
            observed_at: Utc::now(),
            wall_time_us: u64::try_from(started_at.elapsed().as_micros()).unwrap_or(u64::MAX),
            cpu_time_us: self.cpu_usage_micros()?,
            memory_current_bytes: (!complete).then_some(memory_current),
            memory_peak_bytes: memory_peak,
            processes_current: (!complete).then_some(processes_current),
            processes_peak,
            process_limit_hits,
            memory_oom_kills,
            io_read_bytes,
            io_write_bytes,
            scratch: None,
        })
    }

    pub(crate) fn signal_all(
        &self,
        signal: Signal,
        excluded_pid: Option<u32>,
    ) -> Result<(), DriverError> {
        self.signal_number_all(signal.number(), excluded_pid)
    }

    /// Delivers the signal numbered `number` to every member of this cgroup but `excluded_pid`.
    /// The number comes from a closed enum of the wire crate, never from a request's raw value.
    pub(crate) fn signal_number_all(
        &self,
        number: libc::c_int,
        excluded_pid: Option<u32>,
    ) -> Result<(), DriverError> {
        let processes =
            std::fs::read_to_string(self.path.join("cgroup.procs")).map_err(|error| {
                DriverError::failed(
                    "exec.cgroup-read-failed",
                    format!("cgroup processes: {error}"),
                )
            })?;
        for process in processes.lines() {
            let Ok(pid) = process.parse::<libc::pid_t>() else {
                continue;
            };
            if u32::try_from(pid).ok() == excluded_pid {
                continue;
            }
            // SAFETY: kill is called with a kernel-provided pid and a closed signal enum.
            let result = unsafe { libc::kill(pid, number) };
            if result != 0 && std::io::Error::last_os_error().raw_os_error() != Some(libc::ESRCH) {
                return Err(DriverError::failed(
                    "exec.signal-failed",
                    format!("signal {number} failed"),
                ));
            }
        }
        Ok(())
    }

    /// Proves this cgroup and every cgroup nested beneath it empty, then removes the nested ones
    /// deepest first and this one last.
    ///
    /// Nothing inside a sandbox can create a nested group, but a process outside it with write
    /// access to the delegated subtree can, and `rmdir` refuses a cgroup with children: without
    /// the walk such a group keeps the exec's own cgroup, and its tracking slot, until restart.
    /// The walk never follows a symlink and is bounded in depth and count; a subtree past either
    /// bound, or with a member anywhere in it, is refused before anything is removed. Callers kill
    /// first: `cgroup.kill` already reaches every nested group.
    pub(crate) fn prove_empty_and_remove(&self) -> Result<(), DriverError> {
        let processes =
            std::fs::read_to_string(self.path.join("cgroup.procs")).map_err(|error| {
                DriverError::failed(
                    "exec.cgroup-read-failed",
                    format!("cgroup processes: {error}"),
                )
            })?;
        if !processes.trim().is_empty() {
            return Err(DriverError::failed(
                "exec.cgroup-not-empty",
                "Exec cgroup still contains processes after observation.",
            ));
        }
        let nested = self.nested_cgroups()?;
        for cgroup in &nested {
            match std::fs::read_to_string(cgroup.join("cgroup.procs")) {
                Ok(processes) if !processes.trim().is_empty() => {
                    return Err(DriverError::failed(
                        "exec.cgroup-not-empty",
                        "A cgroup nested in the exec cgroup still contains processes.",
                    ));
                }
                // A nested group removed meanwhile, or a directory that is no cgroup and holds
                // none: no member is listed in it.
                Ok(_) => {}
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
                Err(error) => {
                    return Err(DriverError::failed(
                        "exec.cgroup-read-failed",
                        format!("nested cgroup processes: {error}"),
                    ));
                }
            }
        }
        // Parents precede their children in the walk, so the reverse removes children first.
        for cgroup in nested.iter().rev() {
            match std::fs::remove_dir(cgroup) {
                Ok(()) => {}
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
                Err(error) => {
                    return Err(DriverError::failed(
                        "exec.cgroup-cleanup-failed",
                        format!("nested cgroup cleanup: {error}"),
                    ));
                }
            }
        }
        std::fs::remove_dir(&self.path).map_err(|error| {
            DriverError::failed(
                "exec.cgroup-cleanup-failed",
                format!("cgroup cleanup: {error}"),
            )
        })
    }

    /// Every cgroup nested beneath this one, parents before their children, never following a
    /// symlink. A subtree deeper than [`MAX_EXEC_CGROUP_DEPTH`] or holding more than
    /// [`MAX_EXEC_NESTED_CGROUPS`] groups is refused as a whole, never answered in part.
    fn nested_cgroups(&self) -> Result<Vec<PathBuf>, DriverError> {
        let past_bound = || {
            DriverError::failed(
                "exec.cgroup-not-empty",
                format!(
                    "The exec cgroup nests cgroups deeper than {MAX_EXEC_CGROUP_DEPTH} levels or \
                     more than {MAX_EXEC_NESTED_CGROUPS} of them; they are kept for the operator."
                ),
            )
        };
        // The exec's own cgroup at depth 0, then each nested group in the order it was found.
        let mut found: Vec<(PathBuf, usize)> = vec![(self.path.clone(), 0)];
        let mut next = 0;
        while let Some((path, depth)) = found.get(next).cloned() {
            next += 1;
            let entries = match std::fs::read_dir(&path) {
                Ok(entries) => entries,
                // A nested group removed during the walk has nothing left to visit.
                Err(error) if error.kind() == std::io::ErrorKind::NotFound && depth > 0 => {
                    continue;
                }
                Err(error) => {
                    return Err(DriverError::failed(
                        "exec.cgroup-read-failed",
                        format!("cgroup walk: {error}"),
                    ));
                }
            };
            for entry in entries {
                let entry = entry.map_err(|error| {
                    DriverError::failed("exec.cgroup-read-failed", format!("cgroup walk: {error}"))
                })?;
                // `DirEntry::file_type` does not follow a symlink, so a link is never descended.
                if !matches!(entry.file_type(), Ok(kind) if kind.is_dir()) {
                    continue;
                }
                // `found` holds the exec's own cgroup besides the nested ones.
                if depth + 1 > MAX_EXEC_CGROUP_DEPTH || found.len() > MAX_EXEC_NESTED_CGROUPS {
                    return Err(past_bound());
                }
                found.push((entry.path(), depth + 1));
            }
        }
        Ok(found.into_iter().skip(1).map(|(path, _)| path).collect())
    }
}

pub(crate) fn read_decimal_counter(path: &Path) -> Result<u64, DriverError> {
    std::fs::read_to_string(path)
        .map_err(|error| {
            DriverError::failed(
                "exec.metrics-read-failed",
                format!("cgroup metric {}: {error}", path.display()),
            )
        })?
        .trim()
        .parse::<u64>()
        .map_err(|_| {
            DriverError::failed(
                "exec.metrics-read-failed",
                format!("cgroup metric {} is not an integer", path.display()),
            )
        })
}

/// The count of a cgroup's `pids.events` text `contents`: the number of its `max` line (design 36
/// D10). The one reader of that file for the host driver and for `systemd`. A line counts only
/// in the kernel's form, `max`, one space and a decimal `u64`, ended by `\n` or by the end of the
/// text; anything else on that line, around it or in the number gives no line, and a text
/// without such a line gives `None`: absent, never zero (invariant 3).
pub(crate) fn pids_events_max(contents: &str) -> Option<u64> {
    contents.split('\n').find_map(|line| {
        let digits = line.strip_prefix("max ")?;
        if digits.is_empty() || !digits.bytes().all(|byte| byte.is_ascii_digit()) {
            return None;
        }
        digits.parse().ok()
    })
}

fn read_named_counter(path: &Path, key: &str) -> Result<u64, DriverError> {
    let contents = std::fs::read_to_string(path).map_err(|error| {
        DriverError::failed(
            "exec.metrics-read-failed",
            format!("cgroup metric {}: {error}", path.display()),
        )
    })?;
    contents
        .lines()
        .find_map(|line| {
            let mut fields = line.split_whitespace();
            (fields.next() == Some(key))
                .then(|| fields.next()?.parse::<u64>().ok())
                .flatten()
        })
        .ok_or_else(|| {
            DriverError::failed(
                "exec.metrics-read-failed",
                format!("cgroup metric {} omitted {key}", path.display()),
            )
        })
}

fn read_io_counters(path: &Path) -> Result<(u64, u64), DriverError> {
    let contents = std::fs::read_to_string(path).map_err(|error| {
        DriverError::failed(
            "exec.metrics-read-failed",
            format!("cgroup metric {}: {error}", path.display()),
        )
    })?;
    let mut read = 0_u64;
    let mut written = 0_u64;
    for line in contents.lines() {
        for field in line.split_whitespace().skip(1) {
            if let Some(value) = field.strip_prefix("rbytes=") {
                read = read.saturating_add(value.parse::<u64>().map_err(|_| {
                    DriverError::failed(
                        "exec.metrics-read-failed",
                        "cgroup io.stat has invalid rbytes",
                    )
                })?);
            } else if let Some(value) = field.strip_prefix("wbytes=") {
                written = written.saturating_add(value.parse::<u64>().map_err(|_| {
                    DriverError::failed(
                        "exec.metrics-read-failed",
                        "cgroup io.stat has invalid wbytes",
                    )
                })?);
            }
        }
    }
    Ok((read, written))
}

pub(crate) fn write_control(path: &Path, name: &str, value: &str) -> Result<(), DriverError> {
    let mut file = OpenOptions::new()
        .write(true)
        .open(path.join(name))
        .map_err(|error| {
            DriverError::failed("exec.cgroup-write-failed", format!("{name}: {error}"))
        })?;
    file.write_all(value.as_bytes()).map_err(|error| {
        DriverError::failed("exec.cgroup-write-failed", format!("{name}: {error}"))
    })
}

/// A private pipe whose two ends are close-on-exec.
///
/// Close-on-exec on purpose: no other spawn in this daemon may inherit either end. The one end
/// bubblewrap reads or writes is moved above the slot range with [`bubblewrap_descriptor`] and made
/// inheritable in that one child's `pre_exec` by [`inherit`].
fn pipe() -> Result<(OwnedFd, OwnedFd), DriverError> {
    let mut descriptors = [-1; 2];
    // SAFETY: descriptors points to two writable integers; pipe2 initializes both on success.
    if unsafe { libc::pipe2(descriptors.as_mut_ptr(), libc::O_CLOEXEC) } != 0 {
        return Err(DriverError::failed(
            "exec.spawn-failed",
            format!("sync pipe: {}", std::io::Error::last_os_error()),
        ));
    }
    // SAFETY: successful pipe2 returns two new descriptors owned by this function.
    Ok(unsafe {
        (
            OwnedFd::from_raw_fd(descriptors[0]),
            OwnedFd::from_raw_fd(descriptors[1]),
        )
    })
}

fn release_barrier(descriptor: &OwnedFd) -> Result<(), DriverError> {
    let byte = [1_u8];
    // SAFETY: descriptor is the live write end of the private launch-barrier pipe.
    if unsafe { libc::write(descriptor.as_raw_fd(), byte.as_ptr().cast(), byte.len()) } != 1 {
        return Err(DriverError::failed(
            "exec.spawn-failed",
            format!("launch barrier: {}", std::io::Error::last_os_error()),
        ));
    }
    Ok(())
}

#[cfg(test)]
mod applied_cgroup_bound {
    /// ADR 0053 decision 7: the applied cgroup of the widest exec id is within
    /// `MAX_APPLIED_CGROUP_CHARS`, and it does not grow with the configured root.
    #[test]
    fn the_applied_cgroup_of_the_widest_exec_id_is_within_its_wire_bound() {
        let widest = super::exec_cgroup_name(&"x".repeat(substrate_wire::MAX_RESOURCE_ID_CHARS));
        assert_eq!(widest.chars().count(), 42);
        assert!(widest.chars().count() <= substrate_wire::MAX_APPLIED_CGROUP_CHARS);
        assert_eq!(super::exec_cgroup_name("ex_1"), "substrate-ex_1");
    }
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;
    use std::os::fd::AsRawFd as _;
    use std::os::unix::fs::symlink;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::time::{Duration, Instant};

    use tokio::sync::mpsc;

    use base64::Engine as _;
    use sha2::{Digest as _, Sha256};
    use substrate_wire::{
        Base64Content, Base64Encoding, CapabilityFacts, CapabilitySnapshot, CgroupLimitFacts,
        ExecEnvironment, ExecLimits, ExecStartInput, ExecState, ExecutionCapsuleFile,
        ExecutionCapsuleFileRole, ExecutionCapsuleInput, HostDriverKind, NamespaceFacts,
        NetworkMode, SandboxProfile, canonical_execution_capsule_hash,
    };

    use std::fs::File;
    use std::os::fd::OwnedFd;
    use std::path::{Path, PathBuf};

    use super::{AdapterStart, ExecGate, ExecLists, GateStart, PreparedWorkspaceAccess};
    use super::{CPU_PERIOD_MICROS, baseline_value, exec_cpu_quota, listed_environment};
    use super::{
        Cgroup, ChildChannel, ExecObservation, Execution, PipeState, PipeStream, ProcessRuntime,
        USER_NAMESPACE_ARGV, assert_recorded_posture, close_live_output,
        contain_spawned_with_reconciliation, drain_capped, is_terminal, recorded_sandboxes,
        recording_backend, wait_terminal_with_hook,
    };
    use super::{RawFd, bubblewrap_descriptor, inherited_clear_of_slots, pipe};
    use crate::output_retention::Retention;
    use crate::{DispatchOutcome, HostConfig};

    /// A fake exec cgroup carrying every counter `resource_usage` reads, with `controllers` as its
    /// own `cgroup.controllers`.
    fn counter_cgroup(directory: &std::path::Path, controllers: &str) -> Cgroup {
        for (name, contents) in [
            ("cpu.stat", "usage_usec 500\nuser_usec 300\n"),
            ("memory.current", "1024\n"),
            ("memory.peak", "2048\n"),
            ("memory.events", "low 0\noom_kill 0\n"),
            ("pids.current", "1\n"),
            ("pids.peak", "3\n"),
            ("pids.events", "max 0\n"),
        ] {
            std::fs::write(directory.join(name), contents).unwrap();
        }
        std::fs::write(
            directory.join("cgroup.controllers"),
            format!("{controllers}\n"),
        )
        .unwrap();
        Cgroup {
            path: directory.to_path_buf(),
            name: "substrate-ex_usage".to_owned(),
        }
    }

    /// ADR 0032: an exec cgroup without the io controller has no `io.stat`, and its usage record
    /// carries CPU, memory and process counters with both block I/O counters **absent** — the
    /// keys are missing from the JSON, never zero.
    #[test]
    fn usage_without_the_io_controller_omits_block_io_counters() {
        let directory = tempfile::tempdir().unwrap();
        let cgroup = counter_cgroup(directory.path(), "cpu memory pids");
        let usage = cgroup
            .resource_usage(true, Instant::now())
            .expect("usage is observed without io.stat");
        let record = serde_json::to_value(&usage).unwrap();
        assert_eq!(record["cpu_time_us"], 500);
        assert_eq!(record["memory_peak_bytes"], 2048);
        assert_eq!(record["processes_peak"], 3);
        for key in ["io_read_bytes", "io_write_bytes"] {
            assert!(
                record.get(key).is_none(),
                "{key} must be absent, never zero: {record}"
            );
        }
    }

    /// Design 36 D9: the end-of-run read takes the OOM count from the cgroup's `memory.events`
    /// for an exec that asked for no measurements, and an unreadable counter is absent, never
    /// zero: a missing file and a file without the `oom_kill` key are both `None`.
    #[test]
    fn the_end_of_run_reads_the_oom_count_and_leaves_an_unreadable_one_absent() {
        let directory = tempfile::tempdir().unwrap();
        let cgroup = counter_cgroup(directory.path(), "cpu memory pids");
        assert_eq!(cgroup.end_of_run(None).memory_oom_kills, Some(0));
        std::fs::write(
            directory.path().join("memory.events"),
            "low 0\nhigh 0\nmax 4\noom 2\noom_kill 2\noom_group_kill 1\n",
        )
        .unwrap();
        assert_eq!(cgroup.end_of_run(None).memory_oom_kills, Some(2));
        std::fs::write(directory.path().join("memory.events"), "low 0\n").unwrap();
        assert_eq!(cgroup.end_of_run(None).memory_oom_kills, None);
        std::fs::remove_file(directory.path().join("memory.events")).unwrap();
        assert_eq!(cgroup.end_of_run(None).memory_oom_kills, None);
    }

    /// Design 36 D9: a measured exec's end-of-run count is the one its terminal usage sample
    /// read; a sample that failed falls back to reading the counter on its own.
    #[test]
    fn a_measured_end_of_run_takes_the_oom_count_of_its_terminal_sample() {
        let directory = tempfile::tempdir().unwrap();
        let cgroup = counter_cgroup(directory.path(), "cpu memory pids");
        let mut usage = cgroup
            .resource_usage(true, Instant::now())
            .expect("usage is observed");
        usage.memory_oom_kills = 3;
        assert_eq!(
            cgroup.end_of_run(Some(&Ok(usage))).memory_oom_kills,
            Some(3)
        );
        let failed = Err(crate::DriverError::failed(
            "exec.metrics-read-failed",
            "gone",
        ));
        assert_eq!(cgroup.end_of_run(Some(&failed)).memory_oom_kills, Some(0));
        std::fs::remove_file(directory.path().join("memory.events")).unwrap();
        assert_eq!(cgroup.end_of_run(Some(&failed)).memory_oom_kills, None);
    }

    /// Design 36 D9, D10: the end-of-run read takes the process creations the bound refused from
    /// the cgroup's `pids.events` `max` for an exec that asked for no measurements, and an
    /// unreadable count is absent, never zero: a missing file and a file without the `max` key
    /// are both `None`.
    #[test]
    fn the_end_of_run_reads_the_refused_process_creations_and_leaves_an_unreadable_count_absent() {
        let directory = tempfile::tempdir().unwrap();
        let cgroup = counter_cgroup(directory.path(), "cpu memory pids");
        assert_eq!(cgroup.end_of_run(None).process_limit_hits, Some(0));
        std::fs::write(directory.path().join("pids.events"), "max 13\n").unwrap();
        assert_eq!(cgroup.end_of_run(None).process_limit_hits, Some(13));
        std::fs::write(directory.path().join("pids.events"), "maximum 13\n").unwrap();
        assert_eq!(cgroup.end_of_run(None).process_limit_hits, None);
        std::fs::remove_file(directory.path().join("pids.events")).unwrap();
        assert_eq!(cgroup.end_of_run(None).process_limit_hits, None);
    }

    /// Design 36 D9, D10: the end-of-run read of `pids.events` is the number of the `max` line
    /// wherever the line stands, up to `u64::MAX`, where the line is `max`, one space and the
    /// decimal number, ended by `\n` or the end of the file. Any other form of that line, an empty
    /// file, a value past `u64` and a negative or signed value are absent, never zero, and never
    /// the number of another line. The rows are the same as those of the `systemd` reader's case
    /// (`pids_events_max` is the one parser of both).
    #[test]
    fn the_end_of_run_count_is_the_max_lines_number_and_absent_where_malformed() {
        let directory = tempfile::tempdir().unwrap();
        let cgroup = counter_cgroup(directory.path(), "cpu memory pids");
        let events = directory.path().join("pids.events");
        for (contents, expected) in [
            ("max 3\n", Some(3)),
            ("other 9\nmax 3\n", Some(3)),
            ("max 3\nother 9\n", Some(3)),
            ("max 3", Some(3)),
            ("max 03\n", Some(3)),
            ("max 18446744073709551615\n", Some(u64::MAX)),
            ("max 3   \n", None),
            ("  max\t3\n", None),
            ("max\t3\n", None),
            (" max 3\n", None),
            ("max  3\n", None),
            ("max 3\r\n", None),
            ("max +3\n", None),
            ("", None),
            ("\n", None),
            ("max\n", None),
            ("max \n", None),
            ("max -1\n", None),
            ("max 18446744073709551616\n", None),
            ("max 3x\n", None),
            ("max.imp 3\n", None),
            ("pids 3\n", None),
            ("other 9\n", None),
        ] {
            std::fs::write(&events, contents).unwrap();
            assert_eq!(
                cgroup.end_of_run(None).process_limit_hits,
                expected,
                "{contents:?}"
            );
        }
    }

    /// Design 36 D9: a measured exec's end-of-run count of refused creations is the one its
    /// terminal usage sample read; a sample that failed falls back to reading the counter on
    /// its own.
    #[test]
    fn a_measured_end_of_run_takes_the_refused_creations_of_its_terminal_sample() {
        let directory = tempfile::tempdir().unwrap();
        let cgroup = counter_cgroup(directory.path(), "cpu memory pids");
        let mut usage = cgroup
            .resource_usage(true, Instant::now())
            .expect("usage is observed");
        usage.process_limit_hits = 5;
        assert_eq!(
            cgroup.end_of_run(Some(&Ok(usage))).process_limit_hits,
            Some(5)
        );
        let failed = Err(crate::DriverError::failed(
            "exec.metrics-read-failed",
            "gone",
        ));
        assert_eq!(cgroup.end_of_run(Some(&failed)).process_limit_hits, Some(0));
        std::fs::remove_file(directory.path().join("pids.events")).unwrap();
        assert_eq!(cgroup.end_of_run(Some(&failed)).process_limit_hits, None);
    }

    /// Design 36 D30, D31, D36: the end-of-run read takes the CPU time from `cpu.stat`
    /// `usage_usec`, the peak memory from `memory.peak` and the peak process count from
    /// `pids.peak` for an exec that asked for no measurements. A figure that cannot be read is
    /// absent, never zero, and the others are kept. The wall time is not a cgroup read: the end
    /// leaves it to `run_child` (D32).
    #[test]
    fn the_end_of_run_reads_the_usage_and_leaves_each_unreadable_figure_absent() {
        let directory = tempfile::tempdir().unwrap();
        let cgroup = counter_cgroup(directory.path(), "cpu memory pids");
        let usage = cgroup.end_of_run(None).usage;
        assert_eq!(usage.cpu_time_us, Some(500));
        assert_eq!(usage.memory_peak_bytes, Some(2048));
        assert_eq!(usage.processes_peak, Some(3));
        assert_eq!(usage.wall_time_us, None);
        std::fs::remove_file(directory.path().join("memory.peak")).unwrap();
        let usage = cgroup.end_of_run(None).usage;
        assert_eq!(usage.memory_peak_bytes, None);
        assert_eq!(usage.cpu_time_us, Some(500));
        assert_eq!(usage.processes_peak, Some(3));
        std::fs::write(directory.path().join("pids.peak"), "many\n").unwrap();
        assert_eq!(cgroup.end_of_run(None).usage.processes_peak, None);
        std::fs::write(directory.path().join("cpu.stat"), "user_usec 300\n").unwrap();
        let usage = cgroup.end_of_run(None).usage;
        assert_eq!(usage.cpu_time_us, None);
        assert_eq!(
            usage,
            crate::confinement::RunUsage::default(),
            "every figure unread is every member absent"
        );
        // The counts beside the usage are read on their own and are not lost with it.
        assert_eq!(cgroup.end_of_run(None).memory_oom_kills, Some(0));
    }

    /// Design 36 D33: a measured exec's end-of-run usage takes the CPU time, the peak memory and
    /// the peak process count of its terminal sample, not a second read of the cgroup; a sample
    /// that failed falls back to reading each on its own. Neither sets the wall time.
    #[test]
    fn a_measured_end_of_run_takes_the_usage_of_its_terminal_sample() {
        let directory = tempfile::tempdir().unwrap();
        let cgroup = counter_cgroup(directory.path(), "cpu memory pids");
        let mut usage = cgroup
            .resource_usage(true, Instant::now())
            .expect("usage is observed");
        usage.cpu_time_us = 7;
        usage.memory_peak_bytes = 8;
        usage.processes_peak = 9;
        usage.wall_time_us = 10;
        assert_eq!(
            cgroup.end_of_run(Some(&Ok(usage))).usage,
            crate::confinement::RunUsage {
                wall_time_us: None,
                cpu_time_us: Some(7),
                memory_peak_bytes: Some(8),
                processes_peak: Some(9),
            }
        );
        let failed = Err(crate::DriverError::failed(
            "exec.metrics-read-failed",
            "gone",
        ));
        let read = cgroup.end_of_run(Some(&failed)).usage;
        assert_eq!(read.cpu_time_us, Some(500));
        assert_eq!(read.memory_peak_bytes, Some(2048));
        assert_eq!(read.processes_peak, Some(3));
        std::fs::remove_file(directory.path().join("pids.peak")).unwrap();
        assert_eq!(cgroup.end_of_run(Some(&failed)).usage.processes_peak, None);
    }

    /// Design 36 D32: the wall time runs from the start to the leader's exit, in microseconds,
    /// and an exit instant that is not after the start is zero, never a wrapped value.
    #[test]
    fn the_wall_time_runs_from_the_start_to_the_leaders_exit() {
        let started = Instant::now();
        let exited = started + Duration::from_micros(1_500_250);
        assert_eq!(super::wall_time_us(started, exited), 1_500_250);
        assert_eq!(super::wall_time_us(exited, started), 0);
        assert_eq!(super::wall_time_us(started, started), 0);
    }

    /// Design 36 D13: the count of a running exec is read from its cgroup at the moment it is
    /// asked for; a counter that cannot be read, a cgroup that is gone and an exec that is not
    /// tracked are `None`, and none of them is an error.
    #[test]
    fn a_running_execs_refused_creations_are_read_at_that_moment_and_absent_where_unreadable() {
        let root = tempfile::tempdir().unwrap();
        let mut config = HostConfig::minimum(root.path().join("workspaces"));
        let cgroup_root = root.path().join("cgroups");
        std::fs::create_dir(&cgroup_root).expect("cgroup root");
        let cgroup = cgroup_root.join("substrate-ex_count");
        config.cgroup_root = Some(cgroup_root);
        let runtime = ProcessRuntime::new(config, unproven_capability()).expect("runtime");
        // Made after the runtime's construction, which reconciles what it finds under its root.
        std::fs::create_dir(&cgroup).expect("cgroup");
        std::fs::write(cgroup.join("cgroup.procs"), b"").expect("cgroup.procs");
        let mut observation = running_observation("ex_count");
        observation.cgroup = Some("substrate-ex_count".to_owned());
        runtime.executions.lock().insert(
            "ex_count".to_owned(),
            std::sync::Arc::new(Execution::new(
                observation,
                None,
                std::time::Instant::now(),
                None,
            )),
        );
        std::fs::write(cgroup.join("pids.events"), "max 0\n").expect("pids.events");
        assert_eq!(runtime.running_process_limit_hits("ex_count"), Some(0));
        std::fs::write(cgroup.join("pids.events"), "max 7\n").expect("pids.events");
        assert_eq!(runtime.running_process_limit_hits("ex_count"), Some(7));
        std::fs::remove_file(cgroup.join("pids.events")).expect("removed");
        assert_eq!(runtime.running_process_limit_hits("ex_count"), None);
        std::fs::remove_dir_all(&cgroup).expect("cgroup removed");
        assert_eq!(runtime.running_process_limit_hits("ex_count"), None);
        assert_eq!(runtime.running_process_limit_hits("ex_untracked"), None);
    }

    /// ADR 0032: with the io controller the record is unchanged from 0.17.0.
    #[test]
    fn usage_with_the_io_controller_reports_block_io_counters() {
        let directory = tempfile::tempdir().unwrap();
        let cgroup = counter_cgroup(directory.path(), "cpu io memory pids");
        std::fs::write(
            directory.path().join("io.stat"),
            "8:0 rbytes=4096 wbytes=8192 rios=1 wios=2 dbytes=0 dios=0\n\
             259:0 rbytes=1 wbytes=2 rios=1 wios=1 dbytes=0 dios=0\n",
        )
        .unwrap();
        let record = serde_json::to_value(
            cgroup
                .resource_usage(true, Instant::now())
                .expect("usage is observed"),
        )
        .unwrap();
        assert_eq!(record["io_read_bytes"], 4097);
        assert_eq!(record["io_write_bytes"], 8194);
    }

    /// A listed io controller whose `io.stat` cannot be read is a named failure, never a silent
    /// absence (invariant 3).
    #[test]
    fn a_listed_io_controller_without_io_stat_is_a_named_failure() {
        let directory = tempfile::tempdir().unwrap();
        let cgroup = counter_cgroup(directory.path(), "cpu io memory pids");
        let error = cgroup
            .resource_usage(true, Instant::now())
            .expect_err("a missing io.stat under a listed controller is refused");
        assert_eq!(error.code, "exec.metrics-read-failed");
    }

    /// `ProcessCgroup::create`'s quota on `main` before the ceiling was configurable, verbatim.
    fn one_core_quota_on_main(cpu_millis: u64, timeout_ms: u64) -> u64 {
        let period = 100_000_u64;
        cpu_millis
            .saturating_mul(period)
            .checked_div(timeout_ms)
            .unwrap_or(period)
            .clamp(1_000, period)
    }

    #[test]
    fn default_exec_cpu_ceiling_writes_exactly_the_quota_main_writes() {
        assert_eq!(HostConfig::minimum("/nonexistent").exec_cpu_cores, 1);
        for cpu_millis in [1, 9, 10, 500, 1_000, 2_000, 30_000, 86_400_000, u64::MAX] {
            for timeout_ms in [0, 1, 1_000, 2_000, 60_000, 86_400_000, u64::MAX] {
                assert_eq!(
                    exec_cpu_quota(cpu_millis, timeout_ms, 1),
                    one_core_quota_on_main(cpu_millis, timeout_ms),
                    "cpu_millis {cpu_millis}, timeout_ms {timeout_ms}"
                );
            }
        }
        // The one case the acceptance names from main: two seconds of CPU over one second of
        // wall time is still one core by default.
        assert_eq!(exec_cpu_quota(2_000, 1_000, 1), CPU_PERIOD_MICROS);
    }

    #[test]
    fn exec_declaring_exactly_n_cores_gets_n_periods_under_a_ceiling_of_n() {
        for cores in [2_u32, 4, 8] {
            let timeout_ms = 10_000;
            let cpu_millis = u64::from(cores) * timeout_ms;
            assert_eq!(
                exec_cpu_quota(cpu_millis, timeout_ms, cores),
                u64::from(cores) * 100_000,
                "{cores} cores declared under a ceiling of {cores}"
            );
        }
    }

    #[test]
    fn exec_declaring_more_than_the_ceiling_is_clamped_to_n_cores() {
        assert_eq!(exec_cpu_quota(80_000, 10_000, 4), 400_000);
        assert_eq!(exec_cpu_quota(u64::MAX, 1, 4), 400_000);
    }

    #[test]
    fn exec_declaring_less_than_the_ceiling_keeps_its_derived_quota() {
        // 1.5 cores and a quarter core under a four-core ceiling.
        assert_eq!(exec_cpu_quota(15_000, 10_000, 4), 150_000);
        assert_eq!(exec_cpu_quota(2_500, 10_000, 4), 25_000);
    }

    #[test]
    fn exec_cpu_quota_keeps_its_one_millisecond_floor_under_any_ceiling() {
        for cores in [1_u32, 2, 16] {
            assert_eq!(exec_cpu_quota(1, 86_400_000, cores), 1_000);
        }
    }

    fn running_observation(id: &str) -> ExecObservation {
        ExecObservation {
            resource: substrate_wire::Exec {
                unrecorded_output: None,
                id: id.to_owned(),
                kind: substrate_wire::ExecKind::Exec,
                workspace: "ws_test".to_owned(),
                state: substrate_wire::ExecState::Running,
                observed_at: chrono::Utc::now(),
                requested: substrate_wire::ConfinementRequest {
                    requires: None,
                    capability_snapshot: format!("sha256:{}", "7".repeat(64)),
                    network: NetworkMode::None,
                    aperture: None,
                    apertures: Vec::new(),
                    profile: SandboxProfile::Workspace,
                    required: true,
                    exec_subpaths: None,
                    exec_denied_paths: Vec::new(),
                    local_endpoint_key: None,
                },
                applied: None,
                exit: None,
                usage: None,
                lease: None,
                refusal: None,
            },
            stdout: Vec::new(),
            stderr: Vec::new(),
            stdout_truncated: false,
            stderr_truncated: false,
            stdout_kept: None,
            stderr_kept: None,
            output_complete: false,
            cgroup: None,
            leader_pid: None,
            end_of_run: None,
        }
    }

    /// Design 26 § 1 backstop: a directory removed between `check_present` and bubblewrap's
    /// `--chdir` is named on the observation, but only for bubblewrap's exact diagnostic alone on
    /// its stream after an exit of 1 that nothing else ended.
    #[test]
    fn a_chdir_failure_after_the_barrier_is_named_workdir_missing() {
        let diagnostic = b"bwrap: Can't chdir to /workspace/gone: No such file or directory\n";
        let ended = |workdir: Option<&str>, code: u8, stdout: &[u8], stderr: &[u8]| {
            let mut observation = running_observation("ex_workdir");
            observation.resource.state = ExecState::Exited;
            observation.resource.exit = Some(substrate_wire::ExecExit {
                code: Some(code),
                signal: None,
            });
            observation.resource.applied = Some(substrate_wire::AppliedConfinement {
                image: None,
                requires: None,
                writable_roots: Vec::new(),
                capability_snapshot: format!("sha256:{}", "7".repeat(64)),
                cgroup: Some("ex_workdir".to_owned()),
                filesystem: substrate_wire::AppliedFilesystem::WorkspaceReadWriteSystemReadOnly,
                network: substrate_wire::AppliedNetwork::None,
                profile: SandboxProfile::Workspace,
                workspace_access: substrate_wire::WorkspaceAccess::ReadWrite,
                capsule: None,
                read_only_roots: Vec::new(),
                read_only_files: Vec::new(),
                secret_slots: Vec::new(),
                workdir: workdir.map(str::to_owned),
                exec_subpaths: None,
                exec_denied_paths: Vec::new(),
            });
            observation.stdout = stdout.to_vec();
            observation.stderr = stderr.to_vec();
            super::record_workdir_missing(&mut observation);
            observation.resource.refusal.map(|refusal| refusal.code)
        };
        let missing = Some(substrate_wire::EXEC_WORKDIR_MISSING.to_owned());
        assert_eq!(ended(Some("/workspace/gone"), 1, b"", diagnostic), missing);
        // A terminal merges both streams into stdout, with the line discipline's `\r\n`.
        assert_eq!(
            ended(
                Some("/workspace/gone"),
                1,
                b"bwrap: Can't chdir to /workspace/gone: Not a directory\r\n",
                b""
            ),
            missing
        );
        // Anything else is the program's own exit.
        assert_eq!(ended(None, 1, b"", diagnostic), None);
        assert_eq!(ended(Some("/workspace/gone"), 2, b"", diagnostic), None);
        assert_eq!(ended(Some("/workspace/other"), 1, b"", diagnostic), None);
        assert_eq!(ended(Some("/workspace/gone"), 1, b"x", diagnostic), None);
        assert_eq!(
            ended(
                Some("/workspace/gone"),
                1,
                b"",
                b"bwrap: Can't chdir to /workspace/gone: Permission denied\n"
            ),
            None
        );
    }

    /// Six declared apertures whose host names collide in each way the generated mapping can,
    /// and the fact a verified mechanism would publish for them.
    fn listed_config() -> (HostConfig, Vec<substrate_wire::EgressApertureFact>) {
        let mut config = HostConfig::minimum("/does/not/exist");
        config.egress_apertures = [
            ("model", "model.example.invalid"),
            ("search", "search.example.invalid"),
            // The same name as `model`'s, in another case and fully qualified.
            ("mirror", "MODEL.example.invalid."),
            // The name the generated mapping already gives the first listen address.
            ("local", "localhost"),
            // Literal addresses get no mapping line, so a repeated one shadows nothing.
            ("literal_a", "192.0.2.1"),
            ("literal_b", "192.0.2.1"),
        ]
        .into_iter()
        .zip(1_u8..)
        .map(|((name, host), last)| crate::egress::EgressAperture {
            name: name.to_owned(),
            host: host.to_owned(),
            port: 443,
            pinned: std::net::SocketAddr::from(([127, 0, 0, last], 443)),
            max_bytes: None,
        })
        .collect();
        let published = config
            .egress_apertures
            .iter()
            .map(crate::egress::EgressAperture::fact)
            .collect();
        (config, published)
    }

    fn list_request(
        aperture: Option<&str>,
        apertures: &[&str],
    ) -> substrate_wire::ConfinementRequest {
        substrate_wire::ConfinementRequest {
            requires: None,
            capability_snapshot: format!("sha256:{}", "0".repeat(64)),
            network: NetworkMode::Aperture,
            aperture: aperture.map(str::to_owned),
            apertures: apertures.iter().map(|name| (*name).to_owned()).collect(),
            profile: SandboxProfile::Workspace,
            required: true,
            exec_subpaths: None,
            exec_denied_paths: Vec::new(),
            local_endpoint_key: None,
        }
    }

    fn list_refusal(
        config: &HostConfig,
        published: Option<&Vec<substrate_wire::EgressApertureFact>>,
        sandbox: &substrate_wire::ConfinementRequest,
    ) -> (crate::DriverErrorClass, &'static str, Option<String>) {
        let error =
            ProcessRuntime::admit_egress_aperture(config, published, sandbox).expect_err("refused");
        (error.class, error.code, error.address)
    }

    /// `listed_config` with a local endpoint `agent` on port 7000 beside the TCP apertures, and
    /// the fact as a host whose local mechanism was proved, or not, publishes it.
    fn local_config(
        directory: &std::path::Path,
        local_proved: bool,
    ) -> (HostConfig, Vec<substrate_wire::EgressApertureFact>) {
        let (mut config, _) = listed_config();
        std::fs::set_permissions(
            directory,
            <std::fs::Permissions as std::os::unix::fs::PermissionsExt>::from_mode(0o700),
        )
        .expect("mode");
        config.local_endpoints =
            vec![crate::LocalEndpoint::open("agent", 7000, directory).expect("declared")];
        let published = crate::egress::apertures_fact(
            &config.egress_apertures,
            true,
            &config.local_endpoints,
            local_proved,
        )
        .expect("published");
        (config, published)
    }

    /// ADR 0054 at the driver's admission: the key's shape first, then a declared local endpoint
    /// the mechanism did not prove, then a key beside no selected local endpoint; an admitted
    /// local endpoint carries the start's key, in listed order beside a TCP aperture.
    #[test]
    fn a_local_endpoint_is_admitted_by_name_and_its_key_is_held_to_its_rules() {
        let directory = tempfile::tempdir().expect("directory");
        let (config, published) = local_config(directory.path(), true);
        let with_key = |aperture: Option<&str>, apertures: &[&str], key: Option<&str>| {
            let mut request = list_request(aperture, apertures);
            request.local_endpoint_key = key.map(str::to_owned);
            if aperture.is_none() && apertures.is_empty() {
                request.network = NetworkMode::None;
            }
            request
        };
        let key_address = Some("sandbox.local_endpoint_key".to_owned());
        for key in [
            "",
            "Worker",
            "worker_1",
            "-worker",
            "a.b",
            "a/b",
            &"k".repeat(65),
        ] {
            assert_eq!(
                list_refusal(
                    &config,
                    Some(&published),
                    &with_key(Some("agent"), &[], Some(key))
                ),
                (
                    crate::DriverErrorClass::Refused,
                    "request.schema-invalid",
                    key_address.clone()
                ),
                "{key:?}"
            );
        }
        let without_endpoint = (
            crate::DriverErrorClass::Refused,
            substrate_wire::EXEC_LOCAL_ENDPOINT_KEY_WITHOUT_ENDPOINT,
            key_address.clone(),
        );
        assert_eq!(
            list_refusal(
                &config,
                Some(&published),
                &with_key(None, &[], Some("worker-1"))
            ),
            without_endpoint
        );
        assert_eq!(
            list_refusal(
                &config,
                Some(&published),
                &with_key(Some("model"), &[], Some("worker-1"))
            ),
            without_endpoint
        );

        let (unproved, tcp_only) = local_config(directory.path(), false);
        assert_eq!(
            list_refusal(
                &unproved,
                Some(&tcp_only),
                &with_key(Some("agent"), &[], None)
            ),
            (
                crate::DriverErrorClass::Unserved,
                substrate_wire::EXEC_LOCAL_ENDPOINTS_UNSERVED,
                Some("sandbox.network.aperture".to_owned())
            )
        );
        // Named before the apertures fact is read, so a host with no fact at all says the same.
        assert_eq!(
            list_refusal(&unproved, None, &with_key(None, &["model", "agent"], None)),
            (
                crate::DriverErrorClass::Unserved,
                substrate_wire::EXEC_LOCAL_ENDPOINTS_UNSERVED,
                Some("sandbox.apertures".to_owned())
            )
        );

        let selected = ProcessRuntime::admit_egress_aperture(
            &config,
            Some(&published),
            &with_key(None, &["model", "agent"], Some("worker-1")),
        )
        .expect("admitted");
        let names: Vec<&str> = selected.iter().map(|one| one.name.as_str()).collect();
        assert_eq!(names, ["model", "agent"]);
        assert_eq!(selected[0].local_socket("ex_run"), None);
        assert_eq!(selected[1].local_socket("ex_run"), Some("worker-1"));
        let selected = ProcessRuntime::admit_egress_aperture(
            &config,
            Some(&published),
            &with_key(Some("agent"), &[], None),
        )
        .expect("admitted");
        assert_eq!(
            selected[0].local_socket("ex_run"),
            Some("ex_run"),
            "a start without a key relays to the socket named by its run id"
        );
    }

    /// ADR 0054 decision 6: one live run holds a socket name per local endpoint, and a second
    /// claim of it is `exec.local-endpoint-key-in-use` (409, `conflict`) at the key's address;
    /// the name is free again once the first run's claims are dropped.
    #[test]
    fn a_key_held_by_a_live_run_is_refused_until_that_run_ends() {
        let root = tempfile::tempdir().expect("root");
        let directory = tempfile::tempdir().expect("directory");
        let (config, published) = local_config(directory.path(), true);
        let mut runtime_config = HostConfig::minimum(root.path());
        runtime_config.local_endpoints = config.local_endpoints.clone();
        runtime_config.egress_apertures = config.egress_apertures.clone();
        let runtime = ProcessRuntime::new(runtime_config, confined_exec_capability("sha256:0"))
            .expect("runtime");
        let mut request = list_request(Some("agent"), &[]);
        request.local_endpoint_key = Some("worker-1".to_owned());
        let keyed = ProcessRuntime::admit_egress_aperture(&config, Some(&published), &request)
            .expect("admitted");
        let first = runtime
            .claim_local_endpoints("ex_first", &keyed)
            .expect("a free key is claimed");
        assert_eq!(first.len(), 1);
        let refusal = runtime
            .claim_local_endpoints("ex_second", &keyed)
            .expect_err("a held key is refused");
        assert_eq!(
            (refusal.class, refusal.code, refusal.address.as_deref()),
            (
                crate::DriverErrorClass::Conflict,
                substrate_wire::EXEC_LOCAL_ENDPOINT_KEY_IN_USE,
                Some("sandbox.local_endpoint_key")
            )
        );
        let keyless = ProcessRuntime::admit_egress_aperture(
            &config,
            Some(&published),
            &list_request(Some("agent"), &[]),
        )
        .expect("admitted");
        let by_id = runtime
            .claim_local_endpoints("ex_second", &keyless)
            .expect("a run id is its own socket name");
        drop(first);
        let again = runtime
            .claim_local_endpoints("ex_third", &keyed)
            .expect("the key is free once the first run's claims are dropped");
        drop((by_id, again));
    }

    /// Design 26 § 2 at the driver: a list is held to its shape and each name to its declaration,
    /// in the daemon's order and at its addresses.
    #[test]
    fn an_aperture_list_is_held_to_its_shape_and_declarations() {
        let (config, published) = listed_config();
        let refusal =
            |published: Option<&Vec<_>>, sandbox| list_refusal(&config, published, &sandbox);
        let request = list_request;
        let at = |address: &str| Some(address.to_owned());
        let refused = crate::DriverErrorClass::Refused;
        let unserved = crate::DriverErrorClass::Unserved;
        // One name past the wire bound, whatever the bound is: the length rule comes before
        // the declaration rule, so the names past the two declared ones need no declaration.
        let too_many: Vec<String> = ["model".to_owned(), "search".to_owned()]
            .into_iter()
            .chain((0..).map(|index| format!("extra{index}")))
            .take(substrate_wire::MAX_EGRESS_APERTURES as usize + 1)
            .collect();
        let too_many: Vec<&str> = too_many.iter().map(String::as_str).collect();
        for (aperture, apertures, code) in [
            (None, &["model"][..], "exec.apertures-too-few"),
            (None, &too_many[..], "exec.apertures-too-many"),
            (None, &["model", "model"][..], "exec.aperture-listed-twice"),
            (
                Some("model"),
                &["model", "search"][..],
                "exec.aperture-mode-mismatch",
            ),
            (
                None,
                &["model", "10.0.0.1:443"][..],
                "exec.aperture-destination-in-request",
            ),
        ] {
            assert_eq!(
                refusal(Some(&published), request(aperture, apertures)),
                (refused, code, at("sandbox.apertures")),
                "{apertures:?}"
            );
        }
        assert_eq!(
            refusal(None, request(None, &["model", "search"])),
            (
                unserved,
                "exec.egress-apertures-unserved",
                at("exec.network-aperture")
            )
        );
        assert_eq!(
            refusal(Some(&published), request(None, &["model", "other"])),
            (
                unserved,
                "exec.aperture-undeclared",
                at("exec.network-aperture")
            )
        );
    }

    /// Design 26 § 2 at the driver: a list is held to the host names the generated mapping gives
    /// each aperture; a valid list selects every listed aperture, in list order.
    #[test]
    fn an_aperture_list_selects_every_listed_aperture_in_list_order() {
        let (config, published) = listed_config();
        let request = list_request;
        // Two lines for one name in the generated mapping reach only the first, so the second
        // aperture would be unreachable by its name, or reach the first one's destination.
        for apertures in [&["model", "mirror"][..], &["model", "local"][..]] {
            assert_eq!(
                list_refusal(&config, Some(&published), &request(None, apertures)),
                (
                    crate::DriverErrorClass::Refused,
                    substrate_wire::EXEC_APERTURE_HOST_LISTED_TWICE,
                    Some("sandbox.apertures".to_owned())
                ),
                "{apertures:?}"
            );
        }
        let selected = |sandbox: &substrate_wire::ConfinementRequest| -> Vec<String> {
            ProcessRuntime::select_apertures(&config, Some(&published), sandbox, None)
                .expect("admissible")
                .into_iter()
                .map(|aperture| aperture.name)
                .collect()
        };
        for apertures in [
            &["model", "search"][..],
            &["search", "model"][..],
            &["model", "search", "literal_a", "literal_b"][..],
            // `localhost` first is the address the mapping already gives it.
            &["local", "model"][..],
        ] {
            assert_eq!(
                selected(&request(None, apertures)),
                apertures,
                "a valid list is not selected whole and in order"
            );
        }
        // One aperture is unchanged by the list.
        assert_eq!(selected(&request(Some("search"), &[])), ["search"]);
    }

    /// A listed set that names nothing selects nothing, and a start that asked for network
    /// `aperture` would then run with no network and nothing refusing it; so it is refused by the
    /// list's own code wherever the set reaches selection, not only by the wire's admission.
    #[test]
    fn an_empty_listed_set_is_refused_rather_than_run_without_network() {
        let mut config = HostConfig::minimum("/does/not/exist");
        config.egress_apertures = vec![crate::egress::EgressAperture {
            name: "model".to_owned(),
            host: "model.example.invalid".to_owned(),
            port: 443,
            pinned: std::net::SocketAddr::from(([127, 0, 0, 1], 9)),
            max_bytes: None,
        }];
        let published = crate::egress::egress_apertures_fact(&config.egress_apertures, true)
            .expect("a verified mechanism publishes");
        let sandbox = substrate_wire::ConfinementRequest {
            requires: None,
            capability_snapshot: format!("sha256:{}", "7".repeat(64)),
            network: NetworkMode::Aperture,
            aperture: Some("model".to_owned()),
            apertures: Vec::new(),
            profile: SandboxProfile::Workspace,
            required: true,
            exec_subpaths: None,
            exec_denied_paths: Vec::new(),
            local_endpoint_key: None,
        };
        let error =
            ProcessRuntime::select_apertures(&config, Some(&published), &sandbox, Some(&[]))
                .expect_err("an empty listed set is refused");
        assert_eq!(
            (error.class, error.code, error.address.as_deref()),
            (
                crate::DriverErrorClass::Refused,
                substrate_wire::EXEC_APERTURES_TOO_FEW,
                Some("sandbox.apertures")
            )
        );
    }

    #[test]
    fn secret_shaped_environment_names_are_never_admitted() {
        for name in [
            "AUTHORIZATION",
            "MY_TOKEN",
            "DATABASE_PASSWORD",
            "HTTP_PROXY",
            "CREDENTIAL_FILE",
        ] {
            assert!(crate::environment::is_secretish_name(name), "{name}");
        }
        assert!(!crate::environment::is_secretish_name("VECTOR_VISIBLE"));
    }

    #[test]
    fn scoped_workspace_access_refuses_absence_files_and_symlinks() {
        let root = tempfile::tempdir().expect("workspace");
        std::fs::create_dir(root.path().join("allowed")).expect("allowed");
        std::fs::write(root.path().join("file"), b"not a directory").expect("file");
        symlink(root.path().join("allowed"), root.path().join("link")).expect("symlink");

        let scoped = |path: &str| substrate_wire::WorkspaceAccess::Scoped {
            writable_subtrees: vec![path.to_owned()],
        };
        let pinned = crate::fs::pin_workspace_directory(root.path()).expect("pinned");
        ProcessRuntime::admit_workspace_access(&scoped("allowed"), Some(true))
            .expect("shape admitted");
        ProcessRuntime::admit_writable_subtrees(&pinned, &scoped("allowed"))
            .expect("real directory admitted");
        for (path, code) in [
            ("missing", substrate_wire::EXEC_WORKSPACE_SUBTREE_ABSENT),
            ("file", substrate_wire::EXEC_WORKSPACE_SUBTREE_NOT_DIRECTORY),
            ("link", substrate_wire::EXEC_WORKSPACE_SUBTREE_SYMLINK),
        ] {
            let error = ProcessRuntime::admit_writable_subtrees(&pinned, &scoped(path))
                .expect_err("refused");
            assert_eq!(error.code, code);
        }
    }

    #[test]
    fn narrower_workspace_access_never_degrades_when_the_fact_is_absent() {
        let error = ProcessRuntime::admit_workspace_access(
            &substrate_wire::WorkspaceAccess::ReadOnly,
            None,
        )
        .expect_err("unserved");
        assert_eq!(
            error.code,
            substrate_wire::EXEC_WORKSPACE_SCOPED_WRITE_UNSERVED
        );
    }

    #[test]
    fn capsule_materialization_verifies_bytes_and_cleans_private_directory() {
        let root = tempfile::tempdir().expect("root");
        let mut config = HostConfig::minimum(root.path().join("workspaces"));
        let cgroup_root = root.path().join("cgroups");
        std::fs::create_dir(&cgroup_root).expect("cgroup root");
        config.cgroup_root = Some(cgroup_root);
        std::fs::create_dir_all(&config.capsule_root).expect("capsule root");
        let capability = CapabilitySnapshot {
            snapshot: format!("sha256:{}", "7".repeat(64)),
            driver: HostDriverKind::Host,
            driver_version: "test".to_owned(),
            config_generation: 1,
            probed_at: chrono::Utc::now(),
            valid_until: None,
            facts: CapabilityFacts::default(),
            withheld: Vec::new(),
        };
        let runtime = ProcessRuntime::new(config.clone(), capability).expect("runtime");
        let bytes = b"#!/bin/sh\nprintf capsule";
        let file = ExecutionCapsuleFile {
            path: "bin/harness".to_owned(),
            role: ExecutionCapsuleFileRole::Runtime,
            executable: true,
            sha256: hex::encode(Sha256::digest(bytes)),
            content: Base64Content {
                encoding: Base64Encoding::Base64,
                data: base64::engine::general_purpose::STANDARD.encode(bytes),
            },
        };
        let manifest_sha256 =
            canonical_execution_capsule_hash("bin/harness", std::slice::from_ref(&file))
                .expect("manifest");
        let mut capsule = ExecutionCapsuleInput {
            manifest_sha256,
            entrypoint: "bin/harness".to_owned(),
            files: vec![file],
        };
        let prepared = runtime
            .prepare_capsule(Some(&capsule))
            .expect("materializes")
            .expect("present");
        assert_eq!(
            std::fs::read(prepared.directory.path().join("bin/harness")).expect("read"),
            bytes
        );
        assert_eq!(prepared.applied.mount, "/runtime");
        prepared.directory.close().expect("cleanup");
        assert_eq!(
            std::fs::read_dir(&config.capsule_root)
                .expect("list capsule root")
                .count(),
            0
        );

        capsule.files[0].content.data = "dGFtcGVyZWQ=".to_owned();
        let error = runtime
            .prepare_capsule(Some(&capsule))
            .err()
            .expect("tamper refuses");
        assert_eq!(error.code, "capsule.invalid");
        assert_eq!(
            std::fs::read_dir(&config.capsule_root)
                .expect("list capsule root")
                .count(),
            0
        );
    }

    #[test]
    fn startup_reconciles_only_private_stale_capsule_directories() {
        let root = tempfile::tempdir().expect("root");
        let mut config = HostConfig::minimum(root.path().join("workspaces"));
        let cgroup_root = root.path().join("cgroups");
        std::fs::create_dir(&cgroup_root).expect("cgroup root");
        config.cgroup_root = Some(cgroup_root);
        std::fs::create_dir_all(config.capsule_root.join("capsule-crashed"))
            .expect("stale capsule");
        std::fs::write(
            config.capsule_root.join("capsule-crashed/bin"),
            b"stale runtime",
        )
        .expect("stale bytes");
        std::fs::create_dir_all(config.aperture_root.join("aperture-crashed"))
            .expect("stale aperture");
        std::fs::write(
            config.aperture_root.join("aperture-crashed/hosts"),
            b"stale generated mapping",
        )
        .expect("stale generated bytes");
        let capability = CapabilitySnapshot {
            snapshot: format!("sha256:{}", "7".repeat(64)),
            driver: HostDriverKind::Host,
            driver_version: "test".to_owned(),
            config_generation: 1,
            probed_at: chrono::Utc::now(),
            valid_until: None,
            facts: CapabilityFacts::default(),
            withheld: Vec::new(),
        };
        ProcessRuntime::new(config.clone(), capability.clone()).expect("reconciles stale capsule");
        assert_eq!(
            std::fs::read_dir(&config.capsule_root)
                .expect("list capsule root")
                .count(),
            0
        );
        assert_eq!(
            std::fs::read_dir(&config.aperture_root)
                .expect("list aperture root")
                .count(),
            0
        );

        let outside = root.path().join("outside");
        std::fs::create_dir(&outside).expect("outside");
        std::fs::write(outside.join("keep"), b"operator data").expect("outside marker");
        symlink(&outside, config.capsule_root.join("capsule-symlink"))
            .expect("malicious stale link");
        let error = ProcessRuntime::new(config.clone(), capability.clone())
            .err()
            .expect("symlink refuses");
        assert_eq!(error.code, "capsule.reconcile-invalid");
        assert_eq!(
            std::fs::read(outside.join("keep")).expect("outside retained"),
            b"operator data"
        );

        std::fs::remove_file(config.capsule_root.join("capsule-symlink"))
            .expect("remove test symlink");
        symlink(&outside, config.aperture_root.join("aperture-symlink"))
            .expect("malicious stale aperture link");
        let error = ProcessRuntime::new(config.clone(), capability.clone())
            .err()
            .expect("aperture symlink refuses");
        assert_eq!(error.code, "aperture.reconcile-invalid");
        assert_eq!(
            std::fs::read(outside.join("keep")).expect("outside retained"),
            b"operator data"
        );
        std::fs::remove_file(config.aperture_root.join("aperture-symlink"))
            .expect("remove test aperture symlink");
        std::fs::create_dir(config.capsule_root.join("capsule-unproven"))
            .expect("unproven capsule");
        config.cgroup_root = None;
        let error = ProcessRuntime::new(
            config,
            CapabilitySnapshot {
                snapshot: format!("sha256:{}", "7".repeat(64)),
                driver: HostDriverKind::Host,
                driver_version: "test".to_owned(),
                config_generation: 1,
                probed_at: chrono::Utc::now(),
                valid_until: None,
                facts: CapabilityFacts::default(),
                withheld: Vec::new(),
            },
        )
        .err()
        .expect("unproven tree state refuses stale cleanup");
        assert_eq!(error.code, "capsule.reconcile-unproven");
    }

    #[tokio::test]
    async fn stale_snapshot_refuses_before_backend_access() {
        let config = HostConfig::minimum("/does/not/exist");
        let capability = CapabilitySnapshot {
            snapshot: format!("sha256:{}", "7".repeat(64)),
            driver: HostDriverKind::Host,
            driver_version: "test".to_owned(),
            config_generation: 7,
            probed_at: chrono::Utc::now(),
            valid_until: None,
            facts: CapabilityFacts {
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
                exec_output_limit_bytes: Some(65_536),
                ..CapabilityFacts::default()
            },
            withheld: Vec::new(),
        };
        let runtime = ProcessRuntime::new(config, capability).expect("runtime");
        let input = ExecStartInput {
            image: None,
            writable_roots: Vec::new(),
            read_only_roots: Vec::new(),
            read_only_files: Vec::new(),
            secret_slots: Vec::new(),
            workspace: "ws_test".to_owned(),
            argv: vec!["/usr/bin/true".to_owned()],
            env: ExecEnvironment {
                allow: vec![],
                set: BTreeMap::new(),
            },
            sandbox: substrate_wire::ConfinementRequest {
                requires: None,
                capability_snapshot: format!("sha256:{}", "8".repeat(64)),
                network: NetworkMode::None,
                aperture: None,
                apertures: Vec::new(),
                profile: SandboxProfile::Workspace,
                required: true,
                exec_subpaths: None,
                exec_denied_paths: Vec::new(),
                local_endpoint_key: None,
            },
            limits: ExecLimits {
                timeout_ms: 5_000,
                output_bytes: 65_536,
                processes: 16,
                memory_bytes: 67_108_864,
                cpu_millis: 1_000,
            },
            wait: false,
            workspace_access: substrate_wire::WorkspaceAccess::ReadWrite,
            scratch: None,
            measurements: std::collections::BTreeSet::new(),
            capsule: None,
            lease_ttl_ms: None,
            workdir: None,
        };
        let DispatchOutcome::NotDispatched(error) = runtime
            .start("ex_test", std::path::Path::new("/does/not/exist"), &input)
            .await
        else {
            panic!("stale snapshot must refuse before dispatch");
        };
        assert_eq!(error.code, "exec.capability-stale");
    }

    /// Design 30 § 4.4 at the driver: the applied record echoes `sandbox.requires`, so a start
    /// that reaches the driver without the daemon is refused by the same rule, by name, before
    /// anything is touched; one that names no requirement goes on to the workspace as before.
    #[tokio::test]
    async fn the_driver_refuses_a_requirement_its_snapshot_does_not_state() {
        let snapshot = format!("sha256:{}", "7".repeat(64));
        let capability = CapabilitySnapshot {
            snapshot: snapshot.clone(),
            driver: HostDriverKind::Host,
            driver_version: "test".to_owned(),
            config_generation: 7,
            probed_at: chrono::Utc::now(),
            valid_until: None,
            facts: CapabilityFacts {
                confinement_family_workspace: Some(true),
                confinement_family_audit: Some(true),
                ..CapabilityFacts::default()
            },
            withheld: Vec::new(),
        };
        let runtime = ProcessRuntime::new(HostConfig::minimum("/does/not/exist"), capability)
            .expect("runtime");
        let start = |requires: serde_json::Value| {
            let mut sandbox = serde_json::json!({
                "require": true,
                "profile": "workspace",
                "network": "none",
                "capability_snapshot": snapshot,
            });
            if !requires.is_null() {
                sandbox["requires"] = requires;
            }
            serde_json::from_value::<ExecStartInput>(serde_json::json!({
                "workspace": "ws_test",
                "argv": ["/usr/bin/true"],
                "env": {"allow": [], "set": {}},
                "sandbox": sandbox,
                "limits": {
                    "timeout_ms": 5_000,
                    "output_bytes": 65_536,
                    "processes": 16,
                    "memory_bytes": 67_108_864,
                    "cpu_millis": 1_000,
                },
                "wait": false,
            }))
            .expect("start input")
        };
        for (requires, code, address) in [
            (
                serde_json::json!({"families": ["workspace", "network-ingress"]}),
                substrate_wire::CONFINEMENT_FAMILY_UNSERVED,
                "sandbox.requires.families",
            ),
            (
                serde_json::json!({"families": ["audit"], "facts": ["whole-tree-kill"]}),
                substrate_wire::CONFINEMENT_FACT_UNSERVED,
                "sandbox.requires.facts",
            ),
            (
                serde_json::json!({"families": []}),
                "request.schema-invalid",
                "sandbox.requires",
            ),
        ] {
            let DispatchOutcome::NotDispatched(error) = runtime
                .start(
                    "ex_test",
                    std::path::Path::new("/does/not/exist"),
                    &start(requires),
                )
                .await
            else {
                panic!("an unmet requirement must refuse before dispatch");
            };
            assert_eq!(
                (error.code, error.address.as_deref()),
                (code, Some(address))
            );
        }
        for requires in [
            serde_json::Value::Null,
            serde_json::json!({"families": ["workspace", "audit"]}),
        ] {
            let DispatchOutcome::NotDispatched(error) = runtime
                .start(
                    "ex_test",
                    std::path::Path::new("/does/not/exist"),
                    &start(requires),
                )
                .await
            else {
                panic!("a missing workspace must refuse before dispatch");
            };
            assert!(
                !error.code.starts_with("confinement.") && error.code != "request.schema-invalid",
                "{error:?}"
            );
        }
    }

    /// Runs `action` and returns its result with the number of times the kernel reported `path`
    /// opened meanwhile. `inotify` observes every open of the inode from any code path, so the
    /// count needs no hook in the code under test.
    fn opens_of<T>(path: &std::path::Path, action: impl FnOnce() -> T) -> (T, usize) {
        use std::os::unix::ffi::OsStrExt as _;
        let path = std::ffi::CString::new(path.as_os_str().as_bytes()).expect("path has no NUL");
        // SAFETY: inotify_init1 takes no pointers; the returned descriptor is checked below.
        let descriptor = unsafe { libc::inotify_init1(libc::IN_NONBLOCK | libc::IN_CLOEXEC) };
        assert!(descriptor >= 0, "inotify_init1 failed");
        // SAFETY: `descriptor` is a live inotify descriptor and `path` a NUL-terminated string.
        let watch = unsafe { libc::inotify_add_watch(descriptor, path.as_ptr(), libc::IN_OPEN) };
        assert!(watch >= 0, "inotify_add_watch failed");
        let result = action();
        let mut opens = 0;
        let mut buffer = [0_u8; 4096];
        loop {
            // SAFETY: `buffer` is writable for its whole length.
            let read = unsafe {
                libc::read(
                    descriptor,
                    buffer.as_mut_ptr().cast::<libc::c_void>(),
                    buffer.len(),
                )
            };
            let Ok(read) = usize::try_from(read) else {
                break;
            };
            let mut offset = 0;
            let header = std::mem::size_of::<libc::inotify_event>();
            while offset + header <= read {
                // SAFETY: the kernel wrote a whole event header at `offset`; read_unaligned
                // copies it out without assuming the byte buffer's alignment.
                let event = unsafe {
                    std::ptr::read_unaligned(
                        buffer.as_ptr().add(offset).cast::<libc::inotify_event>(),
                    )
                };
                if event.mask & libc::IN_OPEN != 0 {
                    opens += 1;
                }
                offset += header + event.len as usize;
            }
        }
        // SAFETY: `descriptor` is owned here and closed exactly once.
        unsafe { libc::close(descriptor) };
        (result, opens)
    }

    #[test]
    fn unchanged_backend_admission_does_not_open_the_binary() {
        let root = tempfile::tempdir().unwrap();
        let bubblewrap = root.path().join("bwrap");
        std::fs::write(&bubblewrap, b"probed backend").unwrap();
        let cgroup = root.path().join("cgroup");
        std::fs::create_dir(&cgroup).unwrap();
        std::fs::write(cgroup.join("cgroup.controllers"), "cpu memory pids\n").unwrap();
        let workspaces = root.path().join("workspaces");
        let workspace = workspaces.join("ws_test");
        std::fs::create_dir_all(&workspace).unwrap();
        let mut config = HostConfig::minimum(&workspaces);
        config.bubblewrap = bubblewrap.clone();
        config.cgroup_root = Some(cgroup);
        // A binary changed within a timestamp tick of the probe is never trusted by metadata.
        std::thread::sleep(crate::probe::BACKEND_STAMP_SETTLE + Duration::from_millis(100));
        let snapshot = format!("sha256:{}", "7".repeat(64));
        let capability = CapabilitySnapshot {
            snapshot: snapshot.clone(),
            driver: HostDriverKind::Host,
            driver_version: "test".to_owned(),
            config_generation: config.config_generation,
            probed_at: chrono::Utc::now(),
            valid_until: None,
            facts: CapabilityFacts {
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
                exec_output_limit_bytes: Some(65_536),
                ..CapabilityFacts::default()
            },
            withheld: Vec::new(),
        };
        let runtime = ProcessRuntime::new(config, capability).expect("runtime");
        let input = ExecStartInput {
            argv: vec!["/usr/bin/true".to_owned()],
            lease_ttl_ms: None,
            ..pty_exec_input(&snapshot)
        };

        let (admitted, opens) = opens_of(&bubblewrap, || {
            runtime.admit("ex_test", &workspace, &[], &input)
        });
        admitted.expect("an unchanged backend admits");
        assert_eq!(
            opens, 0,
            "an unchanged backend is not reopened at admission"
        );

        // Control: the same size with the modification time put back. Only the change time
        // still moves, so admission must reopen, rehash and refuse.
        let modified = std::fs::metadata(&bubblewrap).unwrap().modified().unwrap();
        std::fs::write(&bubblewrap, b"probed BACKEND").unwrap();
        assert_eq!(
            std::fs::metadata(&bubblewrap).unwrap().len(),
            b"probed backend".len() as u64
        );
        std::fs::File::options()
            .write(true)
            .open(&bubblewrap)
            .unwrap()
            .set_modified(modified)
            .unwrap();
        let (refused, opens) = opens_of(&bubblewrap, || {
            runtime.admit("ex_test", &workspace, &[], &input)
        });
        assert_eq!(
            refused.expect_err("a replaced backend refuses").code,
            "exec.capability-stale"
        );
        assert!(opens >= 1, "a changed backend is reopened and rehashed");
    }

    #[tokio::test]
    async fn raw_pipe_refuses_when_hard_confinement_is_unavailable() {
        let root = tempfile::tempdir().unwrap();
        let workspace = root.path().join("ws_test");
        std::fs::create_dir(&workspace).unwrap();
        let snapshot = format!("sha256:{}", "7".repeat(64));
        let capability = CapabilitySnapshot {
            snapshot: snapshot.clone(),
            driver: HostDriverKind::Host,
            driver_version: "test".to_owned(),
            config_generation: 7,
            probed_at: chrono::Utc::now(),
            valid_until: None,
            facts: CapabilityFacts {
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
                exec_output_limit_bytes: Some(65_536),
                ..CapabilityFacts::default()
            },
            withheld: Vec::new(),
        };
        let mut config = HostConfig::minimum(root.path());
        config.bubblewrap = std::env::current_exe().expect("test executable");
        let runtime = ProcessRuntime::new(config, capability).unwrap();
        let input = ExecStartInput {
            image: None,
            writable_roots: Vec::new(),
            read_only_roots: Vec::new(),
            read_only_files: Vec::new(),
            secret_slots: Vec::new(),
            workspace: "ws_test".to_owned(),
            argv: vec!["/usr/bin/true".to_owned()],
            env: ExecEnvironment {
                allow: vec![],
                set: BTreeMap::new(),
            },
            sandbox: substrate_wire::ConfinementRequest {
                requires: None,
                capability_snapshot: snapshot,
                network: NetworkMode::None,
                aperture: None,
                apertures: Vec::new(),
                profile: SandboxProfile::Workspace,
                required: true,
                exec_subpaths: None,
                exec_denied_paths: Vec::new(),
                local_endpoint_key: None,
            },
            limits: ExecLimits {
                timeout_ms: 5_000,
                output_bytes: 65_536,
                processes: 16,
                memory_bytes: 67_108_864,
                cpu_millis: 1_000,
            },
            wait: false,
            workspace_access: substrate_wire::WorkspaceAccess::ReadWrite,
            scratch: None,
            measurements: std::collections::BTreeSet::new(),
            capsule: None,
            lease_ttl_ms: None,
            workdir: None,
        };
        let DispatchOutcome::NotDispatched(error) = runtime
            .start_pipe(
                "ex_pipe",
                &workspace,
                &substrate_wire::PipeSessionStartInput {
                    capture: substrate_wire::CaptureMode::Recorded,
                    exec: input,
                    input_limit_bytes: 65_536,
                    frame_limit_bytes: 4_096,
                    queued_frames: 4,
                    mode: substrate_wire::SessionMode::Pipes,
                    window: None,
                },
            )
            .await
        else {
            panic!("raw pipes must not fall back to an unconfined process");
        };
        assert_eq!(error.code, "exec.sandbox-unavailable");
    }

    /// A terminal is never quietly downgraded to pipes, in either direction.
    ///
    /// Two refusals, and the ordering is the point of the first: the request with no published
    /// `sessions.pty` fact also carries **no window**, so it earns `session.window-invalid` too and
    /// the case only passes if the fact really is checked before the window shape — the order
    /// `0.10.0` states in `vectors/http/pty-session-unserved-outranks-a-missing-window.json`. The
    /// second request has the fact and a window and has lost the confinement floor, so it earns
    /// `exec.sandbox-unavailable`. Neither answer is a pipe session (design 13, invariant 3).
    #[tokio::test]
    async fn pty_session_refused_without_confinement() {
        let root = tempfile::tempdir().unwrap();
        let workspace = root.path().join("ws_test");
        std::fs::create_dir(&workspace).unwrap();
        let snapshot = format!("sha256:{}", "7".repeat(64));
        let facts = |pty: Option<bool>| CapabilityFacts {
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
            exec_output_limit_bytes: Some(65_536),
            sessions_pty: pty,
            ..CapabilityFacts::default()
        };
        for (published, window, expected) in [
            (None, None, substrate_wire::SESSION_PTY_UNSERVED),
            (
                Some(true),
                Some(substrate_wire::PtyWindow {
                    columns: 80,
                    rows: 24,
                }),
                "exec.sandbox-unavailable",
            ),
        ] {
            let capability = CapabilitySnapshot {
                snapshot: snapshot.clone(),
                driver: HostDriverKind::Host,
                driver_version: "test".to_owned(),
                config_generation: 7,
                probed_at: chrono::Utc::now(),
                valid_until: None,
                facts: facts(published),
                withheld: Vec::new(),
            };
            let mut config = HostConfig::minimum(root.path());
            config.bubblewrap = std::env::current_exe().expect("test executable");
            let runtime = ProcessRuntime::new(config, capability).unwrap();
            let DispatchOutcome::NotDispatched(error) = runtime
                .start_pipe(
                    "ex_pty",
                    &workspace,
                    &substrate_wire::PipeSessionStartInput {
                        capture: substrate_wire::CaptureMode::Recorded,
                        exec: pty_exec_input(&snapshot),
                        input_limit_bytes: 65_536,
                        frame_limit_bytes: 4_096,
                        queued_frames: 4,
                        mode: substrate_wire::SessionMode::Pty,
                        window,
                    },
                )
                .await
            else {
                panic!("a terminal must never be served as a pipe session instead");
            };
            assert_eq!(error.code, expected, "published fact: {published:?}");
        }
    }

    /// Losing the attachment kills the whole tree, not the process the client was talking to.
    ///
    /// This is `terminate_pipe_session`'s driver call — `KILL` with no grace — against a pty
    /// session whose shell has forked a child of its own. What must be true afterwards: a terminal
    /// observation of `cancelled`, an empty cgroup, and a master that reads end of file rather than
    /// a transcript that simply stops.
    ///
    /// Delegated only. Without `SUBSTRATE_VECTORS_CGROUP_ROOT` naming a cgroup v2 subtree this
    /// process is inside, the case is **absent, never reported as passed** (invariant 3).
    #[tokio::test(flavor = "multi_thread")]
    #[allow(clippy::too_many_lines)] // One delegated session lifecycle, start to terminal.
    async fn pty_session_kills_tree_on_attachment_loss() {
        let Some(delegated) = delegated_cgroup_root("attachment-loss") else {
            return;
        };
        let root = tempfile::tempdir().unwrap();
        let workspace = root.path().join("ws_test");
        std::fs::create_dir(&workspace).unwrap();
        let snapshot = format!("sha256:{}", "7".repeat(64));
        let mut config = HostConfig::minimum(root.path());
        config.cgroup_root = Some(delegated.clone());
        let capability = CapabilitySnapshot {
            snapshot: snapshot.clone(),
            driver: HostDriverKind::Host,
            driver_version: "test".to_owned(),
            config_generation: 7,
            probed_at: chrono::Utc::now(),
            valid_until: None,
            facts: CapabilityFacts {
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
                exec_output_limit_bytes: Some(65_536),
                sessions_pty: Some(true),
                ..CapabilityFacts::default()
            },
            withheld: Vec::new(),
        };
        let runtime = ProcessRuntime::new(config, capability).expect("runtime");
        let mut input = pty_exec_input(&snapshot);
        input.argv = vec![
            "/bin/sh".to_owned(),
            "-c".to_owned(),
            "sleep 300 & printf 'ready\\n'; sleep 300".to_owned(),
        ];
        input.limits.timeout_ms = 60_000;
        let observed = match runtime
            .start_pipe(
                "ex_ptykill",
                &workspace,
                &substrate_wire::PipeSessionStartInput {
                    capture: substrate_wire::CaptureMode::Recorded,
                    exec: input,
                    input_limit_bytes: 65_536,
                    frame_limit_bytes: 4_096,
                    queued_frames: 4,
                    mode: substrate_wire::SessionMode::Pty,
                    window: Some(substrate_wire::PtyWindow {
                        columns: 80,
                        rows: 24,
                    }),
                },
            )
            .await
        {
            DispatchOutcome::Observed(observed) => observed,
            DispatchOutcome::NotDispatched(error)
            | DispatchOutcome::ContainedAbsent(error)
            | DispatchOutcome::OutcomeUnknown(error) => {
                panic!(
                    "the delegated lane must dispatch a pty session: {} {}",
                    error.code, error.message
                )
            }
        };
        let cgroup = delegated.join(observed.cgroup.clone().expect("a pty session has a cgroup"));
        let mut transcript = Vec::new();
        while !transcript.windows(5).any(|window| window == b"ready") {
            let frame = runtime
                .read_pipe("ex_ptykill", Duration::from_secs(10))
                .await
                .expect("the terminal reads")
                .expect("the shell announced itself");
            transcript.extend_from_slice(&frame.bytes);
        }

        let terminal = runtime
            .signal(
                "ex_ptykill",
                &substrate_wire::ExecSignalInput {
                    signal: substrate_wire::Signal::Kill,
                    grace_ms: 0,
                },
            )
            .await
            .expect("losing the attachment terminates the session");
        assert_eq!(terminal.resource.state, ExecState::Cancelled);
        assert_eq!(
            std::fs::read_to_string(cgroup.join("cgroup.procs"))
                .unwrap_or_default()
                .trim(),
            "",
            "the whole tree is gone, not just the shell the client was talking to"
        );
        assert!(
            runtime
                .read_pipe("ex_ptykill", Duration::from_secs(5))
                .await
                .expect("the terminal reads")
                .is_none(),
            "a killed terminal reads end of file, it does not simply stop"
        );
    }

    /// A private, controller-carrying child of the delegated cgroup v2 subtree, or nothing.
    ///
    /// The daemon's own lane hands `--cgroup-root` the delegation root and lets the startup probe
    /// enable the controllers; this test constructs the runtime directly, so it does the same two
    /// writes itself. Absent when the variable is unset — the case then makes no claim at all,
    /// rather than reporting a green it did not earn (invariant 3).
    fn delegated_cgroup_root(name: &str) -> Option<std::path::PathBuf> {
        let root = std::path::PathBuf::from(std::env::var_os("SUBSTRATE_VECTORS_CGROUP_ROOT")?);
        let path = root.join(format!("host-pty-{name}"));
        if path.is_dir() {
            let _replaced = std::fs::remove_dir_all(&path);
        }
        std::fs::create_dir(&path).ok()?;
        let controllers = "+cpu +memory +pids";
        std::fs::write(root.join("cgroup.subtree_control"), controllers).ok()?;
        std::fs::write(path.join("cgroup.subtree_control"), controllers).ok()?;
        Some(path)
    }

    fn pty_exec_input(snapshot: &str) -> ExecStartInput {
        ExecStartInput {
            image: None,
            writable_roots: Vec::new(),
            read_only_roots: Vec::new(),
            read_only_files: Vec::new(),
            secret_slots: Vec::new(),
            workspace: "ws_test".to_owned(),
            argv: vec!["/bin/sh".to_owned()],
            env: ExecEnvironment {
                allow: vec![],
                set: BTreeMap::new(),
            },
            sandbox: substrate_wire::ConfinementRequest {
                requires: None,
                capability_snapshot: snapshot.to_owned(),
                network: NetworkMode::None,
                aperture: None,
                apertures: Vec::new(),
                profile: SandboxProfile::Workspace,
                required: true,
                exec_subpaths: None,
                exec_denied_paths: Vec::new(),
                local_endpoint_key: None,
            },
            limits: ExecLimits {
                timeout_ms: 5_000,
                output_bytes: 65_536,
                processes: 16,
                memory_bytes: 67_108_864,
                cpu_millis: 1_000,
            },
            wait: false,
            workspace_access: substrate_wire::WorkspaceAccess::ReadWrite,
            scratch: None,
            measurements: std::collections::BTreeSet::new(),
            capsule: None,
            lease_ttl_ms: Some(60_000),
            workdir: None,
        }
    }

    #[tokio::test]
    async fn unrecorded_drain_streams_accounts_and_never_accumulates_payload() {
        use tokio::io::AsyncWriteExt as _;
        for stream in [PipeStream::Stdout, PipeStream::Stderr] {
            let (mut writer, reader) = tokio::io::duplex(1024);
            let (sender, mut receiver) = tokio::sync::mpsc::channel(4);
            let mut observation = running_observation("ex_unrecorded");
            observation.resource.unrecorded_output =
                Some(substrate_wire::UnrecordedOutput::default());
            let execution = std::sync::Arc::new(Execution::new(
                observation,
                None,
                std::time::Instant::now(),
                None,
            ));
            let bound = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
            let drain = tokio::spawn(drain_capped(
                Some(reader),
                8,
                Retention::Head,
                Some(sender),
                stream,
                4,
                Some(std::sync::Arc::clone(&execution)),
                Some(std::sync::Arc::clone(&bound)),
                true,
            ));
            writer.write_all(b"canary-112").await.unwrap();
            drop(writer);
            let (captured, truncated, _) = drain.await.unwrap();
            let mut delivered = Vec::new();
            while let Some(frame) = receiver.recv().await {
                delivered.extend(frame.bytes);
            }
            assert_eq!(delivered, b"canary-1");
            assert!(
                captured.is_empty(),
                "even a truncation marker is not captured"
            );
            assert!(truncated);
            assert!(bound.load(std::sync::atomic::Ordering::Acquire));
            assert!(
                execution
                    .cancellation_requested
                    .load(std::sync::atomic::Ordering::Acquire)
            );
            let observation = execution.observation.lock();
            let stats = observation.resource.unrecorded_output.as_ref().unwrap();
            assert_eq!(
                stats.stdout_observed_bytes,
                if stream == PipeStream::Stdout { 10 } else { 0 }
            );
            assert_eq!(
                stats.stderr_observed_bytes,
                if stream == PipeStream::Stderr { 10 } else { 0 }
            );
            assert_eq!(stats.stdout_queued_bytes + stats.stderr_queued_bytes, 8);
            assert_eq!(stats.queue_high_water_frames, 2);
        }
    }

    #[tokio::test]
    async fn live_drain_preserves_stream_and_bounded_capture() {
        use tokio::io::AsyncWriteExt as _;

        let (mut writer, reader) = tokio::io::duplex(1024);
        let (sender, mut receiver) = tokio::sync::mpsc::channel(2);
        let drain = tokio::spawn(drain_capped(
            Some(reader),
            4,
            Retention::Head,
            Some(sender),
            PipeStream::Stdout,
            64,
            None,
            None,
            true,
        ));
        writer.write_all(b"abcdef").await.unwrap();
        drop(writer);
        let frame = receiver.recv().await.unwrap();
        assert_eq!(frame.stream, PipeStream::Stdout);
        assert_eq!(frame.bytes, b"abcd");
        assert!(receiver.recv().await.is_none());
        let (captured, truncated, _) = drain.await.unwrap();
        assert_eq!(captured, b"abcd");
        assert!(truncated);
    }

    #[tokio::test(start_paused = true)]
    async fn adversary_shared_stall_cannot_resume_sibling_stream() {
        for unrecorded in [false, true] {
            let mut observation = running_observation("ex_shared_stall");
            if unrecorded {
                observation.resource.unrecorded_output =
                    Some(substrate_wire::UnrecordedOutput::default());
            }
            let stalls_before = crate::output_stall_terminations();
            let execution = Arc::new(Execution::new(observation, None, Instant::now(), None));
            let (sender, mut receiver) = mpsc::channel(1);
            let stdout = tokio::spawn(drain_capped(
                Some(&b"aa"[..]),
                64,
                Retention::Head,
                Some(sender.clone()),
                PipeStream::Stdout,
                1,
                Some(Arc::clone(&execution)),
                None,
                true,
            ));
            tokio::task::yield_now().await;
            assert_eq!(receiver.len(), 1);
            tokio::time::advance(Duration::from_millis(100)).await;
            let stderr = tokio::spawn(drain_capped(
                Some(&b"b"[..]),
                64,
                Retention::Head,
                Some(sender),
                PipeStream::Stderr,
                1,
                Some(Arc::clone(&execution)),
                None,
                true,
            ));
            tokio::task::yield_now().await;
            assert!(
                !stderr.is_finished(),
                "sibling must be waiting on the same full queue"
            );
            tokio::time::advance(Duration::from_millis(901)).await;
            let (captured, truncated, _) = stdout.await.unwrap();
            assert!(!truncated);
            assert_eq!(
                captured,
                if unrecorded {
                    Vec::new()
                } else {
                    b"aa".to_vec()
                }
            );
            // ADR 0045: the stall is counted for the operational metric. Other cases in this process
            // may stall too, so the count only rises here.
            assert!(crate::output_stall_terminations() > stalls_before);
            assert!(execution.pipe_backpressure.load(Ordering::Acquire));
            assert!(execution.cancellation_requested.load(Ordering::Acquire));
            // An attached consumer can free capacity before the supervisor's next tick closes
            // the queue. A producer already waiting must not resume after its sibling failed.
            assert_eq!(receiver.recv().await.unwrap().bytes, b"a");
            let (captured, truncated, _) = stderr.await.unwrap();
            assert!(!truncated);
            assert_eq!(
                captured,
                if unrecorded {
                    Vec::new()
                } else {
                    b"b".to_vec()
                }
            );
            assert!(
                receiver.try_recv().is_err(),
                "terminal backpressure admitted sibling payload"
            );
            if unrecorded {
                let observation = execution.observation.lock();
                let stats = observation.resource.unrecorded_output.as_ref().unwrap();
                assert_eq!(stats.stdout_observed_bytes, 2);
                assert_eq!(stats.stderr_observed_bytes, 1);
                assert_eq!(stats.stdout_queued_bytes, 1);
                assert_eq!(stats.stderr_queued_bytes, 0);
                assert_eq!(stats.queue_high_water_frames, 1);
            }
        }
    }

    #[tokio::test]
    async fn live_queue_burst_waits_for_consumer_without_losing_bytes() {
        use tokio::io::AsyncWriteExt as _;

        for unrecorded in [false, true] {
            let payload: Vec<u8> = (0..super::PIPE_QUEUED_FRAMES + 8)
                .flat_map(|index| vec![u8::try_from(index).unwrap(); 8192])
                .collect();
            let (mut writer, reader) = tokio::io::duplex(payload.len());
            writer.write_all(&payload).await.unwrap();
            drop(writer);
            let (sender, mut receiver) = mpsc::channel(super::PIPE_QUEUED_FRAMES);
            let mut observation = running_observation("ex_burst");
            if unrecorded {
                observation.resource.unrecorded_output =
                    Some(substrate_wire::UnrecordedOutput::default());
            }
            let execution = Arc::new(Execution::new(observation, None, Instant::now(), None));
            let drain = tokio::spawn(drain_capped(
                Some(reader),
                payload.len(),
                Retention::Head,
                Some(sender),
                PipeStream::Stdout,
                super::PIPE_FRAME_BYTES,
                Some(Arc::clone(&execution)),
                None,
                true,
            ));
            tokio::time::timeout(Duration::from_secs(1), async {
                while receiver.len() != super::PIPE_QUEUED_FRAMES {
                    tokio::task::yield_now().await;
                }
            })
            .await
            .expect("burst fills the admitted queue");
            // A real consumer may be scheduled after the producer fills all slots.
            tokio::time::sleep(Duration::from_millis(20)).await;
            assert!(
                !drain.is_finished(),
                "full queue must wait for an active consumer"
            );
            assert!(!execution.pipe_backpressure.load(Ordering::Acquire));
            let mut delivered = Vec::new();
            tokio::time::timeout(Duration::from_secs(2), async {
                while let Some(frame) = receiver.recv().await {
                    assert_eq!(frame.stream, PipeStream::Stdout);
                    assert!(frame.bytes.len() <= super::PIPE_FRAME_BYTES);
                    delivered.extend(frame.bytes);
                }
            })
            .await
            .expect("consumer drains every frame");
            let (captured, truncated, _) = drain.await.unwrap();
            assert_eq!(delivered, payload);
            assert!(!truncated);
            assert!(!execution.cancellation_requested.load(Ordering::Acquire));
            if unrecorded {
                assert!(captured.is_empty());
                let observation = execution.observation.lock();
                let stats = observation.resource.unrecorded_output.as_ref().unwrap();
                assert_eq!(stats.stdout_observed_bytes, payload.len() as u64);
                assert_eq!(stats.stdout_queued_bytes, payload.len() as u64);
                assert_eq!(
                    stats.queue_high_water_frames,
                    u32::try_from(super::PIPE_QUEUED_FRAMES).unwrap()
                );
            } else {
                assert_eq!(captured, payload);
            }
        }
    }

    #[tokio::test(start_paused = true)]
    async fn stalled_live_queue_reaches_deadline_without_falsifying_durable_truncation() {
        use tokio::io::AsyncWriteExt as _;

        let (mut writer, reader) = tokio::io::duplex(1_024);
        let (sender, receiver) = tokio::sync::mpsc::channel(1);
        let execution = std::sync::Arc::new(Execution::new(
            running_observation("ex_saturated_pipe"),
            Some(PipeState {
                stdin: tokio::sync::Mutex::new(None),
                output: tokio::sync::Mutex::new(receiver),
                input_bytes: AtomicU64::new(0),
                input_limit: 1_024,
                frame_limit: 1,
                terminal: None,
            }),
            std::time::Instant::now(),
            None,
        ));
        let drain = tokio::spawn(drain_capped(
            Some(reader),
            64,
            Retention::Head,
            Some(sender),
            PipeStream::Stdout,
            1,
            Some(std::sync::Arc::clone(&execution)),
            None,
            true,
        ));
        let payload = b"queue saturation must not block timeout";
        writer.write_all(payload).await.unwrap();
        drop(writer);
        tokio::task::yield_now().await;
        assert_eq!(
            execution.pipe.as_ref().unwrap().output.lock().await.len(),
            1
        );
        let began_waiting = tokio::time::Instant::now();
        tokio::time::sleep(Duration::from_millis(200)).await;
        assert!(
            !drain.is_finished(),
            "queue must tolerate transient occupancy"
        );
        assert!(!execution.pipe_backpressure.load(Ordering::Acquire));
        let (captured, truncated, _) = tokio::time::timeout(Duration::from_secs(2), drain)
            .await
            .expect("stall deadline releases drain without a consumer")
            .unwrap();
        assert!(began_waiting.elapsed() >= super::PIPE_OUTPUT_STALL_TIMEOUT);
        assert!(
            began_waiting.elapsed() < super::PIPE_OUTPUT_STALL_TIMEOUT + Duration::from_millis(10)
        );
        assert_eq!(captured, payload);
        assert!(!truncated, "all bytes still fit the durable capture bound");
        assert!(
            execution
                .pipe_backpressure
                .load(std::sync::atomic::Ordering::Acquire)
        );
        assert!(
            execution
                .cancellation_requested
                .load(std::sync::atomic::Ordering::Acquire)
        );
        let mut observation = execution.observation.lock();
        super::record_pipe_backpressure(&mut observation, &execution);
        assert_eq!(
            observation.resource.refusal.as_ref().unwrap().code,
            substrate_wire::SESSION_OUTPUT_BACKPRESSURE
        );
    }

    #[tokio::test(start_paused = true)]
    async fn closing_live_receiver_releases_waiting_drain_before_stall_deadline() {
        use tokio::io::AsyncWriteExt as _;

        for unrecorded in [false, true] {
            let payload = b"receiver closure releases the drain";
            let (mut writer, reader) = tokio::io::duplex(1024);
            writer.write_all(payload).await.unwrap();
            drop(writer);
            let (sender, receiver) = mpsc::channel(1);
            let mut observation = running_observation("ex_closed_output");
            if unrecorded {
                observation.resource.unrecorded_output =
                    Some(substrate_wire::UnrecordedOutput::default());
            }
            let execution = Arc::new(Execution::new(
                observation,
                Some(PipeState {
                    stdin: tokio::sync::Mutex::new(None),
                    output: tokio::sync::Mutex::new(receiver),
                    input_bytes: AtomicU64::new(0),
                    input_limit: 1024,
                    frame_limit: 1,
                    terminal: None,
                }),
                Instant::now(),
                None,
            ));
            let drain = tokio::spawn(drain_capped(
                Some(reader),
                64,
                Retention::Head,
                Some(sender),
                PipeStream::Stdout,
                1,
                Some(Arc::clone(&execution)),
                None,
                true,
            ));
            tokio::task::yield_now().await;
            assert_eq!(
                execution.pipe.as_ref().unwrap().output.lock().await.len(),
                1
            );
            assert!(!drain.is_finished());
            // Signal and timeout cleanup use this exact production receiver-close operation.
            close_live_output(&execution).await;
            let (captured, truncated, _) = tokio::time::timeout(Duration::from_millis(100), drain)
                .await
                .expect("receiver close wakes pending reservation")
                .unwrap();
            assert!(!truncated);
            assert!(!execution.pipe_backpressure.load(Ordering::Acquire));
            assert_eq!(
                execution.cancellation_requested.load(Ordering::Acquire),
                unrecorded
            );
            if unrecorded {
                assert!(captured.is_empty());
                let observation = execution.observation.lock();
                let stats = observation.resource.unrecorded_output.as_ref().unwrap();
                assert_eq!(stats.stdout_observed_bytes, payload.len() as u64);
                assert_eq!(stats.stdout_queued_bytes, 1);
                assert_eq!(stats.queue_high_water_frames, 1);
            } else {
                assert_eq!(captured, payload);
            }
        }
    }

    #[test]
    fn cumulative_cpu_usage_is_read_from_the_exec_cgroup() {
        let directory = tempfile::tempdir().unwrap();
        std::fs::write(
            directory.path().join("cpu.stat"),
            "usage_usec 1234\nuser_usec 1000\nsystem_usec 234\n",
        )
        .unwrap();
        let cgroup = Cgroup {
            path: directory.path().to_path_buf(),
            name: "substrate-ex_cpu".to_owned(),
        };
        assert_eq!(cgroup.cpu_usage_micros().unwrap(), 1_234);
    }

    #[test]
    fn stale_running_acknowledgement_cannot_discard_newer_terminal_observation() {
        let capability = CapabilitySnapshot {
            snapshot: format!("sha256:{}", "7".repeat(64)),
            driver: HostDriverKind::Host,
            driver_version: "test".to_owned(),
            config_generation: 1,
            probed_at: chrono::Utc::now(),
            valid_until: None,
            facts: CapabilityFacts::default(),
            withheld: Vec::new(),
        };
        let runtime = ProcessRuntime::new(HostConfig::minimum("/does/not/exist"), capability)
            .expect("runtime");
        let mut running = running_observation("ex_ack_race");
        let execution = std::sync::Arc::new(Execution::new(
            running.clone(),
            None,
            std::time::Instant::now(),
            None,
        ));
        runtime.executions.lock().insert(
            running.resource.id.clone(),
            std::sync::Arc::clone(&execution),
        );

        let stale_running = running.clone();
        running.resource.state = substrate_wire::ExecState::Exited;
        running.resource.exit = Some(substrate_wire::ExecExit {
            code: Some(0),
            signal: None,
        });
        running.output_complete = true;
        *execution.observation.lock() = running.clone();

        runtime.acknowledge(&stale_running);
        assert_eq!(
            runtime.observe("ex_ack_race").expect("terminal retained"),
            running
        );
        runtime.acknowledge(&running);
        assert!(runtime.observe("ex_ack_race").is_err());
    }

    #[test]
    fn expired_exec_is_terminal_for_exact_acknowledgement() {
        assert!(is_terminal(ExecState::Expired));
    }

    #[tokio::test]
    async fn terminal_notify_between_state_check_and_wait_is_not_lost() {
        let mut running = running_observation("ex_notify_race");
        running.resource.exit = None;
        running.output_complete = false;
        let execution = std::sync::Arc::new(Execution::new(
            running,
            None,
            std::time::Instant::now(),
            None,
        ));
        let hook_execution = std::sync::Arc::clone(&execution);
        wait_terminal_with_hook(
            &execution,
            std::time::Duration::from_millis(100),
            move || {
                hook_execution.observation.lock().resource.state = ExecState::Exited;
                hook_execution.notify.notify_waiters();
            },
        )
        .await
        .expect("registered waiter receives the transition");
    }

    #[tokio::test]
    async fn post_spawn_failure_with_proven_empty_cgroup_is_contained_absent() {
        let child = tokio::process::Command::new("/bin/sleep")
            .arg("30")
            .spawn()
            .expect("spawn contained child");
        let cgroup = Cgroup {
            path: std::path::PathBuf::from("/does/not/exist"),
            name: "substrate-ex_contained".to_owned(),
        };
        let error = crate::DriverError::failed(
            "exec.post-spawn-failed",
            "injected failure after process spawn",
        );

        let outcome =
            contain_spawned_with_reconciliation(child, cgroup, error, |_| async { true }).await;

        let DispatchOutcome::ContainedAbsent(error) = outcome else {
            panic!("reaped child plus proven-empty cgroup must be contained absent");
        };
        assert_eq!(error.code, "exec.post-spawn-failed");
    }

    #[tokio::test]
    async fn post_spawn_failure_with_failed_cgroup_cleanup_is_outcome_unknown() {
        let child = tokio::process::Command::new("/bin/sleep")
            .arg("30")
            .spawn()
            .expect("spawn uncontained child");
        let cgroup = Cgroup {
            path: std::path::PathBuf::from("/does/not/exist"),
            name: "substrate-ex_unknown".to_owned(),
        };
        let error = crate::DriverError::failed(
            "exec.post-spawn-failed",
            "injected failure after process spawn",
        );

        let outcome =
            contain_spawned_with_reconciliation(child, cgroup, error, |_| async { false }).await;

        let DispatchOutcome::OutcomeUnknown(error) = outcome else {
            panic!("unproven cgroup cleanup must remain outcome unknown");
        };
        assert_eq!(error.code, "exec.post-spawn-failed");
    }

    fn unproven_capability() -> CapabilitySnapshot {
        CapabilitySnapshot {
            snapshot: format!("sha256:{}", "7".repeat(64)),
            driver: HostDriverKind::Host,
            driver_version: "test".to_owned(),
            config_generation: 1,
            probed_at: chrono::Utc::now(),
            valid_until: None,
            facts: CapabilityFacts::default(),
            withheld: Vec::new(),
        }
    }

    /// Exactly what `run_child` leaves tracked when `reconcile_cgroup` could not prove the cgroup
    /// empty: an `unknown` terminal observation naming the exec's own cgroup, and the flag
    /// recording that the cgroup itself, not a capsule or a counter, is what went unproven.
    fn install_terminal_unknown(
        runtime: &ProcessRuntime,
        id: &str,
        cgroup_unproven: bool,
    ) -> ExecObservation {
        let mut observation = running_observation(id);
        observation.resource.state = ExecState::Unknown;
        observation.output_complete = true;
        observation.cgroup = Some(format!("substrate-{id}"));
        let execution = std::sync::Arc::new(Execution::new(
            observation.clone(),
            None,
            std::time::Instant::now(),
            None,
        ));
        execution
            .cgroup_unproven
            .store(cgroup_unproven, std::sync::atomic::Ordering::Release);
        runtime.executions.lock().insert(id.to_owned(), execution);
        observation
    }

    /// Portable bookkeeping: acknowledging an exec whose cgroup was never proven empty does not
    /// forget the tree. The id moves into the unproven map, keeps its tracking slot and cannot be
    /// started again; an `unknown` exec whose cgroup *was* proven empty is forgotten as before.
    #[test]
    fn an_acknowledged_unproven_exec_keeps_its_cgroup_and_its_tracking_slot() {
        let root = tempfile::tempdir().unwrap();
        let runtime = ProcessRuntime::new(HostConfig::minimum(root.path()), unproven_capability())
            .expect("runtime");
        let unproven = install_terminal_unknown(&runtime, "ex_unproven", true);
        let proven = install_terminal_unknown(&runtime, "ex_proven", false);
        let superseded = install_terminal_unknown(&runtime, "ex_superseded", true);

        runtime.acknowledge(&unproven);
        runtime.acknowledge(&proven);
        runtime.discard_terminal(&superseded.resource.id);

        assert!(runtime.executions.lock().is_empty());
        let carried = runtime.unproven.lock().clone();
        assert_eq!(
            carried.get("ex_unproven").map(String::as_str),
            Some("substrate-ex_unproven"),
            "acknowledge carries the unproven cgroup forward: {carried:?}"
        );
        assert_eq!(
            carried.get("ex_superseded").map(String::as_str),
            Some("substrate-ex_superseded"),
            "discarding a superseded observation carries it forward too: {carried:?}"
        );
        assert!(
            !carried.contains_key("ex_proven"),
            "a proven-empty cgroup is not retried: {carried:?}"
        );

        let reused = super::TrackingReservation::acquire(
            std::sync::Arc::clone(&runtime.executions),
            std::sync::Arc::clone(&runtime.reservations),
            &runtime.unproven,
            "ex_unproven",
            8,
        );
        assert_eq!(
            reused.err().map(|error| error.code),
            Some("exec.already-exists"),
            "an id whose tree may still be alive is never started again"
        );
        let crowded = super::TrackingReservation::acquire(
            std::sync::Arc::clone(&runtime.executions),
            std::sync::Arc::clone(&runtime.reservations),
            &runtime.unproven,
            "ex_other",
            2,
        );
        assert_eq!(
            crowded.err().map(|error| error.code),
            Some("exec.tracking-capacity"),
            "each unproven tree holds one tracking slot, which is what bounds the map"
        );
        assert!(
            super::TrackingReservation::acquire(
                std::sync::Arc::clone(&runtime.executions),
                std::sync::Arc::clone(&runtime.reservations),
                &runtime.unproven,
                "ex_other",
                3,
            )
            .is_ok()
        );
    }

    /// Portable: only `ENOENT` on a carried cgroup's `cgroup.procs` proves its tree gone. A path
    /// that cannot be read for another reason (`ENOTDIR` here) or names something other than a
    /// regular file keeps the entry and its tracking slot for the next round.
    #[tokio::test]
    async fn only_a_missing_cgroup_procs_proves_an_unproven_tree_gone() {
        let root = tempfile::tempdir().unwrap();
        let mut config = HostConfig::minimum(root.path().join("workspaces"));
        let cgroup_root = root.path().join("cgroups");
        std::fs::create_dir(&cgroup_root).expect("cgroup root");
        config.cgroup_root = Some(cgroup_root.clone());
        let runtime = ProcessRuntime::new(config, unproven_capability()).expect("runtime");
        std::fs::write(cgroup_root.join("substrate-ex_notdir"), b"").expect("not a directory");
        std::fs::create_dir_all(cgroup_root.join("substrate-ex_odd").join("cgroup.procs"))
            .expect("cgroup.procs that is not a file");
        {
            let mut unproven = runtime.unproven.lock();
            for id in ["ex_gone", "ex_notdir", "ex_odd"] {
                unproven.insert(id.to_owned(), format!("substrate-{id}"));
            }
        }

        runtime.retry_unproven().await;

        let carried = runtime.unproven.lock().clone();
        assert!(
            !carried.contains_key("ex_gone"),
            "a cgroup whose cgroup.procs is absent is proven gone: {carried:?}"
        );
        for kept in ["ex_notdir", "ex_odd"] {
            assert_eq!(
                carried.get(kept).map(String::as_str),
                Some(format!("substrate-{kept}").as_str()),
                "{kept} is not proven gone and keeps its entry: {carried:?}"
            );
        }
        let crowded = super::TrackingReservation::acquire(
            std::sync::Arc::clone(&runtime.executions),
            std::sync::Arc::clone(&runtime.reservations),
            &runtime.unproven,
            "ex_other",
            2,
        );
        assert_eq!(
            crowded.err().map(|error| error.code),
            Some("exec.tracking-capacity"),
            "each kept entry still holds its tracking slot"
        );
    }

    /// Portable: a dispatch whose containment could not prove its cgroup empty ends
    /// `OutcomeUnknown` and never tracks the exec. Its reservation carries the group, still there,
    /// into the unproven retry before releasing the slot; a group the containment removed, or a
    /// reservation that was installed, carries nothing.
    #[test]
    fn an_uninstalled_reservation_carries_its_remaining_cgroup_into_the_unproven_retry() {
        let root = tempfile::tempdir().unwrap();
        let runtime = ProcessRuntime::new(HostConfig::minimum(root.path()), unproven_capability())
            .expect("runtime");
        let cgroups = root.path().join("cgroups");
        std::fs::create_dir_all(cgroups.join("substrate-ex_left")).expect("remaining group");
        std::fs::write(cgroups.join("substrate-ex_left").join("cgroup.procs"), b"")
            .expect("cgroup.procs");
        let reserve = |id: &str| {
            super::TrackingReservation::acquire(
                std::sync::Arc::clone(&runtime.executions),
                std::sync::Arc::clone(&runtime.reservations),
                &runtime.unproven,
                id,
                8,
            )
            .expect("reservation")
        };

        let mut left = reserve("ex_left");
        left.carry(&cgroups, "substrate-ex_left".to_owned());
        let mut removed = reserve("ex_removed");
        removed.carry(&cgroups, "substrate-ex_removed".to_owned());
        let mut installed = reserve("ex_installed");
        installed.carry(&cgroups, "substrate-ex_left".to_owned());
        let observation = running_observation("ex_installed");
        installed.install(std::sync::Arc::new(Execution::new(
            observation,
            None,
            std::time::Instant::now(),
            None,
        )));
        drop(left);
        drop(removed);

        assert!(runtime.reservations.lock().is_empty());
        let carried = runtime.unproven.lock().clone();
        assert_eq!(
            carried.into_iter().collect::<Vec<_>>(),
            vec![("ex_left".to_owned(), "substrate-ex_left".to_owned())],
            "only the uninstalled reservation whose group remains is carried"
        );
        let reused = super::TrackingReservation::acquire(
            std::sync::Arc::clone(&runtime.executions),
            std::sync::Arc::clone(&runtime.reservations),
            &runtime.unproven,
            "ex_left",
            8,
        );
        assert_eq!(
            reused.err().map(|error| error.code),
            Some("exec.already-exists"),
            "a carried id is never started again"
        );
        let crowded = super::TrackingReservation::acquire(
            std::sync::Arc::clone(&runtime.executions),
            std::sync::Arc::clone(&runtime.reservations),
            &runtime.unproven,
            "ex_other",
            2,
        );
        assert_eq!(
            crowded.err().map(|error| error.code),
            Some("exec.tracking-capacity"),
            "the carried group keeps the slot its reservation held"
        );
    }

    /// Portable: an acknowledged exec whose tree is still carried as unproven is not "not found".
    /// The daemon's recovery pass records an `unknown` exec the driver answers `NotFound` as
    /// physically absent, which releases its workspace for cleanup; that must wait until a round
    /// proves the tree gone.
    #[tokio::test]
    async fn a_carried_unproven_exec_is_not_reported_absent_until_its_tree_is_proven_gone() {
        let root = tempfile::tempdir().unwrap();
        let mut config = HostConfig::minimum(root.path().join("workspaces"));
        let cgroup_root = root.path().join("cgroups");
        std::fs::create_dir(&cgroup_root).expect("cgroup root");
        config.cgroup_root = Some(cgroup_root.clone());
        let runtime = ProcessRuntime::new(config, unproven_capability()).expect("runtime");
        let group = cgroup_root.join("substrate-ex_carried");
        std::fs::create_dir(&group).expect("group");
        std::fs::write(group.join("cgroup.procs"), b"").expect("cgroup.procs");
        let observation = install_terminal_unknown(&runtime, "ex_carried", true);
        runtime.acknowledge(&observation);

        let carried = runtime.observe("ex_carried").expect_err("untracked");
        assert_ne!(
            carried.class,
            crate::DriverErrorClass::NotFound,
            "a tree not yet proven gone is never answered as absent: {}",
            carried.code
        );
        assert_eq!(carried.code, "exec.cgroup-not-empty");

        std::fs::remove_file(group.join("cgroup.procs")).expect("the group's control file is gone");
        std::fs::remove_dir(&group).expect("the group is gone");
        runtime.retry_unproven().await;
        assert_eq!(
            runtime.observe("ex_carried").expect_err("forgotten").class,
            crate::DriverErrorClass::NotFound,
            "once a round proves the tree gone the exec is absent"
        );
    }

    /// `signal` gives a carried exec the same answer `observe` does. Lease cleanup's KILL reaches
    /// an untracked exec through `signal`, and a workspace lease ends its workspace on `NotFound`:
    /// a tree not proven gone must keep it.
    #[tokio::test]
    async fn signal_does_not_answer_absent_for_a_carried_tree_not_yet_proven_gone() {
        let root = tempfile::tempdir().unwrap();
        let mut config = HostConfig::minimum(root.path().join("workspaces"));
        let cgroup_root = root.path().join("cgroups");
        std::fs::create_dir(&cgroup_root).expect("cgroup root");
        config.cgroup_root = Some(cgroup_root.clone());
        let runtime = ProcessRuntime::new(config, unproven_capability()).expect("runtime");
        let group = cgroup_root.join("substrate-ex_signalled");
        std::fs::create_dir(&group).expect("group");
        std::fs::write(group.join("cgroup.procs"), b"").expect("cgroup.procs");
        let observation = install_terminal_unknown(&runtime, "ex_signalled", true);
        runtime.acknowledge(&observation);
        let kill = substrate_wire::ExecSignalInput {
            signal: substrate_wire::Signal::Kill,
            grace_ms: 0,
        };

        let carried = runtime
            .signal("ex_signalled", &kill)
            .await
            .expect_err("untracked");
        assert_ne!(
            carried.class,
            crate::DriverErrorClass::NotFound,
            "a tree not yet proven gone is never answered as absent: {}",
            carried.code
        );
        assert_eq!(carried.code, "exec.cgroup-not-empty");

        std::fs::remove_dir_all(&group).expect("the group is gone");
        assert_eq!(
            runtime
                .signal("ex_signalled", &kill)
                .await
                .expect_err("proven gone")
                .class,
            crate::DriverErrorClass::NotFound,
            "a signal that proves the tree gone answers absent"
        );
        assert_eq!(
            runtime
                .observe("ex_signalled")
                .expect_err("forgotten")
                .class,
            crate::DriverErrorClass::NotFound,
            "and the exec is forgotten"
        );
    }

    /// A tracked, running exec whose record names the cgroup `substrate-<id>`, and a runtime
    /// whose cgroup root is a plain directory.
    fn running_exec(root: &std::path::Path, id: &str) -> (ProcessRuntime, PathBuf, Arc<Execution>) {
        let mut config = HostConfig::minimum(root.join("workspaces"));
        let cgroup_root = root.join("cgroups");
        std::fs::create_dir(&cgroup_root).expect("cgroup root");
        config.cgroup_root = Some(cgroup_root.clone());
        let runtime = ProcessRuntime::new(config, unproven_capability()).expect("runtime");
        let mut observation = running_observation(id);
        observation.cgroup = Some(format!("substrate-{id}"));
        let execution = Arc::new(Execution::new(observation, None, Instant::now(), None));
        runtime
            .executions
            .lock()
            .insert(id.to_owned(), Arc::clone(&execution));
        (
            runtime,
            cgroup_root.join(format!("substrate-{id}")),
            execution,
        )
    }

    /// The last step of a run's end: its record turns terminal and its waiters are woken.
    fn end_exited(execution: &Execution) {
        let mut observation = execution.observation.lock();
        observation.resource.state = ExecState::Exited;
        observation.output_complete = true;
        drop(observation);
        execution.notify.notify_waiters();
    }

    /// Portable, on a paused clock. A run's cgroup is removed a moment before its record turns
    /// terminal. A signal in that moment reaches no process: it records no delivery and no
    /// cancellation, and answers with the observation the record turns to.
    #[tokio::test(start_paused = true)]
    async fn a_signal_to_a_run_whose_cgroup_is_removed_answers_with_the_runs_end() {
        for signal in [substrate_wire::Signal::Term, substrate_wire::Signal::Kill] {
            let root = tempfile::tempdir().unwrap();
            let (runtime, _group, execution) = running_exec(root.path(), "ex_ended");
            let ending = Arc::clone(&execution);
            let end = tokio::spawn(async move {
                tokio::time::sleep(Duration::from_millis(50)).await;
                end_exited(&ending);
            });

            let answered = runtime
                .signal(
                    "ex_ended",
                    &substrate_wire::ExecSignalInput {
                        signal,
                        grace_ms: 0,
                    },
                )
                .await
                .unwrap_or_else(|error| panic!("{signal:?}: {} {}", error.code, error.message));

            assert_eq!(answered.resource.state, ExecState::Exited, "{signal:?}");
            assert_eq!(*execution.delivered_signal.lock(), None, "{signal:?}");
            assert!(
                !execution
                    .cancellation_requested
                    .load(std::sync::atomic::Ordering::Acquire),
                "{signal:?}: nothing was cancelled"
            );
            end.await.expect("the end ran");
        }
    }

    /// Portable, on a paused clock. The cgroup is there for the signal and removed within the
    /// grace: the kill that follows the grace reaches no process, records no cancellation, and
    /// the signal answers with the run's end.
    #[tokio::test(start_paused = true)]
    async fn a_kill_after_the_grace_to_a_removed_cgroup_answers_with_the_runs_end() {
        let root = tempfile::tempdir().unwrap();
        let (runtime, group, execution) = running_exec(root.path(), "ex_trapped");
        std::fs::create_dir(&group).expect("group");
        std::fs::write(group.join("cgroup.procs"), b"").expect("cgroup.procs");
        let ending = Arc::clone(&execution);
        let end = tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(50)).await;
            std::fs::remove_dir_all(&group).expect("the group is removed");
            tokio::time::sleep(Duration::from_millis(100)).await;
            end_exited(&ending);
        });

        let answered = runtime
            .signal(
                "ex_trapped",
                &substrate_wire::ExecSignalInput {
                    signal: substrate_wire::Signal::Term,
                    grace_ms: 100,
                },
            )
            .await
            .unwrap_or_else(|error| panic!("{} {}", error.code, error.message));

        assert_eq!(answered.resource.state, ExecState::Exited);
        assert_eq!(
            *execution.delivered_signal.lock(),
            Some(substrate_wire::Signal::Term),
            "the signal reached the cgroup, the kill did not"
        );
        assert!(
            !execution
                .cancellation_requested
                .load(std::sync::atomic::Ordering::Acquire),
            "nothing was cancelled"
        );
        end.await.expect("the end ran");
    }

    /// Portable. Only a removed cgroup is read as nothing left to reach. A cgroup that is there
    /// and takes no kill, as on a kernel without `cgroup.kill`, fails the signal by name, at
    /// once and after the grace, and one without its `cgroup.procs` is answered as before.
    #[tokio::test(start_paused = true)]
    async fn a_kill_a_present_cgroup_does_not_take_stays_a_failure() {
        let root = tempfile::tempdir().unwrap();
        let (runtime, group, execution) = running_exec(root.path(), "ex_present");
        std::fs::create_dir(&group).expect("group");
        std::fs::write(group.join("cgroup.procs"), b"").expect("cgroup.procs");
        for signal in [substrate_wire::Signal::Kill, substrate_wire::Signal::Term] {
            let refused = runtime
                .signal(
                    "ex_present",
                    &substrate_wire::ExecSignalInput {
                        signal,
                        grace_ms: 0,
                    },
                )
                .await
                .expect_err("the kill has no file to write");
            assert_eq!(refused.code, "exec.cgroup-write-failed", "{signal:?}");
            assert!(
                !execution
                    .cancellation_requested
                    .load(std::sync::atomic::Ordering::Acquire),
                "{signal:?}: a kill that failed cancelled nothing"
            );
        }

        std::fs::remove_file(group.join("cgroup.procs")).expect("cgroup.procs is gone");
        let absent = runtime
            .signal(
                "ex_present",
                &substrate_wire::ExecSignalInput {
                    signal: substrate_wire::Signal::Kill,
                    grace_ms: 0,
                },
            )
            .await
            .expect_err("a directory without cgroup.procs is no cgroup");
        assert_eq!(absent.class, crate::DriverErrorClass::NotFound);
    }

    /// A live process in `directory`'s cgroup, reaped by its own task so its end is observable.
    fn sleeper_in(
        directory: &std::path::Path,
    ) -> tokio::task::JoinHandle<std::io::Result<std::process::ExitStatus>> {
        let mut child = tokio::process::Command::new("/bin/sleep")
            .arg("300")
            .kill_on_drop(true)
            .spawn()
            .expect("spawn sleeper");
        let pid = child.id().expect("a live sleeper has a pid");
        std::fs::write(directory.join("cgroup.procs"), pid.to_string())
            .expect("move the sleeper into the exec cgroup");
        tokio::spawn(async move { child.wait().await })
    }

    async fn assert_killed(
        sleeper: tokio::task::JoinHandle<std::io::Result<std::process::ExitStatus>>,
        what: &str,
    ) {
        use std::os::unix::process::ExitStatusExt as _;
        let status = tokio::time::timeout(Duration::from_secs(5), sleeper)
            .await
            .unwrap_or_else(|_| panic!("{what}: the leftover process is still alive"))
            .expect("reaper task")
            .expect("reap");
        assert_eq!(status.signal(), Some(libc::SIGKILL), "{what}: {status:?}");
    }

    /// The story's acceptance, against a real cgroup: a process left in an exec's cgroup after
    /// the exec was recorded `unknown` is killed without a daemon restart, by the lease cleanup's
    /// own `KILL` and by the per-round maintenance step; the observation stays `unknown`; a tree
    /// that still cannot be proven empty stays retried and keeps blocking the next start; and a
    /// cgroup the retry emptied does not block it.
    ///
    /// Delegated only. Without `SUBSTRATE_VECTORS_CGROUP_ROOT` naming a cgroup v2 subtree this
    /// process is inside, the case is **absent, never reported as passed** (invariant 3).
    #[tokio::test(flavor = "multi_thread")]
    #[allow(clippy::too_many_lines)] // One delegated lifecycle, unknown to proven gone.
    async fn an_unproven_exec_tree_is_killed_again_before_restart() {
        let Some(delegated) = delegated_cgroup_root("unproven-retry") else {
            return;
        };
        let root = tempfile::tempdir().unwrap();
        let mut config = HostConfig::minimum(root.path());
        config.cgroup_root = Some(delegated.clone());
        let runtime = ProcessRuntime::new(config.clone(), unproven_capability()).expect("runtime");
        let kill = substrate_wire::ExecSignalInput {
            signal: substrate_wire::Signal::Kill,
            grace_ms: 0,
        };
        let mut leftovers = Vec::new();
        for id in ["ex_lease", "ex_round", "ex_tracked"] {
            let cgroup = delegated.join(format!("substrate-{id}"));
            std::fs::create_dir(&cgroup).unwrap();
            leftovers.push((id, cgroup.clone(), sleeper_in(&cgroup), sleeper_in(&cgroup)));
        }
        // A cgroup whose processes the kill reaches but whose directory cannot be removed: its
        // processes sit in a group nested deeper than the removal walk descends, so after the
        // kill it holds none and still cannot be proven empty and removed. (An empty nested group
        // within the bound is removed depth-first, `nested_exec_cgroups_are_removed_depth_first`.)
        let stuck = delegated.join("substrate-ex_stuck");
        std::fs::create_dir(&stuck).unwrap();
        let mut chain = Vec::new();
        let mut pinned = stuck.clone();
        for _ in 0..=super::MAX_EXEC_CGROUP_DEPTH {
            pinned = pinned.join("n");
            std::fs::create_dir(&pinned).unwrap();
            chain.push(pinned.clone());
        }
        let stuck_sleeper = sleeper_in(&pinned);

        let lease = install_terminal_unknown(&runtime, "ex_lease", true);
        let round = install_terminal_unknown(&runtime, "ex_round", true);
        install_terminal_unknown(&runtime, "ex_tracked", true);
        let stuck_observation = install_terminal_unknown(&runtime, "ex_stuck", true);

        // Still tracked: the KILL reaches the tree and the answer stays `unknown`.
        let tracked = runtime
            .signal("ex_tracked", &kill)
            .await
            .expect("a tracked terminal exec answers with its observation");
        assert_eq!(tracked.resource.state, ExecState::Unknown);
        let stuck_answer = runtime
            .signal("ex_stuck", &kill)
            .await
            .expect("a tracked terminal exec answers with its observation");
        assert_eq!(
            stuck_answer.resource.state,
            ExecState::Unknown,
            "a tree that cannot be proven empty is never reported terminated"
        );
        assert_killed(stuck_sleeper, "ex_stuck").await;

        // `persist_completed_execs` acknowledges before lease cleanup runs.
        runtime.acknowledge(&lease);
        runtime.acknowledge(&round);
        runtime.acknowledge(&stuck_observation);

        // Lease cleanup's own KILL: the driver no longer tracks the exec and this kill proves its
        // tree gone, so the answer is `NotFound` and the daemon closes the lease as before.
        let after_lease = runtime.signal("ex_lease", &kill).await;
        assert_eq!(
            after_lease.err().map(|error| error.code),
            Some("resource.not-found")
        );
        // The named maintenance step.
        runtime.retry_unproven().await;

        for (id, cgroup, first, second) in leftovers {
            assert_killed(first, id).await;
            assert_killed(second, id).await;
            assert!(
                !cgroup.exists(),
                "{id}: a cgroup proven empty is removed, so no restart is needed for it"
            );
            assert!(!runtime.unproven.lock().contains_key(id), "{id} forgotten");
        }
        assert!(
            runtime.unproven.lock().contains_key("ex_stuck"),
            "a cgroup that could not be proven empty is retried again next round"
        );
        assert_eq!(
            ProcessRuntime::new(config.clone(), unproven_capability())
                .err()
                .map(|error| error.code),
            Some("exec.cgroup-not-empty"),
            "the startup refusal for an unproven tree is unchanged"
        );

        // Back within the bound: the round removes the rest of the chain, deepest first.
        std::fs::remove_dir(chain.last().expect("a chain")).expect("the deepest group is empty");
        runtime.retry_unproven().await;
        assert!(runtime.unproven.lock().is_empty());
        assert!(!stuck.exists());
        ProcessRuntime::new(config, unproven_capability())
            .expect("a cgroup the retry emptied does not block the next start");
        let _ = std::fs::remove_dir(&delegated);
    }

    /// The story's acceptance, against a real cgroup: groups a process outside the sandbox nests
    /// under an exec's cgroup, with members in them, do not keep the exec's cgroup or its tracking
    /// slot. One retry round kills the members, removes the nested groups deepest first and then
    /// the exec's own, and the slot is free again without a restart.
    ///
    /// Delegated only. Without `SUBSTRATE_VECTORS_CGROUP_ROOT` naming a cgroup v2 subtree this
    /// process is inside, the case is **absent, never reported as passed** (invariant 3).
    #[tokio::test(flavor = "multi_thread")]
    async fn nested_exec_cgroups_are_removed_depth_first() {
        let Some(delegated) = delegated_cgroup_root("nested-depth-first") else {
            eprintln!(
                "nested_exec_cgroups_are_removed_depth_first: absent, no delegated cgroup root"
            );
            return;
        };
        let root = tempfile::tempdir().unwrap();
        let mut config = HostConfig::minimum(root.path());
        config.cgroup_root = Some(delegated.clone());
        let runtime = ProcessRuntime::new(config.clone(), unproven_capability()).expect("runtime");
        let cgroup = delegated.join("substrate-ex_nested");
        let deep = cgroup.join("outer").join("inner");
        let beside = cgroup.join("beside");
        std::fs::create_dir(&cgroup).unwrap();
        std::fs::create_dir_all(&deep).unwrap();
        std::fs::create_dir(&beside).unwrap();
        let in_deep = sleeper_in(&deep);
        let in_beside = sleeper_in(&beside);
        let observation = install_terminal_unknown(&runtime, "ex_nested", true);
        runtime.acknowledge(&observation);
        assert_eq!(
            super::TrackingReservation::acquire(
                std::sync::Arc::clone(&runtime.executions),
                std::sync::Arc::clone(&runtime.reservations),
                &runtime.unproven,
                "ex_next",
                1,
            )
            .err()
            .map(|error| error.code),
            Some("exec.tracking-capacity"),
            "the carried tree holds its slot until it is proven gone"
        );

        runtime.retry_unproven().await;

        assert_killed(in_deep, "nested inner").await;
        assert_killed(in_beside, "nested beside").await;
        assert!(!deep.exists(), "the deepest nested group is removed");
        assert!(!beside.exists(), "a sibling nested group is removed");
        assert!(!cgroup.exists(), "the exec's own cgroup is removed");
        assert!(
            !runtime.unproven.lock().contains_key("ex_nested"),
            "a tree proven gone is forgotten"
        );
        super::TrackingReservation::acquire(
            std::sync::Arc::clone(&runtime.executions),
            std::sync::Arc::clone(&runtime.reservations),
            &runtime.unproven,
            "ex_next",
            1,
        )
        .expect("the slot is free without a restart");
        ProcessRuntime::new(config, unproven_capability())
            .expect("nothing is left to block the next start");
        let _ = std::fs::remove_dir(&delegated);
        eprintln!("nested_exec_cgroups_are_removed_depth_first: delegated case executed");
    }

    /// Portable: the removal walk descends real directories only. A symlink in an exec cgroup is
    /// never followed, so the directory it names keeps its contents; nested directories are
    /// removed deepest first.
    #[test]
    fn the_nested_cgroup_walk_never_follows_a_symlink() {
        let root = tempfile::tempdir().unwrap();
        let top = root.path().join("substrate-ex_walk");
        let elsewhere = root.path().join("elsewhere");
        std::fs::create_dir_all(top.join("a").join("b")).unwrap();
        std::fs::create_dir_all(elsewhere.join("kept")).unwrap();
        std::fs::write(top.join("cgroup.procs"), b"").unwrap();
        std::os::unix::fs::symlink(&elsewhere, top.join("link")).unwrap();
        let cgroup = Cgroup::at(top.clone(), "substrate-ex_walk".to_owned());

        // The top still holds its control files on a plain filesystem, so its own `rmdir` fails;
        // everything nested beneath it is gone, and nothing behind the symlink was touched.
        assert!(cgroup.prove_empty_and_remove().is_err());
        assert!(!top.join("a").exists(), "nested groups are removed");
        assert!(
            elsewhere.join("kept").is_dir(),
            "a symlink is never followed"
        );
    }

    /// Portable: past the depth bound the walk refuses and removes nothing, rather than looping
    /// or reporting part of the subtree as the whole.
    #[test]
    fn a_cgroup_nested_past_the_bound_is_refused_and_kept() {
        let root = tempfile::tempdir().unwrap();
        let top = root.path().join("substrate-ex_deep");
        std::fs::create_dir(&top).unwrap();
        std::fs::write(top.join("cgroup.procs"), b"").unwrap();
        let mut deepest = top.clone();
        for _ in 0..=super::MAX_EXEC_CGROUP_DEPTH {
            deepest = deepest.join("n");
        }
        std::fs::create_dir_all(&deepest).unwrap();
        let cgroup = Cgroup::at(top.clone(), "substrate-ex_deep".to_owned());

        let refused = cgroup.prove_empty_and_remove().expect_err("past the bound");
        assert_eq!(refused.code, "exec.cgroup-not-empty");
        assert!(deepest.is_dir(), "nothing is removed past the bound");
        assert!(top.join("n").is_dir(), "nor above it");
    }

    /// Portable: past the count bound the walk refuses and removes nothing.
    #[test]
    fn a_cgroup_with_more_nested_groups_than_the_bound_is_refused_and_kept() {
        let root = tempfile::tempdir().unwrap();
        let top = root.path().join("substrate-ex_wide");
        std::fs::create_dir(&top).unwrap();
        std::fs::write(top.join("cgroup.procs"), b"").unwrap();
        for index in 0..=super::MAX_EXEC_NESTED_CGROUPS {
            std::fs::create_dir(top.join(format!("g{index}"))).unwrap();
        }
        let cgroup = Cgroup::at(top.clone(), "substrate-ex_wide".to_owned());

        let refused = cgroup.prove_empty_and_remove().expect_err("past the bound");
        assert_eq!(refused.code, "exec.cgroup-not-empty");
        assert!(top.join("g0").is_dir(), "nothing is removed past the bound");
    }

    /// Portable: a member in any nested group keeps the whole subtree, nothing removed.
    #[test]
    fn a_member_in_a_nested_group_keeps_the_whole_subtree() {
        let root = tempfile::tempdir().unwrap();
        let top = root.path().join("substrate-ex_member");
        let inner = top.join("a").join("b");
        std::fs::create_dir_all(&inner).unwrap();
        std::fs::write(top.join("cgroup.procs"), b"").unwrap();
        std::fs::write(inner.join("cgroup.procs"), b"4242\n").unwrap();
        let cgroup = Cgroup::at(top.clone(), "substrate-ex_member".to_owned());

        let refused = cgroup.prove_empty_and_remove().expect_err("populated");
        assert_eq!(refused.code, "exec.cgroup-not-empty");
        assert!(inner.is_dir(), "a populated nested group is kept");
    }

    /// One admitted exec, run to its terminal observation, or a panic naming the refusal.
    ///
    /// Never a silent skip: the caller has already proved the delegated root, so a refusal here is
    /// a broken harness rather than an absent capability, and swallowing it is how a case passes
    /// without running.
    async fn waited_exec(
        runtime: &ProcessRuntime,
        workspace: &std::path::Path,
        snapshot: &str,
        id: &str,
        argv: &[&str],
    ) -> ExecObservation {
        let mut input = pty_exec_input(snapshot);
        input.argv = argv.iter().map(|part| (*part).to_owned()).collect();
        input.wait = true;
        match runtime.start(id, workspace, &input).await {
            DispatchOutcome::Observed(observed) => observed,
            DispatchOutcome::NotDispatched(error)
            | DispatchOutcome::ContainedAbsent(error)
            | DispatchOutcome::OutcomeUnknown(error) => panic!(
                "the delegated lane must dispatch {id}: {} {}",
                error.code, error.message
            ),
        }
    }

    /// The acceptance of `story:confined-processes-cannot-nest-user-namespaces`: inside an
    /// admitted exec on this host, `unshare -U` fails.
    ///
    /// Nesting a user namespace is the entry point of most unprivileged kernel privilege
    /// escalations, and `--unshare-user` alone does not close it: the child gets a fresh user
    /// namespace and full capabilities inside it, including `CAP_SYS_ADMIN` over another one it
    /// creates itself.
    ///
    /// Two execs and not one, because "the command failed" is also what an absent binary and a
    /// broken harness look like. The first proves `/usr/bin/unshare` is present inside the sandbox
    /// and runs there; the second differs from it in one argument. Only the `-U` form may fail,
    /// and it must fail with util-linux's own report of a refused `unshare(2)` rather than with
    /// bubblewrap's `execvp` failure, which is 127 and says nothing about namespaces.
    ///
    /// Delegated only. Without `SUBSTRATE_VECTORS_CGROUP_ROOT` naming a cgroup v2 subtree this
    /// process is inside, the case is **absent, never reported as passed** (invariant 3).
    #[tokio::test(flavor = "multi_thread")]
    async fn a_confined_process_cannot_nest_a_user_namespace() {
        let Some(delegated) = delegated_cgroup_root("nested-userns") else {
            return;
        };
        let root = tempfile::tempdir().unwrap();
        let workspace = root.path().join("ws_test");
        std::fs::create_dir(&workspace).unwrap();
        let snapshot = format!("sha256:{}", "7".repeat(64));
        let mut config = HostConfig::minimum(root.path());
        config.cgroup_root = Some(delegated);
        let capability = CapabilitySnapshot {
            snapshot: snapshot.clone(),
            driver: HostDriverKind::Host,
            driver_version: "test".to_owned(),
            config_generation: 7,
            probed_at: chrono::Utc::now(),
            valid_until: None,
            facts: CapabilityFacts {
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
                exec_output_limit_bytes: Some(65_536),
                ..CapabilityFacts::default()
            },
            withheld: Vec::new(),
        };
        let runtime = ProcessRuntime::new(config, capability).expect("runtime");

        let present = waited_exec(
            &runtime,
            &workspace,
            &snapshot,
            "ex_userns_present",
            &["/usr/bin/unshare", "--version"],
        )
        .await;
        assert_eq!(
            present
                .resource
                .exit
                .expect("a waited exec reports its exit")
                .code,
            Some(0),
            "the case needs /usr/bin/unshare runnable inside the sandbox: {}",
            String::from_utf8_lossy(&present.stderr)
        );

        let nested = waited_exec(
            &runtime,
            &workspace,
            &snapshot,
            "ex_userns_nested",
            &["/usr/bin/unshare", "-U", "/bin/true"],
        )
        .await;
        assert_eq!(nested.resource.state, ExecState::Exited);
        assert_eq!(
            nested
                .resource
                .exit
                .expect("a waited exec reports its exit")
                .code,
            Some(1),
            "a confined process nested a user namespace; stderr: {}",
            String::from_utf8_lossy(&nested.stderr)
        );
        assert!(
            String::from_utf8_lossy(&nested.stderr).contains("unshare failed"),
            "the refusal must come from unshare(2) itself, not from a failed exec: {}",
            String::from_utf8_lossy(&nested.stderr)
        );
    }

    /// The second acceptance of `story:aperture-state-outside-workspace-root`: a host with an
    /// aperture and an explicit `aperture_root` writes the run's generated resolution there, not
    /// into the workspace root, and the aperture exec runs as before.
    ///
    /// The generated directory lives only while the run does, so the case watches the configured
    /// root while the exec is in flight rather than inferring the location afterwards. The child
    /// reading the declared host out of its `/etc/hosts` is the proof that what was bound is what
    /// was generated beneath that root.
    ///
    /// Delegated only. Without `SUBSTRATE_VECTORS_CGROUP_ROOT` naming a cgroup v2 subtree this
    /// process is inside, the case is **absent, never reported as passed** (invariant 3).
    #[tokio::test(flavor = "multi_thread")]
    async fn an_aperture_exec_writes_its_state_beneath_the_configured_aperture_root() {
        let Some(delegated) = delegated_cgroup_root("aperture-root") else {
            return;
        };
        let root = tempfile::tempdir().unwrap();
        let workspace = root.path().join("ws_test");
        std::fs::create_dir(&workspace).unwrap();
        let destination = std::net::TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, 0))
            .expect("a pinned loopback destination");
        let pinned = destination.local_addr().expect("pinned address");
        let snapshot = format!("sha256:{}", "7".repeat(64));
        let mut config = HostConfig::minimum(root.path());
        config.cgroup_root = Some(delegated);
        config.egress_apertures = vec![crate::egress::EgressAperture {
            name: "model".to_owned(),
            host: "app.example.invalid".to_owned(),
            port: pinned.port(),
            pinned,
            max_bytes: None,
        }];
        let explicit = root.path().join("daemon-state").join("state.apertures");
        config.aperture_root.clone_from(&explicit);
        // What `HostDriver::open` does for a host with an aperture; this case builds the runtime
        // directly, as the other delegated cases here do.
        std::fs::create_dir_all(&explicit).unwrap();
        std::fs::set_permissions(
            &explicit,
            <std::fs::Permissions as std::os::unix::fs::PermissionsExt>::from_mode(0o700),
        )
        .unwrap();
        let mut capability = confined_exec_capability(&snapshot);
        capability.facts.exec_egress_apertures =
            crate::egress::egress_apertures_fact(&config.egress_apertures, true);
        let default_root = config.workspace_root.join(".substrate-apertures");
        let runtime = ProcessRuntime::new(config, capability).expect("runtime");

        let mut input = pty_exec_input(&snapshot);
        input.argv = vec![
            "/bin/sh".to_owned(),
            "-c".to_owned(),
            "cat /etc/hosts; sleep 2".to_owned(),
        ];
        input.sandbox.network = NetworkMode::Aperture;
        input.sandbox.aperture = Some("model".to_owned());
        input.wait = true;
        let watch = async {
            let deadline = Instant::now() + Duration::from_secs(10);
            while Instant::now() < deadline {
                let generated = std::fs::read_dir(&explicit)
                    .expect("list the configured aperture root")
                    .filter_map(Result::ok)
                    .any(|entry| entry.file_name().to_string_lossy().starts_with("aperture-"));
                if generated {
                    return true;
                }
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
            false
        };
        let (outcome, seen) =
            tokio::join!(runtime.start("ex_aperture_root", &workspace, &input), watch);
        let observed = match outcome {
            DispatchOutcome::Observed(observed) => observed,
            DispatchOutcome::NotDispatched(error)
            | DispatchOutcome::ContainedAbsent(error)
            | DispatchOutcome::OutcomeUnknown(error) => panic!(
                "the delegated lane must dispatch an aperture exec: {} {}",
                error.code, error.message
            ),
        };
        assert!(
            seen,
            "no generated aperture state appeared beneath the configured aperture root"
        );
        assert_eq!(
            observed
                .resource
                .exit
                .expect("a waited exec reports its exit")
                .code,
            Some(0),
            "the aperture exec did not run as before: {}",
            String::from_utf8_lossy(&observed.stderr)
        );
        assert!(
            String::from_utf8_lossy(&observed.stdout).contains("app.example.invalid"),
            "the child was not given the generated resolution: {}",
            String::from_utf8_lossy(&observed.stdout)
        );
        assert!(
            !default_root.exists(),
            "an explicit aperture root still wrote .substrate-apertures into the workspace root"
        );
        drop(destination);
    }

    /// A loopback destination that answers every connection with its own body and closes it.
    struct Destination {
        address: std::net::SocketAddr,
        stop: Arc<std::sync::atomic::AtomicBool>,
        handle: Option<std::thread::JoinHandle<()>>,
    }

    impl Destination {
        fn serving(body: &'static [u8]) -> Self {
            use std::io::Write as _;
            let listener = std::net::TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, 0))
                .expect("bind a pinned loopback destination");
            let address = listener.local_addr().expect("destination address");
            let stop = Arc::new(std::sync::atomic::AtomicBool::new(false));
            let serving = Arc::clone(&stop);
            let handle = std::thread::spawn(move || {
                while let Ok((mut stream, _)) = listener.accept() {
                    if serving.load(Ordering::Acquire) {
                        break;
                    }
                    let _ = stream.write_all(body);
                }
            });
            Self {
                address,
                stop,
                handle: Some(handle),
            }
        }
    }

    impl Drop for Destination {
        fn drop(&mut self) {
            self.stop.store(true, Ordering::Release);
            let _ = std::net::TcpStream::connect(self.address);
            if let Some(handle) = self.handle.take() {
                let _ = handle.join();
            }
        }
    }

    /// The applied record's form follows the count (design 26 § 2): no aperture is `none`; one is
    /// the single object a `0.20.0` run records, without a listen address; several, which only a
    /// start naming `apertures` gets, are the array, in list order, each with its listen address.
    #[test]
    fn the_applied_network_is_the_single_object_for_one_aperture_and_the_array_for_several() {
        use super::applied_network_of;
        use substrate_wire::AppliedNetwork;
        let installed = |name: &str, listen: &str| substrate_wire::AppliedAperture {
            mode: substrate_wire::ApertureMode::Aperture,
            name: name.to_owned(),
            destination: "192.0.2.1:443".to_owned(),
            mechanism: substrate_wire::ApertureMechanism::LoopbackForwarder,
            bytes: substrate_wire::ApertureBytes::default(),
            max_bytes: None,
            listen: Some(listen.to_owned()),
            key: None,
        };
        assert_eq!(applied_network_of(Vec::new()), AppliedNetwork::None);
        assert_eq!(
            applied_network_of(vec![installed("model", "127.0.0.1:443")]),
            AppliedNetwork::Aperture(substrate_wire::AppliedAperture {
                listen: None,
                ..installed("model", "127.0.0.1:443")
            })
        );
        let several = vec![
            installed("model", "127.0.0.1:443"),
            installed("audit", "127.0.0.2:443"),
        ];
        assert_eq!(
            applied_network_of(several.clone()),
            AppliedNetwork::Apertures(several)
        );
    }

    /// A host declaring `model` and `audit`, both listening on port 443 inside the run, with the
    /// published fact a verified mechanism gives it.
    fn two_aperture_runtime(
        delegated: std::path::PathBuf,
        root: &std::path::Path,
        snapshot: &str,
        model: std::net::SocketAddr,
        audit: std::net::SocketAddr,
    ) -> ProcessRuntime {
        let mut config = HostConfig::minimum(root);
        config.cgroup_root = Some(delegated);
        config.egress_apertures = vec![
            crate::egress::EgressAperture {
                name: "model".to_owned(),
                host: "model.example.invalid".to_owned(),
                port: 443,
                pinned: model,
                max_bytes: None,
            },
            crate::egress::EgressAperture {
                name: "audit".to_owned(),
                host: "audit.example.invalid".to_owned(),
                port: 443,
                pinned: audit,
                max_bytes: None,
            },
        ];
        std::fs::create_dir_all(&config.aperture_root).unwrap();
        std::fs::set_permissions(
            &config.aperture_root,
            <std::fs::Permissions as std::os::unix::fs::PermissionsExt>::from_mode(0o700),
        )
        .unwrap();
        let mut capability = confined_exec_capability(snapshot);
        capability.facts.exec_egress_apertures =
            crate::egress::egress_apertures_fact(&config.egress_apertures, true);
        ProcessRuntime::new(config, capability).expect("runtime")
    }

    /// A start listing `model` then `audit`, the request's own list (design 26 § 2).
    fn list_both(input: &mut ExecStartInput) {
        input.sandbox.network = NetworkMode::Aperture;
        input.sandbox.aperture = None;
        input.sandbox.apertures = vec!["model".to_owned(), "audit".to_owned()];
    }

    /// The listed names, admitted one at a time with the single-name rules, in listed order —
    /// which is the order that decides each one's listen address. An undeclared name refuses the
    /// whole start, naming it, before anything is installed.
    #[test]
    fn listed_apertures_are_admitted_in_listed_order() {
        let mut config = HostConfig::minimum("/does/not/exist");
        let pinned = std::net::SocketAddr::from((std::net::Ipv4Addr::LOCALHOST, 9));
        config.egress_apertures = ["model", "audit"]
            .into_iter()
            .map(|name| crate::egress::EgressAperture {
                name: name.to_owned(),
                host: format!("{name}.example.invalid"),
                port: 443,
                pinned,
                max_bytes: None,
            })
            .collect();
        let published = crate::egress::egress_apertures_fact(&config.egress_apertures, true)
            .expect("a verified mechanism publishes");
        let mut sandbox = pty_exec_input("sha256:0").sandbox;
        let names = |selected: Vec<crate::egress::RunAperture>| -> Vec<String> {
            selected.into_iter().map(|aperture| aperture.name).collect()
        };

        assert_eq!(
            names(
                ProcessRuntime::select_apertures(&config, Some(&published), &sandbox, None)
                    .expect("no aperture is admissible")
            ),
            Vec::<String>::new()
        );
        let listed = ["audit".to_owned(), "model".to_owned()];
        assert_eq!(
            names(
                ProcessRuntime::select_apertures(
                    &config,
                    Some(&published),
                    &sandbox,
                    Some(listed.as_slice())
                )
                .expect("two declared apertures are admissible")
            ),
            ["audit", "model"]
        );
        let undeclared = ["model".to_owned(), "registry".to_owned()];
        let refusal = ProcessRuntime::select_apertures(
            &config,
            Some(&published),
            &sandbox,
            Some(undeclared.as_slice()),
        )
        .expect_err("an undeclared listed name refuses the start");
        assert_eq!(refusal.code, "exec.aperture-undeclared");
        assert!(refusal.message.contains("registry"), "{}", refusal.message);

        sandbox.network = NetworkMode::Aperture;
        sandbox.aperture = Some("model".to_owned());
        assert_eq!(
            names(
                ProcessRuntime::select_apertures(&config, Some(&published), &sandbox, None)
                    .expect("one declared aperture is admissible")
            ),
            ["model"],
            "a start naming one aperture no longer selects exactly it"
        );
    }

    /// The several-apertures acceptance through one start: both forwarders installed on port 443,
    /// the generated `/etc/hosts` maps each name to its own address, and the child reaches each
    /// destination on its own listen address.
    ///
    /// The child is bash for `/dev/tcp`, the one client this case can count on in `/usr`.
    /// Delegated only. Without `SUBSTRATE_VECTORS_CGROUP_ROOT` naming a cgroup v2 subtree this
    /// process is inside, the case is **absent, never reported as passed** (invariant 3).
    #[tokio::test(flavor = "multi_thread")]
    async fn several_apertures_install_through_one_start() {
        let Some(delegated) = delegated_cgroup_root("several-apertures") else {
            return;
        };
        let root = tempfile::tempdir().unwrap();
        let workspace = root.path().join("ws_test");
        std::fs::create_dir(&workspace).unwrap();
        let model = Destination::serving(b"model");
        let audit = Destination::serving(b"audit");
        let snapshot = format!("sha256:{}", "7".repeat(64));
        let runtime = two_aperture_runtime(
            delegated,
            root.path(),
            &snapshot,
            model.address,
            audit.address,
        );

        let mut input = pty_exec_input(&snapshot);
        input.argv = vec![
            "/usr/bin/bash".to_owned(),
            "-c".to_owned(),
            "cat /etc/hosts \
             && exec 3<>/dev/tcp/127.0.0.1/443 && printf 'first:' && cat <&3 && exec 3<&- \
             && exec 4<>/dev/tcp/127.0.0.2/443 && printf '\\nsecond:' && cat <&4 && exec 4<&-"
                .to_owned(),
        ];
        list_both(&mut input);
        input.wait = true;
        let observed = match runtime
            .start("ex_several_apertures", &workspace, &input)
            .await
        {
            DispatchOutcome::Observed(observed) => observed,
            DispatchOutcome::NotDispatched(error)
            | DispatchOutcome::ContainedAbsent(error)
            | DispatchOutcome::OutcomeUnknown(error) => panic!(
                "the delegated lane must dispatch a two-aperture exec: {} {}",
                error.code, error.message
            ),
        };
        let stdout = String::from_utf8_lossy(&observed.stdout);
        assert_eq!(
            observed
                .resource
                .exit
                .expect("a waited exec reports its exit")
                .code,
            Some(0),
            "the two-aperture exec did not reach both apertures: {stdout} {}",
            String::from_utf8_lossy(&observed.stderr)
        );
        assert!(
            stdout.starts_with(
                "127.0.0.1\tlocalhost\n::1\tlocalhost\n\
                 127.0.0.1\tmodel.example.invalid\n\
                 127.0.0.2\taudit.example.invalid\n"
            ),
            "the child was not given each name on its own address: {stdout}"
        );
        assert!(
            stdout.ends_with("first:model\nsecond:audit"),
            "a listen address did not reach its own destination: {stdout}"
        );
        // The array form: every listed aperture, in list order, each with the address it listened
        // on and the destination it reached.
        let applied = &observed
            .resource
            .applied
            .as_ref()
            .expect("an observed run records its applied confinement")
            .network;
        let substrate_wire::AppliedNetwork::Apertures(listed) = applied else {
            panic!("a listed run did not record every aperture: {applied:?}");
        };
        let recorded: Vec<(&str, Option<&str>, &str)> = listed
            .iter()
            .map(|aperture| {
                (
                    aperture.name.as_str(),
                    aperture.listen.as_deref(),
                    aperture.destination.as_str(),
                )
            })
            .collect();
        let (model, audit) = (model.address.to_string(), audit.address.to_string());
        assert_eq!(
            recorded,
            [
                ("model", Some("127.0.0.1:443"), model.as_str()),
                ("audit", Some("127.0.0.2:443"), audit.as_str()),
            ]
        );
    }

    /// All or nothing through `start`: the second aperture cannot be installed, so the start is
    /// refused with `exec.aperture-install-failed` and the run is contained and absent (ADR 0013).
    ///
    /// Delegated only, as above.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_second_aperture_that_cannot_install_refuses_the_start() {
        let Some(delegated) = delegated_cgroup_root("several-apertures-refused") else {
            return;
        };
        let root = tempfile::tempdir().unwrap();
        let workspace = root.path().join("ws_test");
        std::fs::create_dir(&workspace).unwrap();
        let model = Destination::serving(b"model");
        let snapshot = format!("sha256:{}", "7".repeat(64));
        // The mechanism serves IPv4 destinations only, so this one fails after its listener is
        // bound and with the first aperture's forwarder already running.
        let unservable = "[::1]:9".parse().expect("an IPv6 destination");
        let runtime =
            two_aperture_runtime(delegated, root.path(), &snapshot, model.address, unservable);

        let mut input = pty_exec_input(&snapshot);
        input.argv = vec!["/bin/true".to_owned()];
        list_both(&mut input);
        input.wait = true;
        match runtime
            .start("ex_several_apertures_refused", &workspace, &input)
            .await
        {
            DispatchOutcome::ContainedAbsent(error) => {
                assert_eq!(error.code, "exec.aperture-install-failed");
                assert!(error.message.contains("IPv4"), "{}", error.message);
            }
            DispatchOutcome::Observed(observed) => panic!(
                "a run with an uninstallable aperture ran: {:?}",
                observed.resource.state
            ),
            DispatchOutcome::NotDispatched(error) | DispatchOutcome::OutcomeUnknown(error) => {
                panic!(
                    "the refused install was not contained: {} {}",
                    error.code, error.message
                )
            }
        }
    }

    /// The published capability an admitted exec stands on, for the delegated cases below.
    ///
    /// One builder rather than a copy per case: every field here is a floor the driver checks
    /// before it dispatches, so a case that quietly published a different set would be admitting
    /// a different sandbox than the one under test.
    fn confined_exec_capability(snapshot: &str) -> CapabilitySnapshot {
        CapabilitySnapshot {
            snapshot: snapshot.to_owned(),
            driver: HostDriverKind::Host,
            driver_version: "test".to_owned(),
            config_generation: 7,
            probed_at: chrono::Utc::now(),
            valid_until: None,
            facts: CapabilityFacts {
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
                exec_output_limit_bytes: Some(65_536),
                ..CapabilityFacts::default()
            },
            withheld: Vec::new(),
        }
    }

    /// The acceptance of `story:seccomp-denies-af-vsock`: `socket(AF_VSOCK, SOCK_STREAM, 0)`
    /// inside an admitted exec fails with `EACCES`.
    ///
    /// Review finding 7 was marked *inferred; not tested*, so this case is the measurement and
    /// not an illustration of one. `--unshare-net` gives the child an empty network namespace and
    /// confines every family that lives in one; vsock does not live in one. On a virtual-machine
    /// host — which the observed development nodes are (`STATUS.md` § Current state) — a CID
    /// therefore reaches the hypervisor side from inside a sandbox whose network namespace is
    /// empty. Measured on this host before the change: `socket(AF_VSOCK, SOCK_STREAM, 0)` in an
    /// admitted exec **succeeded**, and socat went on to report a `connect(2)` failure.
    ///
    /// Two execs and not one, for the reason the nested-user-namespace case above gives: "the
    /// command failed" is also what an absent binary and a broken harness look like. The first
    /// proves `/usr/bin/socat` runs inside this sandbox at all; the second differs from it only
    /// in what it is asked to open, and must fail in `socket(2)` itself — socat names the family,
    /// the type and the errno there, so a `connect(2)` line in its place is a socket this profile
    /// let through.
    ///
    /// Delegated only. Without `SUBSTRATE_VECTORS_CGROUP_ROOT` naming a cgroup v2 subtree this
    /// process is inside, the case is **absent, never reported as passed** (invariant 3).
    #[tokio::test(flavor = "multi_thread")]
    async fn a_confined_process_cannot_open_an_af_vsock_socket() {
        let Some(delegated) = delegated_cgroup_root("vsock") else {
            return;
        };
        // Socat and not netcat, for `probe_bubblewrap`'s own recorded reason: its address form
        // names the socket family, so a command-line refusal cannot be mistaken for the seccomp
        // refusal this case measures. Absent where it is not installed.
        if !std::path::Path::new("/usr/bin/socat").is_file() {
            return;
        }
        let root = tempfile::tempdir().unwrap();
        let workspace = root.path().join("ws_test");
        std::fs::create_dir(&workspace).unwrap();
        let snapshot = format!("sha256:{}", "7".repeat(64));
        let mut config = HostConfig::minimum(root.path());
        config.cgroup_root = Some(delegated);
        let runtime =
            ProcessRuntime::new(config, confined_exec_capability(&snapshot)).expect("runtime");

        let present = waited_exec(
            &runtime,
            &workspace,
            &snapshot,
            "ex_vsock_present",
            &["/usr/bin/socat", "-V"],
        )
        .await;
        assert_eq!(
            present
                .resource
                .exit
                .expect("a waited exec reports its exit")
                .code,
            Some(0),
            "the case needs /usr/bin/socat runnable inside the sandbox: {}",
            String::from_utf8_lossy(&present.stderr)
        );

        let vsock = waited_exec(
            &runtime,
            &workspace,
            &snapshot,
            "ex_vsock_denied",
            &["/usr/bin/socat", "-u", "/dev/null", "VSOCK-CONNECT:2:1234"],
        )
        .await;
        let stderr = String::from_utf8_lossy(&vsock.stderr).into_owned();
        assert!(
            stderr.contains("socket(40, 1, 0): Permission denied"),
            "a confined process opened an AF_VSOCK socket; no network namespace confines vsock, \
             so on a virtual-machine host that socket reaches the hypervisor side: {stderr}"
        );
    }

    /// **A confined exec cannot reach the host's kernel module table through `AF_ALG`** —
    /// asserted on the refusal itself, not on a clean `/proc/modules` diff.
    ///
    /// The adversary's case for this finding measures the host module table before and after. That
    /// is the right instrument to *discover* the channel and the wrong one to *hold it closed*:
    /// `request_module` is idempotent per boot, so once anything has loaded the candidate modules
    /// the diff is empty and the case passes with the family still permitted. It did exactly that
    /// here — it ran green against the unfixed profile on this host, because the demonstration
    /// that found the defect had already loaded every module it looks for, and an unprivileged
    /// process cannot unload them to reset it. A case that can only fail once is not a check.
    ///
    /// So the standing assertion is the named refusal: `socket(AF_ALG, SOCK_SEQPACKET)` inside an
    /// admitted exec answers `EACCES`, on any host, whatever is already resident. The module diff
    /// is kept as a second assertion because it costs one file read and is real evidence on a host
    /// where the candidates are still absent.
    ///
    /// What the channel was, measured before the family was denied: a confined child bound
    /// `AF_ALG` algorithms and the kernel loaded `aegis128`, `aegis128_aesni`,
    /// `chacha20poly1305`, `crypto_null`, `geniv`, `keywrap` and `seqiv` into the host's single
    /// global module table with its own privilege — attacker-chosen kernel code, resident after
    /// the sandbox exited, and read back by a mutually-isolated sibling sandbox from the shared,
    /// un-namespaced `/proc/modules`.
    ///
    /// Delegated only, and gated on `/usr/bin/python3`. Absent otherwise, never reported as
    /// passed (invariant 3).
    #[tokio::test(flavor = "multi_thread")]
    async fn a_confined_exec_cannot_autoload_host_kernel_modules_through_af_alg() {
        let Some(delegated) = delegated_cgroup_root("alg-modules") else {
            return;
        };
        if !std::path::Path::new("/usr/bin/python3").is_file() {
            return;
        }
        let root = tempfile::tempdir().unwrap();
        let workspace = root.path().join("ws_test");
        std::fs::create_dir(&workspace).unwrap();
        let snapshot = format!("sha256:{}", "7".repeat(64));
        let mut config = HostConfig::minimum(root.path());
        config.cgroup_root = Some(delegated);
        let runtime =
            ProcessRuntime::new(config, confined_exec_capability(&snapshot)).expect("runtime");

        let before = host_modules();
        // Opens the family and, if that succeeds, binds an algorithm — because opening alone is
        // what the profile refuses, and binding is what would reach the module table.
        let probe = concat!(
            "import ctypes,socket\n",
            "L=ctypes.CDLL('libc.so.6',use_errno=True)\n",
            "ctypes.set_errno(0)\n",
            "fd=L.socket(38,socket.SOCK_SEQPACKET,0)\n",
            "e=ctypes.get_errno()\n",
            "if fd<0: print('ALG-ERRNO',e)\n",
            "else:\n",
            " L.close(fd)\n",
            " s=socket.socket(socket.AF_ALG,socket.SOCK_SEQPACKET,0)\n",
            " ok=[]\n",
            " for n in ('aegis128','rfc7539(chacha20,poly1305)','kw(aes)','digest_null'):\n",
            "  try: s.bind(('aead' if '(' in n or n=='aegis128' else 'hash',n)); ok.append(n)\n",
            "  except OSError: pass\n",
            " print('ALG-OPENED',' '.join(ok))\n",
        );
        let observed = waited_exec(
            &runtime,
            &workspace,
            &snapshot,
            "ex_alg_modules",
            &["/usr/bin/python3", "-c", probe],
        )
        .await;
        let stdout = String::from_utf8_lossy(&observed.stdout).into_owned();
        assert!(
            !stdout.contains("ALG-OPENED"),
            "a confined exec opened an AF_ALG socket, so it can name an algorithm and have the \
             host kernel load the implementation into its global module table: {stdout:?}"
        );
        assert!(
            stdout.contains(&format!("ALG-ERRNO {}", libc::EACCES)),
            "AF_ALG must be refused by name with EACCES — the named refusal invariant 3 requires \
             — and not by whatever else the kernel might answer: {stdout:?}"
        );
        let after = host_modules();
        let appeared: Vec<&String> = after.difference(&before).collect();
        assert!(
            appeared.is_empty(),
            "the exec left new host-global kernel modules {appeared:?} behind; /proc/modules is \
             not namespaced, so every sibling sandbox observes them"
        );
    }

    /// The host's loaded kernel module names, from the global, un-namespaced `/proc/modules`.
    ///
    /// The set a confined exec must not be able to grow. Read on the host side deliberately: the
    /// claim is about what the sandbox left behind, so it is observed from outside the sandbox.
    fn host_modules() -> std::collections::BTreeSet<String> {
        std::fs::read_to_string("/proc/modules")
            .unwrap_or_default()
            .lines()
            .filter_map(|line| line.split_whitespace().next())
            .map(str::to_owned)
            .collect()
    }

    /// **No socket family opens inside a real admitted exec without a recorded decision.**
    ///
    /// This is the check the round that shipped `FAMILY_POLICY` did not have, and the reason an
    /// adversary rather than the gate found `AF_QIPCRTR`. That table was a shortlist written from
    /// reading: it covered four families, said it took no position on the other forty, and named
    /// the wrong one as the next to examine. A shortlist cannot be made trustworthy by being
    /// longer — it has to be closed. This closes it: the enumeration runs *inside the sandbox*,
    /// on every delegated run, and a family that opens there without a row is red.
    ///
    /// It is the class check and not the instance check, so it keeps working for a family nobody
    /// has heard of yet: a kernel upgrade, a module loaded on a production node, a new
    /// `AF_*` — any of them turns up here as a named failure rather than as the next finding.
    ///
    /// The denied half is asserted too, which is what makes the two halves one claim: every
    /// family the survey refuses must be *absent* from what opened, measured through the exec
    /// path a client actually reaches rather than in a forked child of the test process.
    ///
    /// Delegated only, and gated on `/usr/bin/python3` inside the sandbox. Without either the
    /// case is **absent, never reported as passed** (invariant 3).
    #[tokio::test(flavor = "multi_thread")]
    async fn no_socket_family_opens_inside_a_confined_exec_without_a_recorded_decision() {
        let Some(delegated) = delegated_cgroup_root("family-survey") else {
            return;
        };
        if !std::path::Path::new("/usr/bin/python3").is_file() {
            return;
        }
        let root = tempfile::tempdir().unwrap();
        let workspace = root.path().join("ws_test");
        std::fs::create_dir(&workspace).unwrap();
        let snapshot = format!("sha256:{}", "7".repeat(64));
        let mut config = HostConfig::minimum(root.path());
        config.cgroup_root = Some(delegated);
        let runtime =
            ProcessRuntime::new(config, confined_exec_capability(&snapshot)).expect("runtime");

        // Every family number the kernel has assigned, against **every** socket type, reported
        // as `FAMILY <af> <type>` for each pair that opened. `ctypes` and not the `socket` module
        // because this must report what the kernel answered and not what Python knows how to
        // address. One-space indentation and explicit newlines: the body crosses an argv, so it
        // carries no Rust line escape whose whitespace could survive or not survive.
        //
        // **All seven types**, not the four a socket is usually made with. `SOCK_RDM(4)`,
        // `SOCK_DCCP(6)` and `SOCK_PACKET(10)` are here because a family reachable only through
        // one of them would open inside a confined exec and never appear below — and a check
        // whose whole value is catching a family nobody has heard of yet cannot be scoped to the
        // types today's kernel happens to use. Nothing reaches them at present: 46 families were
        // enumerated against all seven in-sandbox and none opens only via one of the three. This
        // is the list literal being right rather than a repair.
        let probe = concat!(
            "import ctypes\n",
            "L=ctypes.CDLL('libc.so.6',use_errno=True)\n",
            "def o(a,t):\n",
            " f=L.socket(a,t,0)\n",
            " if f>=0: L.close(f)\n",
            " return f>=0\n",
            "print('\\n'.join('FAMILY %d %d'%(a,t) ",
            "for a in range(0,46) for t in (1,2,3,4,5,6,10) if o(a,t)))\n",
        );
        let observed = waited_exec(
            &runtime,
            &workspace,
            &snapshot,
            "ex_family_survey",
            &["/usr/bin/python3", "-c", probe],
        )
        .await;
        assert_eq!(
            observed
                .resource
                .exit
                .expect("a waited exec reports its exit")
                .code,
            Some(0),
            "the enumeration must run inside the sandbox: {}",
            String::from_utf8_lossy(&observed.stderr)
        );
        let stdout = String::from_utf8_lossy(&observed.stdout).into_owned();
        let opened: std::collections::BTreeSet<libc::c_int> = stdout
            .lines()
            .filter_map(|line| line.strip_prefix("FAMILY "))
            .filter_map(|rest| rest.split_whitespace().next())
            .filter_map(|number| number.parse().ok())
            .collect();
        // A case that observed nothing would satisfy every claim below by measuring none of them.
        assert!(
            opened.contains(&libc::AF_INET),
            "the enumeration reported no AF_INET, so it did not run: {stdout:?}"
        );

        for family in &opened {
            let recorded = crate::seccomp::FAMILY_POLICY
                .iter()
                .find(|policy| policy.family == *family);
            let Some(policy) = recorded else {
                panic!(
                    "socket family {family} opens inside an admitted exec and this profile has \
                     no recorded decision about it; that silence is what let AF_QIPCRTR through. \
                     Measure whether a network namespace confines it, then give it a row. The \
                     whole set that opened: {opened:?}"
                );
            };
            assert!(
                !policy.denied,
                "{} is recorded denied and still opened inside an admitted exec, so the profile \
                 is not refusing what it says it refuses: {}",
                policy.name, policy.reason
            );
        }
        for policy in crate::seccomp::FAMILY_POLICY {
            if !policy.denied {
                continue;
            }
            assert!(
                !opened.contains(&policy.family),
                "{} opened inside an admitted exec; it is recorded denied because {}",
                policy.name,
                policy.reason
            );
        }
    }

    /// The marker the memory-bound cases below look for: printed by the leader only if it
    /// outlived the kernel's kill of its child.
    const OOM_SURVIVOR: &str = "the-tree-survived";

    /// One exec whose child crosses the declared memory ceiling, run to its terminal observation.
    ///
    /// The child is a subshell doubling a shell variable, so the kernel's OOM victim is the child
    /// and never the small leader waiting on it — which is the shape review finding 8 names: one
    /// process killed and the rest of the tree carrying on. The leader prints `OOM_SURVIVOR`
    /// after its `wait` returns, so a tree that continued says so in its own transcript rather
    /// than being inferred from a counter.
    ///
    /// No measurements are requested, which is deliberate and asserted: both cases below speak
    /// for the client that asked for none.
    ///
    /// Delegated only. Without `SUBSTRATE_VECTORS_CGROUP_ROOT` naming a cgroup v2 subtree this
    /// process is inside, the caller is **absent, never reported as passed** (invariant 3).
    async fn memory_bound_exec(lane: &str, id: &str) -> Option<ExecObservation> {
        let delegated = delegated_cgroup_root(lane)?;
        let root = tempfile::tempdir().unwrap();
        let workspace = root.path().join("ws_test");
        std::fs::create_dir(&workspace).unwrap();
        let snapshot = format!("sha256:{}", "7".repeat(64));
        let mut config = HostConfig::minimum(root.path());
        config.cgroup_root = Some(delegated);
        let runtime =
            ProcessRuntime::new(config, confined_exec_capability(&snapshot)).expect("runtime");
        let mut input = pty_exec_input(&snapshot);
        input.argv = vec![
            "/bin/sh".to_owned(),
            "-c".to_owned(),
            format!(
                "( grow=x; while : ; do grow=\"$grow$grow\"; done ) & wait; printf '{OOM_SURVIVOR}\\n'"
            ),
        ];
        // Long enough that a tree which is never killed reaches its `printf`, and generous enough
        // on CPU that neither bound ends this run instead: a wall-clock or CPU end would earn a
        // different refusal and prove nothing about memory.
        input.limits.timeout_ms = 30_000;
        input.limits.cpu_millis = 10_000;
        input.wait = true;
        assert!(
            input.measurements.is_empty(),
            "both memory-bound cases speak for a client that asked for no measurements"
        );
        match runtime.start(id, &workspace, &input).await {
            DispatchOutcome::Observed(observed) => Some(observed),
            DispatchOutcome::NotDispatched(error)
            | DispatchOutcome::ContainedAbsent(error)
            | DispatchOutcome::OutcomeUnknown(error) => panic!(
                "the delegated lane must dispatch {id}: {} {}",
                error.code, error.message
            ),
        }
    }

    /// The acceptance of `story:exec-oom-kills-the-whole-tree`: an exec whose child exceeds
    /// `memory.max` ends with **no process left in its cgroup**.
    ///
    /// Without `memory.oom.group=1` the kernel kills the one process it picked and every other
    /// process in the cgroup runs on, so a confined workload survives its own memory bound in a
    /// partly-killed state — the silent degradation invariant 3 forbids (`AGENTS.md` § Safety
    /// envelope). Measured on this host before the fix: `oom_kill 1`, `oom_group_kill 0`, the
    /// leader exits 0 and prints its marker.
    ///
    /// The leader is itself inside the exec cgroup (`join_cgroup`), so "no process left"
    /// is observable as the leader's own death by `SIGKILL` and not only as a missing marker.
    #[tokio::test(flavor = "multi_thread")]
    async fn an_exec_that_crosses_its_memory_bound_leaves_no_process_in_its_cgroup() {
        let Some(observed) = memory_bound_exec("oom-group", "ex_oom_group").await else {
            return;
        };
        let transcript = String::from_utf8_lossy(&observed.stdout).into_owned();
        assert!(
            !transcript.contains(OOM_SURVIVOR),
            "a process outlived the OOM that ended its sibling, so the memory bound killed one \
             process and left the rest of the tree running: {transcript:?}"
        );
        let exit = observed
            .resource
            .exit
            .expect("a waited exec reports its exit");
        assert_eq!(
            exit.signal,
            Some(substrate_wire::Signal::Kill),
            "the cgroup's own leader outlived the OOM, so the tree was not killed as a whole: \
             {exit:?}"
        );
        assert_eq!(
            exit.code, None,
            "a leader killed with the tree reports no exit code of its own: {exit:?}"
        );
    }

    /// The second clause of review finding 8: an OOM is named `exec.memory-limit` on the
    /// observation **whether or not the client asked for `measurements`**.
    ///
    /// `memory_exhausted` was read out of the terminal `ResourceUsage`, which `finish` samples
    /// only for a run that requested measurements, so the identical kernel kill reached every
    /// other client as an ordinary exit. An OOM is a termination fact and not a measurement, and
    /// what a client asked to observe cannot decide whether its execution's ending is named.
    ///
    /// Delegated only; absent without the lane, never reported as passed (invariant 3).
    #[tokio::test(flavor = "multi_thread")]
    async fn an_oom_is_named_on_the_observation_without_measurements() {
        let Some(observed) = memory_bound_exec("oom-unmeasured", "ex_oom_unmeasured").await else {
            return;
        };
        assert!(
            observed.resource.usage.is_none(),
            "this case only says something if the run really asked for no measurements: {:?}",
            observed.resource.usage
        );
        let refusal = observed
            .resource
            .refusal
            .expect("an OOM is named on the observation with no measurements requested");
        assert_eq!(refusal.code, "exec.memory-limit");
        assert_eq!(refusal.class, substrate_wire::ErrorClass::Exhausted);
        // Design 36 D9: the count the driver read before it removed the cgroup reaches the
        // observation, for an exec that asked for no measurements.
        assert!(
            observed
                .end_of_run
                .and_then(|end| end.memory_oom_kills)
                .is_some_and(|kills| kills >= 1),
            "the end-of-run OOM count: {:?}",
            observed.end_of_run
        );
    }

    /// The argv `ProcessRuntime::command` builds under `config`, for a read-write workspace.
    fn base_view_argv(mut config: HostConfig, root: &std::path::Path) -> Vec<String> {
        let workspace = root.join("ws_test");
        std::fs::create_dir_all(&workspace).expect("workspace");
        let cgroup_root = root.join("cgroups");
        std::fs::create_dir_all(&cgroup_root).expect("cgroup root");
        let snapshot = format!("sha256:{}", "7".repeat(64));
        config.cgroup_root = Some(cgroup_root);
        let capability = CapabilitySnapshot {
            snapshot: snapshot.clone(),
            driver: HostDriverKind::Host,
            driver_version: "test".to_owned(),
            config_generation: 1,
            probed_at: chrono::Utc::now(),
            valid_until: None,
            facts: CapabilityFacts::default(),
            withheld: Vec::new(),
        };
        let runtime = ProcessRuntime::new(config, capability).expect("runtime");
        let slots = crate::secrets::SecretSlotSet::acquire(&[], &[]).expect("no slots");
        let sync = std::fs::File::open("/dev/null").expect("a barrier descriptor");
        let pinned = crate::fs::pin_workspace_directory(&workspace).expect("pinned workspace");
        let access = ProcessRuntime::prepare_workspace_access(
            &pinned,
            &substrate_wire::WorkspaceAccess::ReadWrite,
        )
        .expect("read-write access");
        let (command, _seccomp) = runtime
            .command(
                &pty_exec_input(&snapshot),
                sync.as_raw_fd(),
                ChildChannel::Quiet,
                None,
                &slots,
                None,
                None,
                None,
                &access,
                &[],
                &[],
                &[],
                None,
                None,
            )
            .expect("the exec argv builds");
        command
            .as_std()
            .get_args()
            .map(|part| part.to_string_lossy().into_owned())
            .collect()
    }

    /// A runtime over `root` with the workspace `ws_test`, holding a sealed stand-in for the
    /// executable gate when `gate` says whether its probe held.
    fn gated_runtime(root: &Path, gate: Option<bool>) -> (ProcessRuntime, PathBuf, String) {
        let workspace = root.join("ws_test");
        std::fs::create_dir_all(workspace.join("bin")).expect("workspace");
        let cgroup_root = root.join("cgroups");
        std::fs::create_dir_all(&cgroup_root).expect("cgroup root");
        let snapshot = format!("sha256:{}", "7".repeat(64));
        let mut config = HostConfig::minimum(root);
        config.cgroup_root = Some(cgroup_root);
        let capability = CapabilitySnapshot {
            snapshot: snapshot.clone(),
            driver: HostDriverKind::Host,
            driver_version: "test".to_owned(),
            config_generation: 1,
            probed_at: chrono::Utc::now(),
            valid_until: None,
            facts: CapabilityFacts::default(),
            withheld: Vec::new(),
        };
        let held = gate.map(|_| {
            Arc::new(ExecGate::seal(b"a stand-in for the helper", None).expect("sealed bytes"))
        });
        let workspace_root = File::open(root)
            .ok()
            .map(|root| Arc::new(OwnedFd::from(root)));
        let runtime = ProcessRuntime::new_with_quotas(
            config,
            capability,
            None,
            workspace_root,
            held,
            gate == Some(true),
        )
        .expect("runtime");
        (runtime, workspace, snapshot)
    }

    /// The argv `command` builds for `input` with `gate`, as text.
    fn argv_with(
        runtime: &ProcessRuntime,
        input: &ExecStartInput,
        access: &PreparedWorkspaceAccess,
        gate: Option<&GateStart>,
    ) -> Vec<String> {
        let slots = crate::secrets::SecretSlotSet::acquire(&[], &[]).expect("no slots");
        let sync = std::fs::File::open("/dev/null").expect("a barrier descriptor");
        let (command, _seccomp) = runtime
            .command(
                input,
                sync.as_raw_fd(),
                ChildChannel::Quiet,
                None,
                &slots,
                None,
                None,
                None,
                access,
                &[],
                &[],
                &[],
                gate,
                None,
            )
            .expect("the exec argv builds");
        command
            .as_std()
            .get_args()
            .map(|part| part.to_string_lossy().into_owned())
            .collect()
    }

    fn read_write(workspace: &Path) -> PreparedWorkspaceAccess {
        let pinned = crate::fs::pin_workspace_directory(workspace).expect("pinned workspace");
        ProcessRuntime::prepare_workspace_access(
            &pinned,
            &substrate_wire::WorkspaceAccess::ReadWrite,
        )
        .expect("read-write access")
    }

    /// `input` running `/usr/bin/env true` with two baseline names and two variables of the
    /// run, one of them a baseline name and one a name a loader acts on.
    fn with_variables(mut input: ExecStartInput) -> ExecStartInput {
        input.argv = vec!["/usr/bin/env".to_owned(), "true".to_owned()];
        input.env.allow = vec![
            substrate_wire::BaselineEnvironment::Lang,
            substrate_wire::BaselineEnvironment::Path,
        ];
        input.env.set = BTreeMap::from([
            ("LD_PRELOAD".to_owned(), "/workspace/pre.so".to_owned()),
            ("PATH".to_owned(), "/workspace/bin".to_owned()),
        ]);
        input
    }

    /// **A start with a list runs the helper directly before the program** (design 35 D4, D20,
    /// D24, D28): its bytes bound with `--perms 0555 --ro-bind-data` after every other mount, and
    /// in the argv directly after bubblewrap's own options, with the program, one `--allow` per
    /// entry, the mounts the run can write and the run's variables as operands. Bubblewrap sets
    /// none of those variables and no `env` stage runs. Portable: `command` builds an argv and
    /// spawns nothing.
    #[test]
    fn a_listed_start_binds_the_helper_and_runs_it_directly_before_the_program() {
        let root = tempfile::tempdir().expect("a root");
        let (runtime, workspace, snapshot) = gated_runtime(root.path(), Some(true));
        let access = read_write(&workspace);
        let input = with_variables(pty_exec_input(&snapshot));
        let lists = ExecLists::listing(&["bin", "/usr/bin"]);
        let gate = match runtime.gate_start(&lists, &input, &access, &[], &[], &[]) {
            Ok(gate) => gate.expect("a start with a list has a gate"),
            // A host whose `/usr` or temporary directory lies on a file-system type outside
            // the list establishes no place: the start is refused by name, and this case has
            // no argv to read.
            Err(error) if error.code == crate::exec_gate::PLACE_UNSERVED => {
                println!("exec gate argv: ABSENT ({error})");
                return;
            }
            Err(error) => panic!("{error}"),
        };
        let argv = argv_with(&runtime, &input, &access, Some(&gate));
        let position = |part: &str| {
            argv.iter()
                .position(|argument| argument == part)
                .unwrap_or_else(|| panic!("no {part} in {argv:?}"))
        };
        let bind = position("--ro-bind-data");
        let descriptor = gate.descriptor.as_raw_fd().to_string();
        assert_eq!(
            argv[bind - 2..bind + 3],
            [
                "--perms",
                "0555",
                "--ro-bind-data",
                descriptor.as_str(),
                "/.substrate-exec-gate"
            ],
            "{argv:?}"
        );
        assert!(
            position("--bind-fd") < bind && bind < position("--chdir"),
            "the helper is bound after the workspace and before the working directory: {argv:?}"
        );
        let helper = argv
            .iter()
            .rposition(|argument| argument == "/.substrate-exec-gate")
            .expect("the helper in the argv");
        assert!(helper > bind + 2, "{argv:?}");
        // D28: bubblewrap sets no variable of the run, and nothing of the run's making runs
        // between bubblewrap's own `--` and the helper.
        assert!(
            !argv.iter().any(|part| part == "--setenv"),
            "a listed start sets a variable for bubblewrap: {argv:?}"
        );
        assert_eq!(
            argv[helper - 1],
            "--",
            "directly after bubblewrap: {argv:?}"
        );
        assert_eq!(
            argv.iter().filter(|part| *part == "/usr/bin/env").count(),
            1,
            "the one env in the argv is the run's program: {argv:?}"
        );
        assert!(
            !argv[..helper].iter().any(|part| part.contains("pre.so")),
            "a value of the run stands before the helper: {argv:?}"
        );
        assert_eq!(
            argv[helper + 1..],
            [
                "--program",
                "follow",
                "/usr",
                "bin/env",
                "--allow",
                "beneath",
                "/workspace",
                "bin",
                "--allow",
                "follow",
                "/usr",
                "bin",
                "--writable",
                "/workspace",
                "--writable",
                "/tmp",
                "--writable",
                "/dev",
                "--env",
                "LANG",
                baseline_value(substrate_wire::BaselineEnvironment::Lang),
                "--env",
                "LD_PRELOAD",
                "/workspace/pre.so",
                "--env",
                "PATH",
                "/workspace/bin",
                "--",
                "/usr/bin/env",
                "true"
            ],
            "the options of D24, the run's variables as operands, then the program: {argv:?}"
        );
        println!("exec gate argv: executed");
    }

    /// **The same input without a list is what it was** (design 35 D5, D28): bubblewrap sets
    /// each variable, the baseline's before the run's, and the `env -u PWD --` stage follows.
    /// What those leave is the listed start's operands, in the case above.
    #[test]
    fn an_unlisted_start_sets_its_variables_for_bubblewrap_and_keeps_the_env_stage() {
        let root = tempfile::tempdir().expect("a root");
        let (runtime, workspace, snapshot) = gated_runtime(root.path(), Some(true));
        let access = read_write(&workspace);
        let input = with_variables(pty_exec_input(&snapshot));
        let unlisted = argv_with(&runtime, &input, &access, None);
        let set: Vec<(&str, &str)> = unlisted
            .windows(3)
            .filter(|window| window[0] == "--setenv")
            .map(|window| (window[1].as_str(), window[2].as_str()))
            .collect();
        assert_eq!(
            set,
            [
                (
                    "LANG",
                    baseline_value(substrate_wire::BaselineEnvironment::Lang)
                ),
                (
                    "PATH",
                    baseline_value(substrate_wire::BaselineEnvironment::Path)
                ),
                ("LD_PRELOAD", "/workspace/pre.so"),
                ("PATH", "/workspace/bin"),
            ],
            "{unlisted:?}"
        );
        assert_eq!(
            unlisted[unlisted.len() - 6..],
            ["/usr/bin/env", "-u", "PWD", "--", "/usr/bin/env", "true"],
            "{unlisted:?}"
        );
    }

    /// **A start with a list and a controlling terminal builds no argv** (design 35 D29). On
    /// such a start the helper is the first program of the view, and `setsid --ctty`, which
    /// takes the terminal, would run before it, started by the host's loader. The builder
    /// answers `session.pty-unserved`; the same terminal without a list is what it was, with
    /// `setsid --ctty` directly after bubblewrap's own `--`.
    #[test]
    fn a_listed_start_with_a_controlling_terminal_is_refused_by_the_argv_builder() {
        let root = tempfile::tempdir().expect("a root");
        let (runtime, workspace, snapshot) = gated_runtime(root.path(), Some(true));
        let access = read_write(&workspace);
        let input = with_variables(pty_exec_input(&snapshot));
        let lists = ExecLists::listing(&["bin", "/usr/bin"]);
        let gate = match runtime.gate_start(&lists, &input, &access, &[], &[], &[]) {
            Ok(gate) => gate.expect("a start with a list has a gate"),
            Err(error) if error.code == crate::exec_gate::PLACE_UNSERVED => {
                println!("exec gate terminal: ABSENT ({error})");
                return;
            }
            Err(error) => panic!("{error}"),
        };
        let slots = crate::secrets::SecretSlotSet::acquire(&[], &[]).expect("no slots");
        let sync = std::fs::File::open("/dev/null").expect("a barrier descriptor");
        let terminal = || {
            let descriptor = || OwnedFd::from(std::fs::File::open("/dev/null").expect("null"));
            ChildChannel::Terminal(Box::new([descriptor(), descriptor(), descriptor()]))
        };
        let build = |gate: Option<&GateStart>| {
            runtime.command(
                &input,
                sync.as_raw_fd(),
                terminal(),
                None,
                &slots,
                None,
                None,
                None,
                &access,
                &[],
                &[],
                &[],
                gate,
                None,
            )
        };
        let Err(error) = build(Some(&gate)) else {
            panic!("a listed start with a controlling terminal built an argv");
        };
        assert_eq!(error.code, substrate_wire::SESSION_PTY_UNSERVED, "{error}");
        assert_eq!(error.class, crate::DriverErrorClass::Unserved, "{error}");
        assert_eq!(error.address.as_deref(), Some("mode"), "{error}");
        assert!(error.message.contains("executable list"), "{error}");

        let (command, _seccomp) = build(None).expect("a terminal start without a list");
        let argv: Vec<String> = command
            .as_std()
            .get_args()
            .map(|part| part.to_string_lossy().into_owned())
            .collect();
        let separator = argv
            .iter()
            .position(|part| part == "--")
            .expect("bubblewrap's --");
        assert_eq!(
            argv[separator + 1..separator + 3],
            crate::pty::CONTROLLING_TERMINAL_ARGV,
            "{argv:?}"
        );
        println!("exec gate terminal: executed");
    }

    /// Design 35 D28: the operands of a listed start are the variables a start without a list
    /// ends with. A later source replaces an earlier one, as the last `--setenv` of a name
    /// does, and `PWD` is the request's own or absent, as after `env -u PWD`.
    #[test]
    fn the_listed_environment_is_what_setenv_and_the_env_stage_leave() {
        use substrate_wire::BaselineEnvironment::{Lang, Path as BaselinePath};
        let environment = |set: &[(&str, &str)]| substrate_wire::ExecEnvironment {
            allow: vec![Lang, BaselinePath],
            set: set
                .iter()
                .map(|(name, value)| ((*name).to_owned(), (*value).to_owned()))
                .collect(),
        };
        let pairs = |variables: Vec<(String, String)>| -> Vec<String> {
            variables
                .into_iter()
                .map(|(name, value)| format!("{name}={value}"))
                .collect()
        };
        assert_eq!(
            pairs(listed_environment(&environment(&[]), None, false)),
            [
                format!("LANG={}", baseline_value(Lang)),
                format!("PATH={}", baseline_value(BaselinePath)),
            ]
        );
        assert_eq!(
            pairs(listed_environment(
                &environment(&[
                    ("PATH", "/custom"),
                    ("PWD", "/workspace/sub"),
                    ("SSL_CERT_FILE", "/workspace/mine.pem"),
                    ("ZED", ""),
                ]),
                Some("TOKEN=7".to_owned()),
                true,
            )),
            [
                format!("LANG={}", baseline_value(Lang)),
                "PATH=/custom".to_owned(),
                "PWD=/workspace/sub".to_owned(),
                format!("SSL_CERT_FILE={}", substrate_wire::APERTURE_CA_BUNDLE_PATH),
                format!("{}=TOKEN=7", substrate_wire::SECRET_SLOTS_ENV),
                "ZED=".to_owned(),
            ],
            "the request replaces the baseline, the driver's two replace the request"
        );
        assert!(
            listed_environment(
                &substrate_wire::ExecEnvironment {
                    allow: Vec::new(),
                    set: BTreeMap::new(),
                },
                None,
                false
            )
            .is_empty(),
            "no variable, and no PWD of bubblewrap's"
        );
    }

    /// **A start without a list is what it was** (design 35 D5): no helper, no bind, no place
    /// asked, on a runtime that holds a proved gate as on one that holds none. The two argv
    /// lists differ only in the descriptor numbers each build drew.
    #[test]
    fn a_start_without_a_list_builds_the_argv_it_built_before() {
        let root = tempfile::tempdir().expect("a root");
        let (gated, workspace, snapshot) = gated_runtime(root.path(), Some(true));
        let other = tempfile::tempdir().expect("a root");
        let (plain, _, _) = gated_runtime(other.path(), None);
        let access = read_write(&workspace);
        let input = pty_exec_input(&snapshot);
        // What a wire start without the members builds (design 37 § 7).
        let no_list = ExecLists::requested(&input.sandbox).expect("a start without the members");
        let gate = gated
            .gate_start(&no_list, &input, &access, &[], &[], &[])
            .expect("a start without a list asks nothing");
        assert!(gate.is_none(), "a start without a list has no gate");
        let unnumbered = |argv: Vec<String>| -> Vec<String> {
            argv.into_iter()
                .filter(|part| part.parse::<u32>().is_err())
                .collect()
        };
        let with_gate = unnumbered(argv_with(&gated, &input, &access, gate.as_ref()));
        let without = unnumbered(argv_with(&plain, &input, &access, None));
        assert_eq!(with_gate, without);
        assert!(
            !with_gate
                .iter()
                .any(|part| part == "--ro-bind-data" || part.contains("substrate-exec-gate")),
            "{with_gate:?}"
        );
        assert_eq!(
            with_gate[with_gate.len() - 6..],
            ["--", "/usr/bin/env", "-u", "PWD", "--", "/bin/sh"],
            "the program follows env directly: {with_gate:?}"
        );
    }

    /// **A list never runs without its helper** (design 35 D19): a start that carries a list on
    /// a driver without a gate, or with one its probe did not prove, is refused before anything
    /// is dispatched, and a render of it is refused by the same name.
    #[tokio::test]
    async fn a_listed_start_without_a_proved_gate_is_not_dispatched() {
        for gate in [None, Some(false)] {
            let root = tempfile::tempdir().expect("a root");
            let (runtime, workspace, snapshot) = gated_runtime(root.path(), gate);
            let input = pty_exec_input(&snapshot);
            let refused = |error: &crate::DriverError| {
                assert_eq!(error.code, crate::confinement::FACT_UNSERVED, "{error}");
                assert_eq!(error.class, crate::DriverErrorClass::Unserved, "{error}");
                assert_eq!(error.address.as_deref(), Some("exec_subpaths"), "{error}");
            };
            let outcome = runtime
                .start_for_adapter(
                    "ex_listed",
                    &workspace,
                    &input,
                    AdapterStart::default(),
                    ExecLists::listing(&["bin"]),
                )
                .await;
            match outcome {
                DispatchOutcome::NotDispatched(error) => refused(&error),
                _ => panic!("gate {gate:?}: a listed start without a proved gate was dispatched"),
            }
            refused(
                &runtime
                    .render(&workspace, &input, &ExecLists::listing(&["bin"]))
                    .expect_err("a render of a listed start without a proved gate"),
            );
        }
    }

    /// **A start with a list and a terminal is refused where it starts, before admission**
    /// (design 35 D29): `start_inner` answers `session.pty-unserved` for the pair before it
    /// admits or pins anything. The identity is one admission refuses and the workspace does
    /// not exist, so an answer that came after either would name them instead. The same start
    /// without a list goes on to admission, which refuses the identity.
    #[tokio::test]
    async fn a_listed_start_with_a_terminal_is_refused_before_anything_is_pinned() {
        let root = tempfile::tempdir().expect("a root");
        let (runtime, _, snapshot) = gated_runtime(root.path(), Some(true));
        let input = pty_exec_input(&snapshot);
        let terminal = Some(super::PipeSettings {
            capture: substrate_wire::CaptureMode::Recorded,
            input_limit: 1,
            frame_limit: 1,
            queued_frames: 1,
            window: Some(substrate_wire::PtyWindow {
                columns: 80,
                rows: 24,
            }),
        });
        let absent = root.path().join("ws_absent");
        let start = |lists: ExecLists| {
            let (runtime, input, absent) = (&runtime, &input, &absent);
            async move {
                runtime
                    .start_inner(
                        "not an exec identity",
                        absent,
                        &[],
                        input,
                        terminal,
                        AdapterStart::default(),
                        &lists,
                        None,
                    )
                    .await
            }
        };
        let DispatchOutcome::NotDispatched(error) = start(ExecLists::listing(&["bin"])).await
        else {
            panic!("a listed start with a terminal was dispatched");
        };
        assert_eq!(error.code, substrate_wire::SESSION_PTY_UNSERVED, "{error}");
        assert_eq!(error.class, crate::DriverErrorClass::Unserved, "{error}");
        assert_eq!(error.address.as_deref(), Some("mode"), "{error}");
        assert!(!absent.exists(), "the start created its workspace");

        let DispatchOutcome::NotDispatched(error) = start(ExecLists::listing(&[])).await else {
            panic!("a start with an identity admission refuses was dispatched");
        };
        assert_eq!(error.code, "exec.identity-invalid", "{error}");
    }

    /// One kind of declared mount, for the two cases below: how a start declares it at a path,
    /// the code the kind has for a mount the driver owns, the field it is refused at, and
    /// admission's code for a mount at `/`.
    struct DeclaredKind {
        declare: fn(ExecStartInput, &str) -> ExecStartInput,
        owned: &'static str,
        address: &'static str,
        at_the_root: &'static str,
    }

    const DECLARED_KINDS: [DeclaredKind; 3] = [
        DeclaredKind {
            declare: |mut input, mount| {
                input.read_only_roots = vec![substrate_wire::ReadOnlyRoot {
                    host_path: "/opt/tools".to_owned(),
                    mount: mount.to_owned(),
                }];
                input
            },
            owned: substrate_wire::READ_ONLY_ROOT_INVALID,
            address: "read_only_roots",
            at_the_root: substrate_wire::READ_ONLY_ROOT_INVALID,
        },
        DeclaredKind {
            declare: |mut input, mount| {
                input.read_only_files = vec![substrate_wire::ReadOnlyFile {
                    host_path: "/opt/tools/one".to_owned(),
                    mount: mount.to_owned(),
                }];
                input
            },
            owned: substrate_wire::READ_ONLY_FILE_MOUNT_RESERVED,
            address: "read_only_files",
            at_the_root: substrate_wire::READ_ONLY_FILE_PATH_INVALID,
        },
        DeclaredKind {
            declare: |mut input, mount| {
                input.writable_roots = vec![substrate_wire::WritableRoot::Host(
                    substrate_wire::WritableHostRoot {
                        host: "cache".to_owned(),
                        mount: mount.to_owned(),
                    },
                )];
                input
            },
            owned: substrate_wire::EXEC_WRITABLE_ROOT_MOUNT_RESERVED,
            address: "writable_roots",
            at_the_root: substrate_wire::EXEC_WRITABLE_ROOT_MOUNT_INVALID,
        },
    ];

    /// The refusal of a start of `input` with `lists`, under an identity admission refuses or
    /// one it takes.
    async fn not_dispatched(
        runtime: &ProcessRuntime,
        workspace: &Path,
        id: &str,
        input: &ExecStartInput,
        lists: ExecLists,
    ) -> crate::DriverError {
        let outcome = runtime
            .start_for_adapter(id, workspace, input, AdapterStart::default(), lists)
            .await;
        match outcome {
            DispatchOutcome::NotDispatched(error) => error,
            _ => panic!("the start was dispatched"),
        }
    }

    /// **A declared mount at the helper's own path is refused before dispatch on a listed
    /// start** (design 35 D29, rule 7): a read-only root, a read-only file or a writable root at
    /// or beneath `/.substrate-exec-gate` is refused by the code its kind has for a mount the
    /// driver owns, before admission (the identity here is one admission refuses), and a render
    /// of the same start by the same code. A start without a list has no helper: there the path
    /// is admission's to judge, as before, and admission asks the identity first.
    #[tokio::test]
    async fn a_listed_start_with_a_mount_at_the_helpers_is_not_dispatched() {
        const AT: &str = "/.substrate-exec-gate";
        const NO_IDENTITY: &str = "not an exec identity";
        let root = tempfile::tempdir().expect("a root");
        let (runtime, workspace, snapshot) = gated_runtime(root.path(), Some(true));
        for kind in &DECLARED_KINDS {
            for mount in [AT, "/.substrate-exec-gate/inner"] {
                let input = (kind.declare)(pty_exec_input(&snapshot), mount);
                let refused = |error: &crate::DriverError| {
                    assert_eq!(error.code, kind.owned, "{mount}: {error}");
                    assert_eq!(error.class, crate::DriverErrorClass::Refused, "{error}");
                    assert_eq!(error.address.as_deref(), Some(kind.address), "{error}");
                    assert!(error.message.contains(AT), "{error}");
                };
                let listed = ExecLists::listing(&["bin"]);
                refused(&not_dispatched(&runtime, &workspace, NO_IDENTITY, &input, listed).await);
                refused(
                    &runtime
                        .render(&workspace, &input, &ExecLists::listing(&["bin"]))
                        .expect_err("a render of the same start"),
                );
                let unlisted = not_dispatched(
                    &runtime,
                    &workspace,
                    NO_IDENTITY,
                    &input,
                    ExecLists::listing(&[]),
                )
                .await;
                assert_eq!(
                    unlisted.code, "exec.identity-invalid",
                    "{mount}: {unlisted}"
                );
            }
        }
    }

    /// **Rule 7 takes the helper's path and what lies beneath it, and nothing beside or above
    /// it** (design 35 D29). A name that only begins like the helper's is another path: a
    /// listed start with a mount there goes on to admission. The one mount above the helper's
    /// is `/`, which admission refuses for every start, with or without a list, as a path no
    /// declared mount may have.
    #[tokio::test]
    async fn a_mount_beside_or_above_the_helpers_is_admissions_to_judge() {
        let root = tempfile::tempdir().expect("a root");
        let (runtime, workspace, snapshot) = gated_runtime(root.path(), Some(true));
        for kind in &DECLARED_KINDS {
            for mount in [
                "/.substrate-exec-gate2",
                "/.substrate-exec-gates/inner",
                "/opt",
            ] {
                let input = (kind.declare)(pty_exec_input(&snapshot), mount);
                let listed = ExecLists::listing(&["bin"]);
                let error =
                    not_dispatched(&runtime, &workspace, "not an exec identity", &input, listed)
                        .await;
                assert_eq!(error.code, "exec.identity-invalid", "{mount}: {error}");
            }
            let input = (kind.declare)(pty_exec_input(&snapshot), "/");
            for lists in [ExecLists::listing(&["bin"]), ExecLists::listing(&[])] {
                let error = not_dispatched(&runtime, &workspace, "ex_above", &input, lists).await;
                assert_eq!(error.code, kind.at_the_root, "{}: {error}", kind.address);
                assert_eq!(error.address.as_deref(), Some(kind.address), "{error}");
            }
        }
    }

    /// **A deny-list never runs without its proof, nor without an allow-list** (design 35 § 9,
    /// D13): a start that carries one on a driver whose probe proved the allow-list alone is
    /// refused before dispatch naming `exec_denied_paths`, a render of it by the same name, and
    /// a deny-list beside no allow-list by D13's code. With the proof the lists are served.
    #[tokio::test]
    async fn a_start_with_a_deny_list_needs_its_proof_and_an_allow_list() {
        let root = tempfile::tempdir().expect("a root");
        let (runtime, workspace, snapshot) = gated_runtime(root.path(), Some(true));
        let input = pty_exec_input(&snapshot);
        let both = || ExecLists::listing_and_denying(&["bin"], &["bin/tool"]);
        let outcome = runtime
            .start_for_adapter(
                "ex_denied",
                &workspace,
                &input,
                AdapterStart::default(),
                both(),
            )
            .await;
        let DispatchOutcome::NotDispatched(error) = outcome else {
            panic!("a deny-list without its proof was dispatched");
        };
        for error in [
            error,
            runtime
                .render(&workspace, &input, &both())
                .expect_err("a render"),
        ] {
            assert_eq!(error.code, crate::confinement::FACT_UNSERVED, "{error}");
            assert_eq!(error.class, crate::DriverErrorClass::Unserved, "{error}");
            assert_eq!(
                error.address.as_deref(),
                Some("exec_denied_paths"),
                "{error}"
            );
        }
        assert!(!both().is_empty());
        assert!(!ExecLists::listing_and_denying(&[], &["bin/tool"]).is_empty());

        let runtime = runtime.proving_exec_denied_paths(true);
        runtime
            .exec_lists_served(&both())
            .expect("both lists are proved");
        let error = runtime
            .exec_lists_served(&ExecLists::listing_and_denying(&[], &["bin/tool"]))
            .expect_err("a deny-list alone");
        assert_eq!(
            error.code,
            crate::confinement::EXEC_DENIED_PATHS_WITHOUT_SUBPATHS
        );
        assert_eq!(error.class, crate::DriverErrorClass::Refused, "{error}");
    }

    /// **The constructor that reads a start's `sandbox` is written at exactly the three wire
    /// sites** (design 37 § 7, design 35 D22): a wire exec start, a start with Git roots and a
    /// session start, each with its own start's `sandbox`. The constructor of no list, `wire`,
    /// is gone. Outside this module the compiler refuses the call, because
    /// `ExecLists::requested` has no visibility modifier; inside it a fourth site fails here.
    #[test]
    fn the_constructor_that_reads_the_sandbox_is_written_at_exactly_the_three_wire_sites() {
        let source = include_str!("process.rs");
        let production = source
            .split("\n#[cfg(test)]\nmod tests {")
            .next()
            .expect("the code before the tests");
        assert_ne!(production.len(), source.len(), "the tests were not found");
        assert!(
            !production.contains(&["fn ", "wire", "("].concat()),
            "the constructor of no list is in the production source"
        );
        let call = |argument: &str| ["ExecLists", "::", "requested", "(", argument, ")"].concat();
        assert_eq!(
            production
                .matches(&["ExecLists", "::", "requested", "("].concat())
                .count(),
            3,
            "ExecLists::requested is written at another number of sites than the three wire paths"
        );
        assert_eq!(production.matches(&call("&input.sandbox")).count(), 2);
        assert_eq!(production.matches(&call("&input.exec.sandbox")).count(), 1);
        // And it stays private to this module: no `pub` in front of it.
        let definition = ["\n    fn ", "requested", "("].concat();
        assert_eq!(production.matches(&definition).count(), 1);
        assert!(!production.contains(&["pub(crate) fn ", "requested", "("].concat()));
        assert!(!production.contains(&["pub fn ", "requested", "("].concat()));
    }

    /// **A wire start's refused entry is addressed at the wire's member, an adapter start's at
    /// the profile's** (design 37 § 6, amended): the driver's own answers to a list it cannot
    /// serve, on the same runtime and the same start, once with the lists in the start's
    /// `sandbox` and once in the adapter's `ExecLists`. A present and empty allow-list is the
    /// daemon's row 2, answered by the driver too, never taken for no list.
    #[tokio::test]
    async fn a_wire_start_is_refused_at_the_wire_members_and_an_adapter_start_at_the_profiles() {
        async fn wire(runtime: &ProcessRuntime, input: &ExecStartInput) -> crate::DriverError {
            let DispatchOutcome::NotDispatched(error) = runtime
                .start("ex_wire", Path::new("/nonexistent"), input)
                .await
            else {
                panic!("a wire start the driver cannot serve was dispatched");
            };
            error
        }
        async fn adapter(
            runtime: &ProcessRuntime,
            input: &ExecStartInput,
            lists: ExecLists,
        ) -> crate::DriverError {
            not_dispatched(
                runtime,
                Path::new("/nonexistent"),
                "ex_adapter",
                input,
                lists,
            )
            .await
        }
        let assert_at = |error: &crate::DriverError, code: &str, address: &str| {
            assert_eq!(error.code, code, "{error}");
            assert_eq!(error.address.as_deref(), Some(address), "{error}");
        };
        let root = tempfile::tempdir().expect("a root");
        let (runtime, _, snapshot) = gated_runtime(root.path(), None);
        let mut listed = pty_exec_input(&snapshot);
        listed.sandbox.exec_subpaths = Some(vec!["bin".to_owned()]);
        let fact = crate::confinement::FACT_UNSERVED;
        // Row 4 on the wire: `exec_lists_fact_refusal`'s code, address and message for the
        // property not proved; the adapter API keeps its own sentence.
        let fact_message = |property: substrate_wire::ConfinementProperty| {
            let [_, row] = substrate_wire::CONFINEMENT_UNSERVED_REFUSALS;
            row.message.replace("{name}", property.name())
        };
        let error = wire(&runtime, &listed).await;
        assert_at(&error, fact, "sandbox.exec_subpaths");
        assert_eq!(
            error.message,
            fact_message(substrate_wire::ConfinementProperty::ExecSubpaths)
        );
        let error = adapter(&runtime, &listed, ExecLists::listing(&["bin"])).await;
        assert_at(&error, fact, "exec_subpaths");
        assert_eq!(
            error.message,
            "This host did not prove an executable allow-list, so a run that carries one is not \
             started."
        );

        let root = tempfile::tempdir().expect("a root");
        let (runtime, _, snapshot) = gated_runtime(root.path(), Some(true));
        let mut both = pty_exec_input(&snapshot);
        both.sandbox.exec_subpaths = Some(vec!["bin".to_owned()]);
        both.sandbox.exec_denied_paths = vec!["bin/tool".to_owned()];
        let error = wire(&runtime, &both).await;
        assert_at(&error, fact, "sandbox.exec_denied_paths");
        assert_eq!(
            error.message,
            fact_message(substrate_wire::ConfinementProperty::ExecDeniedPaths)
        );
        let error = adapter(
            &runtime,
            &both,
            ExecLists::listing_and_denying(&["bin"], &["bin/tool"]),
        )
        .await;
        assert_at(&error, fact, "exec_denied_paths");
        assert_eq!(
            error.message,
            "This host did not prove an executable deny-list, so a run that carries one is not \
             started."
        );

        // Row 3 on the wire: the table's fixed message; the adapter API keeps its own.
        let runtime = runtime.proving_exec_denied_paths(true);
        let mut alone = pty_exec_input(&snapshot);
        alone.sandbox.exec_denied_paths = vec!["bin/tool".to_owned()];
        let without = crate::confinement::EXEC_DENIED_PATHS_WITHOUT_SUBPATHS;
        let error = wire(&runtime, &alone).await;
        assert_at(&error, without, "sandbox.exec_denied_paths");
        let [_, row, ..] = substrate_wire::EXEC_LIST_REFUSALS;
        assert_eq!(Some(error.message.as_str()), row.message, "{error}");
        let error = adapter(
            &runtime,
            &alone,
            ExecLists::listing_and_denying(&[], &["bin/tool"]),
        )
        .await;
        assert_at(&error, without, "exec_denied_paths");
        assert_eq!(
            error.message,
            "A run with an executable deny-list needs an allow-list beside it."
        );

        let mut empty = pty_exec_input(&snapshot);
        empty.sandbox.exec_subpaths = Some(Vec::new());
        let error = wire(&runtime, &empty).await;
        let [row, ..] = substrate_wire::EXEC_LIST_REFUSALS;
        assert_at(&error, row.code, "sandbox.exec_subpaths");
        assert_eq!(error.class, crate::DriverErrorClass::Refused, "{error}");
        assert_eq!(Some(error.message.as_str()), row.message, "{error}");
    }

    /// **A wire start's lists are held to their wire bounds by the driver too, before any entry
    /// is located** (design 37 § 2, row 1 of § 6): more than `MAX_EXEC_SUBPATHS` or
    /// `MAX_EXEC_DENIED_PATHS` entries, or an entry over `MAX_EXEC_LIST_ENTRY_BYTES`, is request
    /// shape, `request.schema-invalid` at the member, as the driver answers the shape of
    /// `sandbox.requires` (`admit_requires_shape`) and of every other wire member it re-checks.
    /// Asked on a runtime that proved both lists and a workspace that exists, so nothing but the
    /// bound can refuse the start first.
    #[tokio::test]
    async fn a_wire_start_over_a_list_bound_is_request_shape_before_any_entry_is_located() {
        let root = tempfile::tempdir().expect("a root");
        let (runtime, workspace, snapshot) = gated_runtime(root.path(), Some(true));
        let runtime = runtime.proving_exec_denied_paths(true);
        let many = |count: usize| {
            (0..count)
                .map(|index| format!("e{index}"))
                .collect::<Vec<_>>()
        };
        let mut over_allow = pty_exec_input(&snapshot);
        over_allow.sandbox.exec_subpaths = Some(many(substrate_wire::MAX_EXEC_SUBPATHS + 1));
        let mut over_deny = pty_exec_input(&snapshot);
        over_deny.sandbox.exec_subpaths = Some(vec!["bin".to_owned()]);
        over_deny.sandbox.exec_denied_paths = many(substrate_wire::MAX_EXEC_DENIED_PATHS + 1);
        let mut long_entry = pty_exec_input(&snapshot);
        long_entry.sandbox.exec_subpaths = Some(vec![
            "e".repeat(substrate_wire::MAX_EXEC_LIST_ENTRY_BYTES + 1),
        ]);
        for (case, input, address) in [
            ("65 allow entries", &over_allow, "sandbox.exec_subpaths"),
            ("65 deny entries", &over_deny, "sandbox.exec_denied_paths"),
            (
                "an entry of 4096 bytes",
                &long_entry,
                "sandbox.exec_subpaths",
            ),
        ] {
            let DispatchOutcome::NotDispatched(error) =
                runtime.start("ex_bound", &workspace, input).await
            else {
                panic!("{case}: a wire start over a list bound was dispatched");
            };
            assert_eq!(
                (error.code, error.address.as_deref()),
                ("request.schema-invalid", Some(address)),
                "{case}: {error}"
            );
        }
    }

    /// **The base view carries `/etc/alternatives`** (issue #223, ADR 0049 decision 1): on a
    /// Debian-family host `/usr/bin/cc` is a link into it, so without it `cc`, `awk` and every
    /// other alternatives link dangle and no Rust build links. Read-only and only when the host
    /// has one, as `/bin`, `/lib` and `/lib64`; nothing else of `/etc` joins the view.
    ///
    /// Portable: `command` builds an argv and spawns nothing.
    #[test]
    fn the_exec_argv_binds_etc_alternatives_read_only() {
        let root = tempfile::tempdir().expect("root");
        let argv = base_view_argv(HostConfig::minimum(root.path()), root.path());
        assert!(
            argv.windows(3).any(|window| window
                == ["--ro-bind-try", "/etc/alternatives", "/etc/alternatives"]),
            "the exec argv does not bind /etc/alternatives read-only: {argv:?}"
        );
        assert!(
            !argv.iter().any(|part| part == "/etc"),
            "the exec argv binds the whole of /etc: {argv:?}"
        );
    }

    /// **`/tmp` takes the operator's size** (issue #224, ADR 0049 decision 2): `--size N` right
    /// before `--tmpfs /tmp` when `tmp_bytes` is set, and no `--size` at all when it is absent, so
    /// an unset size keeps the kernel default it always had.
    #[test]
    fn the_exec_argv_sizes_tmp_only_when_the_operator_set_a_size() {
        let root = tempfile::tempdir().expect("root");
        let mut config = HostConfig::minimum(root.path());
        config.tmp_bytes = Some(64 * 1_048_576);
        let argv = base_view_argv(config, root.path());
        assert!(
            argv.windows(4)
                .any(|window| window == ["--size", "67108864", "--tmpfs", "/tmp"]),
            "the exec argv does not size /tmp: {argv:?}"
        );
        let bare = tempfile::tempdir().expect("root");
        let argv = base_view_argv(HostConfig::minimum(bare.path()), bare.path());
        assert!(
            argv.windows(2).any(|window| window == ["--tmpfs", "/tmp"]),
            "the exec argv has no /tmp: {argv:?}"
        );
        assert!(
            !argv.iter().any(|part| part == "--size"),
            "an unset size reaches the argv: {argv:?}"
        );
    }

    /// **The exec argv carries the posture** — asserted on the argv the driver builds.
    ///
    /// This is the case review finding 6 needed and the one the first round did not have. The
    /// check that stood here read the crate's sources, proved the constant was written once with
    /// both halves, and never read whether any argv *used* it: deleting the single splice in
    /// `ProcessRuntime::command` put the tree back in the finding's exact shape — every other
    /// sandbox right, the exec one wrong — and left that check green. This reads
    /// `Command::get_args`, so the same deletion is red here.
    ///
    /// Portable. `ProcessRuntime::command` builds an argv and spawns nothing, so no delegated
    /// cgroup and no backend on disk are needed to observe what it built.
    #[test]
    fn the_exec_argv_carries_the_user_namespace_posture() {
        let root = tempfile::tempdir().expect("root");
        let workspace = root.path().join("ws_test");
        std::fs::create_dir(&workspace).expect("workspace");
        let cgroup_root = root.path().join("cgroups");
        std::fs::create_dir(&cgroup_root).expect("cgroup root");
        let snapshot = format!("sha256:{}", "7".repeat(64));
        let mut config = HostConfig::minimum(root.path());
        config.cgroup_root = Some(cgroup_root);
        let capability = CapabilitySnapshot {
            snapshot: snapshot.clone(),
            driver: HostDriverKind::Host,
            driver_version: "test".to_owned(),
            config_generation: 1,
            probed_at: chrono::Utc::now(),
            valid_until: None,
            facts: CapabilityFacts::default(),
            withheld: Vec::new(),
        };
        let runtime = ProcessRuntime::new(config, capability).expect("runtime");
        let slots = crate::secrets::SecretSlotSet::acquire(&[], &[]).expect("no slots");
        let sync = std::fs::File::open("/dev/null").expect("a barrier descriptor");
        let pinned = crate::fs::pin_workspace_directory(&workspace).expect("pinned workspace");
        let access = ProcessRuntime::prepare_workspace_access(
            &pinned,
            &substrate_wire::WorkspaceAccess::ReadWrite,
        )
        .expect("read-write access");
        let (command, seccomp) = runtime
            .command(
                &pty_exec_input(&snapshot),
                sync.as_raw_fd(),
                ChildChannel::Quiet,
                None,
                &slots,
                None,
                None,
                None,
                &access,
                &[],
                &[],
                &[],
                None,
                None,
            )
            .expect("the exec argv builds");
        let argv: Vec<String> = command
            .as_std()
            .get_args()
            .map(|part| part.to_string_lossy().into_owned())
            .collect();
        // The read-write default binds the pinned descriptor, never a path a link could redirect.
        let mount = argv
            .windows(3)
            .find(|window| window[2] == "/workspace")
            .expect("the exec argv mounts /workspace");
        assert_eq!(mount[0], "--bind-fd", "{argv:?}");
        assert_eq!(mount[1], access.raw_fds()[0].to_string(), "{argv:?}");
        assert!(
            !argv.iter().any(|part| part == workspace.to_str().unwrap()),
            "the workspace path reaches the argv: {argv:?}"
        );
        for option in USER_NAMESPACE_ARGV {
            assert!(
                argv.iter().any(|part| part == option),
                "the exec argv does not carry {option}, so a confined process can nest a user \
                 namespace: {argv:?}"
            );
        }
        // The seccomp program bubblewrap reads lies above every number a slot may be declared at,
        // and is close-on-exec here: only the exec child's `pre_exec` makes it inheritable.
        let seccomp_fd: RawFd = argv
            .iter()
            .position(|part| part == "--seccomp")
            .and_then(|at| argv.get(at + 1))
            .and_then(|value| value.parse().ok())
            .expect("the exec argv names its seccomp descriptor");
        assert!(
            seccomp_fd > RawFd::try_from(substrate_wire::MAX_SECRET_SLOT_FD).unwrap(),
            "the seccomp program sits at {seccomp_fd}, inside the secret-slot range"
        );
        assert_eq!(seccomp_fd, seccomp.as_raw_fd());
        assert_cloexec(seccomp_fd);
    }

    /// Design 26 § 1: bubblewrap starts the program in the requested directory, after every mount,
    /// and in the workspace when the start names none.
    #[test]
    fn the_exec_argv_starts_the_program_in_the_requested_directory() {
        let root = tempfile::tempdir().expect("root");
        let workspace = root.path().join("ws_test");
        std::fs::create_dir(&workspace).expect("workspace");
        let snapshot = format!("sha256:{}", "7".repeat(64));
        let mut config = HostConfig::minimum(root.path());
        config.cgroup_root = Some(root.path().to_path_buf());
        let capability = CapabilitySnapshot {
            snapshot: snapshot.clone(),
            driver: HostDriverKind::Host,
            driver_version: "test".to_owned(),
            config_generation: 1,
            probed_at: chrono::Utc::now(),
            valid_until: None,
            facts: CapabilityFacts::default(),
            withheld: Vec::new(),
        };
        let runtime = ProcessRuntime::new(config, capability).expect("runtime");
        let slots = crate::secrets::SecretSlotSet::acquire(&[], &[]).expect("no slots");
        let sync = std::fs::File::open("/dev/null").expect("a barrier descriptor");
        let pinned = crate::fs::pin_workspace_directory(&workspace).expect("pinned workspace");
        let access = ProcessRuntime::prepare_workspace_access(
            &pinned,
            &substrate_wire::WorkspaceAccess::ReadWrite,
        )
        .expect("read-write access");
        for (workdir, expected) in [
            (None, "/workspace"),
            (Some("/workspace/src"), "/workspace/src"),
        ] {
            let mut input = pty_exec_input(&snapshot);
            input.workdir = workdir.map(str::to_owned);
            let (command, _seccomp) = runtime
                .command(
                    &input,
                    sync.as_raw_fd(),
                    ChildChannel::Quiet,
                    None,
                    &slots,
                    None,
                    None,
                    None,
                    &access,
                    &[],
                    &[],
                    &[],
                    None,
                    None,
                )
                .expect("the exec argv builds");
            let argv: Vec<String> = command
                .as_std()
                .get_args()
                .map(|part| part.to_string_lossy().into_owned())
                .collect();
            let chdir: Vec<usize> = argv
                .iter()
                .enumerate()
                .filter_map(|(at, part)| (part == "--chdir").then_some(at))
                .collect();
            assert_eq!(chdir.len(), 1, "one --chdir: {argv:?}");
            assert_eq!(argv[chdir[0] + 1], expected, "{argv:?}");
            let workspace_mount = argv
                .iter()
                .position(|part| part == "/workspace")
                .expect("the workspace mount");
            assert!(
                workspace_mount < chdir[0],
                "the directory is resolved after the mounts: {argv:?}"
            );
        }
    }

    fn assert_cloexec(descriptor: RawFd) {
        // SAFETY: reads the flags of a live descriptor.
        let flags = unsafe { libc::fcntl(descriptor, libc::F_GETFD) };
        assert!(
            flags >= 0 && flags & libc::FD_CLOEXEC != 0,
            "descriptor {descriptor} is inheritable by every spawn of this process"
        );
    }

    /// A declared read-only root reaches bubblewrap as the descriptor admission opened, never as
    /// its host path, which a rename and a symlink could redirect between admission and the mount
    /// (`story:read-only-roots-bound-by-descriptor`, design 26 § 3).
    ///
    /// Portable, for the reason the user-namespace case above is.
    #[test]
    fn the_exec_argv_binds_each_read_only_root_by_its_pinned_descriptor() {
        let root = tempfile::tempdir().expect("root");
        let workspace = root.path().join("ws_test");
        std::fs::create_dir(&workspace).expect("workspace");
        let cgroup_root = root.path().join("cgroups");
        std::fs::create_dir(&cgroup_root).expect("cgroup root");
        let host = std::fs::canonicalize(root.path())
            .expect("canonical root")
            .join("declared-root");
        std::fs::create_dir(&host).expect("declared root");
        let host_text = host.to_str().expect("UTF-8 root").to_owned();
        let snapshot = format!("sha256:{}", "7".repeat(64));
        let mut config = HostConfig::minimum(root.path());
        config.cgroup_root = Some(cgroup_root);
        let capability = CapabilitySnapshot {
            snapshot: snapshot.clone(),
            driver: HostDriverKind::Host,
            driver_version: "test".to_owned(),
            config_generation: 1,
            probed_at: chrono::Utc::now(),
            valid_until: None,
            facts: CapabilityFacts::default(),
            withheld: Vec::new(),
        };
        let runtime = ProcessRuntime::new(config, capability).expect("runtime");
        let mut input = pty_exec_input(&snapshot);
        input.read_only_roots = vec![substrate_wire::ReadOnlyRoot {
            host_path: host_text.clone(),
            mount: "/opt/root".to_owned(),
        }];
        let roots = ProcessRuntime::admit_read_only_roots(
            &input.read_only_roots,
            Some(&substrate_wire::ReadOnlyRootFacts {
                max_roots: substrate_wire::MAX_READ_ONLY_ROOTS,
            }),
        )
        .expect("admitted root");
        let slots = crate::secrets::SecretSlotSet::acquire(&[], &[]).expect("no slots");
        let sync = std::fs::File::open("/dev/null").expect("a barrier descriptor");
        let pinned = crate::fs::pin_workspace_directory(&workspace).expect("pinned workspace");
        let access = ProcessRuntime::prepare_workspace_access(
            &pinned,
            &substrate_wire::WorkspaceAccess::ReadWrite,
        )
        .expect("read-write access");
        let (command, _seccomp) = runtime
            .command(
                &input,
                sync.as_raw_fd(),
                ChildChannel::Quiet,
                None,
                &slots,
                None,
                None,
                None,
                &access,
                &[],
                &roots,
                &[],
                None,
                None,
            )
            .expect("the exec argv builds");
        let argv: Vec<String> = command
            .as_std()
            .get_args()
            .map(|part| part.to_string_lossy().into_owned())
            .collect();
        assert!(
            !argv.iter().any(|part| part.contains(&host_text)),
            "the root host path reaches the argv: {argv:?}"
        );
        let bind = argv
            .windows(3)
            .find(|window| window[2] == "/opt/root")
            .expect("the exec argv mounts the declared root");
        assert_eq!(bind[0], "--ro-bind-fd", "{argv:?}");
        let descriptor: RawFd = bind[1].parse().expect("a descriptor number");
        assert!(
            descriptor > RawFd::try_from(substrate_wire::MAX_SECRET_SLOT_FD).unwrap(),
            "the root descriptor sits at {descriptor}, inside the secret-slot range"
        );
        assert_eq!(descriptor, roots[0].raw_fd(), "{argv:?}");
        assert_cloexec(descriptor);
    }

    /// `story:host-admit-checks-the-read-only-roots-fact`: the driver itself refuses a start
    /// naming a read-only root when its own capability snapshot lacks `exec.read-only-roots`,
    /// with the daemon's code, class, address and message (`check_read_only_roots` in the daemon's
    /// `app/operations.rs`), so an embedder that reaches the driver without the daemon is refused
    /// too. Called through the driver's public `start`; portable, nothing runs.
    #[tokio::test]
    async fn the_driver_refuses_read_only_roots_its_snapshot_does_not_publish() {
        let root = tempfile::tempdir().expect("root");
        let workspaces = root.path().join("workspaces");
        let workspace = workspaces.join("ws_test");
        std::fs::create_dir_all(&workspace).expect("workspace");
        let host = std::fs::canonicalize(root.path())
            .expect("canonical root")
            .join("declared-root");
        std::fs::create_dir(&host).expect("declared root");
        let snapshot = format!("sha256:{}", "7".repeat(64));
        let capability = |facts: CapabilityFacts| CapabilitySnapshot {
            snapshot: snapshot.clone(),
            driver: HostDriverKind::Host,
            driver_version: "test".to_owned(),
            config_generation: 1,
            probed_at: chrono::Utc::now(),
            valid_until: None,
            facts,
            withheld: Vec::new(),
        };
        let mut input = pty_exec_input(&snapshot);
        input.read_only_roots = vec![substrate_wire::ReadOnlyRoot {
            host_path: host.to_str().expect("UTF-8 root").to_owned(),
            mount: "/opt/root".to_owned(),
        }];

        let unpublished = ProcessRuntime::new(
            HostConfig::minimum(&workspaces),
            capability(CapabilityFacts::default()),
        )
        .expect("runtime");
        let DispatchOutcome::NotDispatched(refused) =
            unpublished.start("ex_test", &workspace, &input).await
        else {
            panic!("a start naming an unpublished read-only root is refused before dispatch");
        };
        assert_eq!(refused.code, "exec.sandbox-unavailable");
        assert_eq!(refused.class, crate::DriverErrorClass::Unserved);
        assert_eq!(refused.address.as_deref(), Some("read_only_roots"));
        assert_eq!(
            refused.message,
            "This host does not publish exec.read-only-roots, so no declared read-only root can \
             be bound."
        );

        // The control: the same start on a host that publishes the fact passes this check.
        let published = ProcessRuntime::new(
            HostConfig::minimum(&workspaces),
            capability(CapabilityFacts {
                exec_read_only_roots: Some(substrate_wire::ReadOnlyRootFacts {
                    max_roots: substrate_wire::MAX_READ_ONLY_ROOTS,
                }),
                ..CapabilityFacts::default()
            }),
        )
        .expect("runtime");
        if let Err(error) = published.admit("ex_test", &workspace, &[], &input) {
            assert_ne!(
                error.address.as_deref(),
                Some("read_only_roots"),
                "a published fact admits the root: {} {}",
                error.code,
                error.message
            );
        }

        // An invalid root is still refused by shape first, whatever the fact says (the daemon's
        // order: 422 before 501).
        input.read_only_roots[0].host_path = "relative".to_owned();
        let DispatchOutcome::NotDispatched(invalid) =
            unpublished.start("ex_test", &workspace, &input).await
        else {
            panic!("an invalid root is refused before dispatch");
        };
        assert_eq!(invalid.code, substrate_wire::READ_ONLY_ROOT_INVALID);
    }

    /// The launch barrier and the info pipe end bubblewrap uses sit above the slot range,
    /// close-on-exec, and the parent-side ends are close-on-exec too.
    #[test]
    fn every_bubblewrap_pipe_end_sits_above_the_secret_slot_range() {
        let ceiling = RawFd::try_from(substrate_wire::MAX_SECRET_SLOT_FD).unwrap();
        for role in ["launch barrier", "info pipe"] {
            let (read, write) = pipe().expect("a pipe");
            assert_cloexec(read.as_raw_fd());
            assert_cloexec(write.as_raw_fd());
            let raised = bubblewrap_descriptor(read, role).expect("raised");
            assert!(
                raised.as_raw_fd() > ceiling,
                "{role} at {}",
                raised.as_raw_fd()
            );
            assert_cloexec(raised.as_raw_fd());
        }
    }

    /// The residual check: a descriptor bubblewrap inherits inside `3..=MAX_SECRET_SLOT_FD` is a
    /// named refusal before the spawn, whether or not a slot is declared at it.
    #[test]
    fn a_driver_descriptor_inside_the_slot_range_is_refused_before_the_spawn() {
        let ceiling = RawFd::try_from(substrate_wire::MAX_SECRET_SLOT_FD).unwrap();
        for low in [3, 10, 12, ceiling] {
            let error = inherited_clear_of_slots(&[ceiling + 5, low], &[(ceiling + 9, low)])
                .expect_err("a slot target on a driver descriptor");
            assert_eq!(error.code, "exec.spawn-failed");
            let error = inherited_clear_of_slots(&[low], &[])
                .expect_err("a driver descriptor in the slot range");
            assert!(
                error.message.contains("secret-slot range"),
                "{}",
                error.message
            );
        }
        inherited_clear_of_slots(
            &[ceiling + 1, ceiling + 2],
            &[(ceiling + 3, 3), (ceiling + 4, ceiling)],
        )
        .expect("descriptors above the slot range are clear of every placement");
    }

    /// A forked child that cannot join its cgroup does not execute: the refused write is the
    /// spawn's own error, and the program never ran. The descriptor here is open for reading
    /// only, so the one write `join_cgroup` makes is refused.
    #[test]
    fn a_child_that_cannot_join_its_cgroup_does_not_execute() {
        use std::os::unix::process::CommandExt as _;

        let directory = tempfile::tempdir().unwrap();
        let ran = directory.path().join("ran");
        let unwritable = File::open("/dev/null").expect("a descriptor open for reading only");
        let procs = unwritable.as_raw_fd();
        let mut command = std::process::Command::new("/bin/sh");
        command.arg("-c").arg(r#": >"$0""#).arg(&ran);
        // SAFETY: the closure makes one async-signal-safe write on a descriptor this test holds
        // open across the fork, and allocates nothing.
        unsafe {
            command.pre_exec(move || super::join_cgroup(procs));
        }
        let error = command
            .spawn()
            .expect_err("a child outside its cgroup was executed");
        assert_eq!(error.raw_os_error(), Some(libc::EBADF), "{error}");
        assert!(!ran.exists(), "the program ran without joining its cgroup");
    }

    /// The descriptor the leader joins through is never a standard one, and no slot placement
    /// can stand on it: wherever the open landed, what `open_procs` hands back lies above the
    /// secret-slot range and is close-on-exec. `std` installs the child's standard streams at
    /// 0 to 2 before `pre_exec`, so a join descriptor at one of those numbers would be written
    /// to as that stream.
    #[test]
    fn the_join_descriptor_is_above_the_slot_range_and_close_on_exec() {
        let directory = tempfile::tempdir().unwrap();
        std::fs::write(directory.path().join("cgroup.procs"), b"").expect("cgroup.procs");
        let cgroup = super::Cgroup::at(directory.path().to_path_buf(), "substrate-ex_join".into());
        let ceiling = RawFd::try_from(substrate_wire::MAX_SECRET_SLOT_FD).unwrap();
        let procs = cgroup.open_procs().expect("the join descriptor");
        assert!(
            procs.as_raw_fd() > ceiling,
            "the join descriptor {} is a standard descriptor or inside the slot range",
            procs.as_raw_fd()
        );
        assert_cloexec(procs.as_raw_fd());
    }

    /// The same claim for the three sandboxes this module's neighbours open: both pty probes and
    /// the egress probe, each observed through the recording backend.
    ///
    /// `probe.rs` owns the other three; its own case asserts them, because those functions are
    /// private to that module. **All eight of the crate's bubblewrap argv lists are asserted as
    /// built**, by five cases: this one, `probe.rs`'s twin,
    /// `the_exec_argv_carries_the_user_namespace_posture`,
    /// `probe.rs::the_confinement_floor_probe_asks_for_and_asserts_a_non_nestable_user_namespace`
    /// and `egress.rs::the_throwaway_sandbox_these_cases_open_carries_the_user_namespace_posture`.
    /// The last two read a builder's return value instead of driving a spawn, which is how the
    /// two argv lists that cannot be pointed at a recorder are still observed. The image-view
    /// probe's argv (ADR 0055) is asserted the same way by
    /// `image_view_tests::the_image_view_probe_carries_the_posture_and_no_host_system_path`.
    ///
    /// The source scan below is **not** a fallback for any of them, and an earlier revision of
    /// this comment wrongly said it was. It asserts that one line carries the literal, and every
    /// argv carries the constant instead — so deleting a splice changes neither its site count
    /// nor its stray list. **It detects an added spelling and never a removed splice, at any
    /// site.**
    #[test]
    fn every_probe_sandbox_carries_the_user_namespace_posture() {
        let directory = tempfile::tempdir().expect("a scratch root");
        // Each probe records through a backend of its own and runs on a thread of its own.
        let recorder = |name: &str| {
            let scratch = directory.path().join(name);
            std::fs::create_dir(&scratch).expect("a scratch directory of the probe's own");
            recording_backend(&scratch)
        };
        let (terminal_backend, terminal_log) = recorder("terminal");
        let (hangup_backend, hangup_log) = recorder("hangup");
        let (aperture_backend, aperture_log) = recorder("aperture");
        let (terminal, hangup, aperture) = std::thread::scope(|scope| {
            let terminal = scope.spawn(|| crate::pty::mechanism_is_provable(&terminal_backend));
            let hangup = scope.spawn(|| crate::pty::observe_sandboxed_hangup(&hangup_backend));
            let aperture = scope.spawn(|| crate::egress::mechanism_is_provable(&aperture_backend));
            (
                terminal.join().expect("the terminal probe"),
                hangup.join().expect("the hangup probe"),
                aperture.join().expect("the egress probe"),
            )
        });
        assert!(
            !terminal,
            "a backend that records and refuses cannot prove a terminal"
        );
        assert_eq!(
            hangup, None,
            "a backend that records and refuses cannot prove a hangup"
        );
        assert!(
            !aperture,
            "a backend that records and refuses cannot prove an aperture"
        );
        let sandboxes: Vec<Vec<String>> = [terminal_log, hangup_log, aperture_log]
            .iter()
            .flat_map(|log| recorded_sandboxes(log))
            .collect();
        assert_recorded_posture("the two pty probes and the egress probe", &sandboxes, 3);
    }

    /// The secondary guard, and the only one that can see a site no case drives: **no source file
    /// of this crate spells a user namespace except the one constant.**
    ///
    /// It is secondary because it cannot see whether an argv uses the constant — that is what the
    /// cases above are for. What it can see is a *new* sandbox, and the four other spellings
    /// bubblewrap 0.11.2 accepts for one: `--unshare-all` ("unshare every namespace we support by
    /// default", which includes the user namespace), `--unshare-user-try`, `--userns FD` and
    /// `--userns2 FD`. None of them contains `--unshare-user` followed by a quote, and the needle
    /// for `--userns` does not match `--userns2` either, so a check that looked only for those
    /// would let a ninth sandbox in under any of the four. `--userns2` is in the set although
    /// nothing here reaches it: bubblewrap parses and *attempts* it beside
    /// `--unshare-user --disable-userns` rather than refusing the combination, and design 10
    /// (`:98-99`) already records it. They are refused outright rather than paired, because none
    /// is used in this crate and adopting one is a change to the confinement floor, not a spelling
    /// choice.
    ///
    /// `src/` is walked recursively: `read_dir` alone stops at the top level, so a future
    /// `src/sandbox/mod.rs` would never be read.
    ///
    /// Every needle is assembled with `concat!` so that this case is not itself a site.
    #[test]
    fn the_user_namespace_posture_is_written_in_exactly_one_place() {
        const UNSHARE_USER: &str = concat!("\"--unshare-", "user\"");
        const DISABLE_USERNS: &str = concat!("\"--disable-", "userns\"");
        /// The spellings that also put a child in a user namespace, and are used nowhere here.
        const OTHER_SPELLINGS: [&str; 4] = [
            concat!("\"--unshare-", "all\""),
            concat!("\"--unshare-", "user-try\""),
            concat!("\"--", "userns\""),
            concat!("\"--", "userns2\""),
        ];
        /// How far below the `--unshare-user` literal the posture's other half may sit.
        const WINDOW: usize = 3;

        let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
        let mut files = Vec::new();
        let mut pending = vec![root.clone()];
        while let Some(directory) = pending.pop() {
            for entry in std::fs::read_dir(&directory).expect("the host crate's own sources") {
                let path = entry.expect("a source directory entry").path();
                if path.is_dir() {
                    pending.push(path);
                } else if path.extension().is_some_and(|kind| kind == "rs") {
                    files.push(path);
                }
            }
        }
        files.sort();
        assert!(
            files.len() >= 8,
            "the walk found {} sources; the crate has more than that, so it read the wrong tree",
            files.len()
        );

        let mut sites = Vec::new();
        let mut strays = Vec::new();
        for file in files {
            let text = std::fs::read_to_string(&file).expect("read a host source");
            let name = file
                .strip_prefix(&root)
                .unwrap_or(&file)
                .to_string_lossy()
                .into_owned();
            let lines: Vec<&str> = text.lines().collect();
            for (offset, line) in lines.iter().enumerate() {
                if line.contains(UNSHARE_USER) {
                    let paired = lines[offset..lines.len().min(offset + WINDOW)]
                        .iter()
                        .any(|near| near.contains(DISABLE_USERNS));
                    sites.push((format!("{name}:{}", offset + 1), paired));
                }
                for spelling in OTHER_SPELLINGS {
                    if line.contains(spelling) {
                        strays.push(format!("{name}:{} {spelling}", offset + 1));
                    }
                }
            }
        }

        assert_eq!(
            strays,
            Vec::<String>::new(),
            "a sandbox spelled a user namespace some other way; every one of these creates one \
             and none of them is closed by --disable-userns on its own, so adopting one is a \
             change to the confinement floor and needs this case changed with it"
        );
        let labels: Vec<&str> = sites.iter().map(|(label, _)| label.as_str()).collect();
        assert_eq!(
            sites.len(),
            1,
            "the user-namespace posture is written out at {} sites; one constant spliced into \
             every argv is what keeps a sandbox from being added without it: {labels:?}",
            sites.len()
        );
        assert!(
            sites[0].0.starts_with("process.rs:"),
            "the posture belongs beside the exec argv it governs, not at {}",
            sites[0].0
        );
        assert!(
            sites[0].1,
            "the one declaration at {} does not pair --unshare-user with --disable-userns, so \
             every sandbox in this crate lets a confined process nest a user namespace",
            sites[0].0
        );
    }
}

/// Adversary cases for `story:an-unknown-exec-is-killed-again-before-restart`, wave 2026-10-23.
///
/// The unit's own delegated case installs the `cgroup_unproven` flag by hand; nothing drives
/// `run_child` into an unproven cgroup. This module does, so the line that raises the flag is
/// under test.
#[cfg(test)]
mod adversary_unknown_exec_retry {
    use std::os::unix::process::ExitStatusExt as _;
    use std::time::Duration;

    use substrate_wire::{
        CapabilityFacts, CapabilitySnapshot, CgroupLimitFacts, ExecEnvironment, ExecLimits,
        ExecStartInput, ExecState, HostDriverKind, NamespaceFacts, NetworkMode, SandboxProfile,
    };

    use super::ProcessRuntime;
    use crate::{DispatchOutcome, HostConfig};

    fn delegated(name: &str) -> Option<std::path::PathBuf> {
        let root = std::path::PathBuf::from(std::env::var_os("SUBSTRATE_VECTORS_CGROUP_ROOT")?);
        let path = root.join(format!("host-pty-{name}"));
        if path.is_dir() {
            let _replaced = std::fs::remove_dir_all(&path);
        }
        std::fs::create_dir(&path).ok()?;
        let controllers = "+cpu +memory +pids";
        std::fs::write(root.join("cgroup.subtree_control"), controllers).ok()?;
        std::fs::write(path.join("cgroup.subtree_control"), controllers).ok()?;
        Some(path)
    }

    fn capability(snapshot: &str) -> CapabilitySnapshot {
        CapabilitySnapshot {
            snapshot: snapshot.to_owned(),
            driver: HostDriverKind::Host,
            driver_version: "test".to_owned(),
            config_generation: 7,
            probed_at: chrono::Utc::now(),
            valid_until: None,
            facts: CapabilityFacts {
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
                exec_output_limit_bytes: Some(65_536),
                ..CapabilityFacts::default()
            },
            withheld: Vec::new(),
        }
    }

    fn input(snapshot: &str, argv: &[&str]) -> ExecStartInput {
        ExecStartInput {
            image: None,
            writable_roots: Vec::new(),
            read_only_roots: Vec::new(),
            read_only_files: Vec::new(),
            secret_slots: Vec::new(),
            workspace: "ws_test".to_owned(),
            argv: argv.iter().map(|part| (*part).to_owned()).collect(),
            env: ExecEnvironment {
                allow: vec![],
                set: std::collections::BTreeMap::new(),
            },
            sandbox: substrate_wire::ConfinementRequest {
                requires: None,
                capability_snapshot: snapshot.to_owned(),
                network: NetworkMode::None,
                aperture: None,
                apertures: Vec::new(),
                profile: SandboxProfile::Workspace,
                required: true,
                exec_subpaths: None,
                exec_denied_paths: Vec::new(),
                local_endpoint_key: None,
            },
            limits: ExecLimits {
                timeout_ms: 5_000,
                output_bytes: 65_536,
                processes: 32,
                memory_bytes: 67_108_864,
                cpu_millis: 1_000,
            },
            wait: false,
            workspace_access: substrate_wire::WorkspaceAccess::ReadWrite,
            scratch: None,
            measurements: std::collections::BTreeSet::new(),
            capsule: None,
            lease_ttl_ms: Some(60_000),
            workdir: None,
        }
    }

    /// A real exec whose cgroup `run_child` cannot prove empty (a nested group pins the
    /// directory) ends `unknown`. A process that then forks continuously inside that cgroup, after
    /// the daemon acknowledged the observation, is killed by one `retry_unproven` round; the tree
    /// stays retried while the directory cannot be removed; once it can, one round removes it and
    /// the next start is not refused.
    ///
    /// Delegated only: absent, never passed, without `SUBSTRATE_VECTORS_CGROUP_ROOT`.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_real_exec_left_unproven_by_run_child_is_killed_by_the_next_round() {
        let Some(root) = delegated("adversary-u2-real") else {
            return;
        };
        let state = tempfile::tempdir().unwrap();
        let workspace = state.path().join("ws_test");
        std::fs::create_dir(&workspace).unwrap();
        let snapshot = format!("sha256:{}", "7".repeat(64));
        let mut config = HostConfig::minimum(state.path());
        config.cgroup_root = Some(root.clone());
        let runtime = ProcessRuntime::new(config.clone(), capability(&snapshot)).expect("runtime");

        let id = "ex_adversary_u2_real";
        let started = runtime
            .start(id, &workspace, &input(&snapshot, &["/bin/sleep", "1"]))
            .await;
        assert!(
            matches!(started, DispatchOutcome::Observed(_)),
            "the delegated lane must dispatch the exec"
        );
        let cgroup = root.join(format!("substrate-{id}"));
        // Pinned by a chain of nested groups deeper than the removal walk descends; an empty
        // nested group within the bound is removed depth-first and pins nothing.
        let mut pinned = cgroup.clone();
        for _ in 0..=super::MAX_EXEC_CGROUP_DEPTH {
            pinned = pinned.join("n");
            std::fs::create_dir(&pinned).expect("pin the exec cgroup with a nested chain");
        }

        let terminal = tokio::time::timeout(Duration::from_secs(15), async {
            loop {
                let observed = runtime.observe(id).expect("tracked");
                if super::is_terminal(observed.resource.state) {
                    return observed;
                }
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
        })
        .await
        .expect("the exec reaches a terminal observation");
        assert_eq!(
            terminal.resource.state,
            ExecState::Unknown,
            "an exec cgroup that cannot be removed is never reported terminated: {terminal:?}"
        );

        // The survivor: a shell that forks a short-lived child every 10 ms, moved into the
        // pinned group before its loop starts.
        let mut survivor = tokio::process::Command::new("/bin/sh")
            .arg("-c")
            .arg("sleep 0.2; while :; do /bin/true & sleep 0.01; done")
            .kill_on_drop(true)
            .spawn()
            .expect("spawn survivor");
        let pid = survivor.id().expect("live survivor");
        std::fs::write(pinned.join("cgroup.procs"), pid.to_string()).expect("move survivor");
        let reaper = tokio::spawn(async move { survivor.wait().await });
        tokio::time::sleep(Duration::from_millis(400)).await;

        // `persist_completed_execs` acknowledges the observation exactly as recorded.
        runtime.acknowledge(&terminal);
        assert!(runtime.observe(id).is_err(), "acknowledged, so untracked");

        // One maintenance round.
        runtime.retry_unproven().await;
        let status = tokio::time::timeout(Duration::from_secs(5), reaper)
            .await
            .expect("one maintenance round kills the forking survivor")
            .expect("reaper")
            .expect("reap");
        assert_eq!(status.signal(), Some(libc::SIGKILL), "{status:?}");
        assert!(cgroup.exists(), "still pinned, so not removed");
        assert_eq!(
            runtime.unproven.lock().get(id).map(String::as_str),
            Some("substrate-ex_adversary_u2_real"),
            "a tree not proven empty stays retried"
        );

        // Back within the bound: the round removes the rest of the chain, deepest first.
        std::fs::remove_dir(&pinned).expect("the deepest group is empty after the kill");
        runtime.retry_unproven().await;
        assert!(
            !cgroup.exists(),
            "one round removes a cgroup it can prove empty"
        );
        assert!(runtime.unproven.lock().is_empty());
        ProcessRuntime::new(config, capability(&snapshot))
            .expect("a restart after a proven-empty retry is not refused");
        let _ = std::fs::remove_dir(&root);
    }
}

/// Design 36, story 1 (`story:run-observation-names-the-limit-that-ended-it`): what
/// `wait_for_child` records where two ends are ready at once.
///
/// The `linux` adapter names the limit the driver recorded: `timed_out` becomes `exec.timeout`
/// and `WallTime`, `cpu_exhausted` becomes `exec.cpu-limit` and `CpuTime` (`record_resource_bound`,
/// `limit_named_by`). Each case polls the supervision once on a current-thread runtime, then, with
/// the supervision not polled, makes both ends ready, and polls it again: as an embedder's busy
/// runtime leaves it unpolled. The child is `cat` reading a pipe the case holds, so it ends exactly
/// when the case closes that pipe; the cgroup is a directory of files.
#[cfg(test)]
mod limit_tests {
    use std::os::unix::process::ExitStatusExt as _;
    use std::pin::Pin;
    use std::process::Stdio;
    use std::sync::atomic::AtomicBool;
    use std::task::Poll;
    use std::time::{Duration, Instant};

    use super::{Cgroup, ExecObservation, Execution, wait_for_child};

    const TIMEOUT: Duration = Duration::from_millis(20);

    fn observation() -> ExecObservation {
        ExecObservation {
            resource: substrate_wire::Exec {
                unrecorded_output: None,
                id: "ex_limit".to_owned(),
                kind: substrate_wire::ExecKind::Exec,
                workspace: "ws_test".to_owned(),
                state: substrate_wire::ExecState::Running,
                observed_at: chrono::Utc::now(),
                requested: substrate_wire::ConfinementRequest {
                    requires: None,
                    capability_snapshot: format!("sha256:{}", "7".repeat(64)),
                    network: substrate_wire::NetworkMode::None,
                    aperture: None,
                    apertures: Vec::new(),
                    profile: substrate_wire::SandboxProfile::Workspace,
                    required: true,
                    exec_subpaths: None,
                    exec_denied_paths: Vec::new(),
                    local_endpoint_key: None,
                },
                applied: None,
                exit: None,
                usage: None,
                lease: None,
                refusal: None,
            },
            stdout: Vec::new(),
            stderr: Vec::new(),
            stdout_truncated: false,
            stderr_truncated: false,
            stdout_kept: None,
            stderr_kept: None,
            output_complete: false,
            cgroup: None,
            leader_pid: None,
            end_of_run: None,
        }
    }

    fn runtime() -> tokio::runtime::Runtime {
        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("runtime")
    }

    /// `cat` with its standard input a pipe the caller holds, and that pipe.
    fn cat() -> (tokio::process::Child, tokio::process::ChildStdin) {
        let mut child = tokio::process::Command::new("/bin/cat")
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .spawn()
            .expect("cat");
        let stdin = child.stdin.take().expect("stdin");
        (child, stdin)
    }

    /// Blocks this thread, and with it the runtime, until `pid` has exited; leaves it unreaped.
    fn await_exit(pid: u32) {
        loop {
            // SAFETY: `siginfo_t` is plain data, and `waitid` writes into the one we own.
            let mut info: libc::siginfo_t = unsafe { std::mem::zeroed() };
            // SAFETY: as above; `WNOWAIT` leaves the child for tokio to reap.
            let result = unsafe {
                libc::waitid(
                    libc::P_PID,
                    pid,
                    &raw mut info,
                    libc::WEXITED | libc::WNOWAIT,
                )
            };
            if result == 0 {
                return;
            }
            assert_eq!(
                std::io::Error::last_os_error().raw_os_error(),
                Some(libc::EINTR),
                "waitid"
            );
        }
    }

    async fn pending<F: std::future::Future>(future: Pin<&mut F>) -> bool {
        let mut future = future;
        std::future::poll_fn(|cx| Poll::Ready(future.as_mut().poll(cx).is_pending())).await
    }

    /// Flags a stall on a live output queue whose one slot is taken, for an execution whose
    /// child's exit the driver has (`exited`) or has not seen; answers its two marks.
    async fn stall(exited: bool) -> (bool, bool) {
        let execution =
            std::sync::Arc::new(Execution::new(observation(), None, Instant::now(), None));
        execution
            .child_exited
            .store(exited, std::sync::atomic::Ordering::Release);
        let (sender, _receiver) = tokio::sync::mpsc::channel(1);
        sender
            .try_send(crate::PipeFrame {
                stream: crate::PipeStream::Stdout,
                bytes: b"a".to_vec(),
            })
            .expect("the one slot");
        let forwarded = super::forward_frame(
            &sender,
            crate::PipeStream::Stdout,
            b"b",
            Some(&execution),
            false,
        )
        .await;
        assert!(!forwarded, "the full queue stalls");
        (
            execution
                .pipe_backpressure
                .load(std::sync::atomic::Ordering::Acquire),
            execution
                .backpressure_after_exit
                .load(std::sync::atomic::Ordering::Acquire),
        )
    }

    /// Rule (design 36 D5): the driver marks a stall it flags after it saw the child's exit, which
    /// ended nothing; a stall before the exit is not marked. Both keep the backpressure refusal.
    #[tokio::test(start_paused = true)]
    async fn a_stall_flagged_after_the_childs_exit_is_marked_and_one_before_is_not() {
        assert_eq!(stall(false).await, (true, false), "a stall before the exit");
        assert_eq!(stall(true).await, (true, true), "a stall after the exit");
    }

    /// Rule (design 36 D1, D7): a child that exited before its deadline is never recorded timed
    /// out. The child has exited and the deadline has passed when the supervision is polled
    /// again; the exit wins.
    #[test]
    fn a_child_that_exited_before_its_deadline_is_not_recorded_timed_out() {
        runtime().block_on(async {
            let directory = tempfile::tempdir().expect("cgroup directory");
            std::fs::write(directory.path().join("cpu.stat"), "usage_usec 0\n").expect("cpu.stat");
            let cgroup = Cgroup {
                path: directory.path().to_path_buf(),
                name: "substrate-ex_limit".to_owned(),
            };
            let execution = Execution::new(observation(), None, Instant::now(), None);
            let output_bound = AtomicBool::new(false);
            let (mut child, stdin) = cat();
            let pid = child.id().expect("pid");
            let supervision = wait_for_child(
                &mut child,
                &cgroup,
                &execution,
                TIMEOUT,
                u64::MAX,
                None,
                &output_bound,
            );
            tokio::pin!(supervision);
            assert!(pending(supervision.as_mut()).await, "cat reads its input");
            let polled = tokio::time::Instant::now();
            drop(stdin);
            await_exit(pid);
            tokio::time::sleep_until(polled + TIMEOUT * 2).await;
            let (status, timed_out, ..) = supervision.await;
            let status = status.expect("waited");
            assert_eq!(
                (status.code(), timed_out),
                (Some(0), false),
                "a child that exited 0 before its deadline is recorded {status:?}, timed out: \
                 {timed_out}"
            );
        });
    }

    /// Rule (design 36 D4): where the CPU budget and the deadline are both passed when the
    /// supervision looks, the run is recorded CPU-exhausted and not timed out. The budget is
    /// 1 ms and the cgroup reads 5 ms when the supervision is polled again past its deadline.
    #[test]
    fn past_both_the_cpu_budget_and_the_deadline_the_run_is_recorded_cpu_exhausted() {
        runtime().block_on(async {
            let directory = tempfile::tempdir().expect("cgroup directory");
            let stat = directory.path().join("cpu.stat");
            std::fs::write(&stat, "usage_usec 0\n").expect("cpu.stat");
            let cgroup = Cgroup {
                path: directory.path().to_path_buf(),
                name: "substrate-ex_limit".to_owned(),
            };
            let execution = Execution::new(observation(), None, Instant::now(), None);
            let output_bound = AtomicBool::new(false);
            let (mut child, stdin) = cat();
            let supervision = wait_for_child(
                &mut child,
                &cgroup,
                &execution,
                TIMEOUT,
                1_000,
                None,
                &output_bound,
            );
            tokio::pin!(supervision);
            assert!(pending(supervision.as_mut()).await, "cat reads its input");
            let polled = tokio::time::Instant::now();
            std::fs::write(&stat, "usage_usec 5000\n").expect("cpu.stat");
            tokio::time::sleep_until(polled + TIMEOUT * 2).await;
            // The supervision decides on this poll and then waits for the child, which the
            // cgroup of files does not kill: closing its input ends it.
            assert!(
                pending(supervision.as_mut()).await,
                "cat still reads its input"
            );
            drop(stdin);
            let (status, timed_out, cpu_exhausted, ..) = supervision.await;
            assert_eq!(status.expect("waited").signal(), None);
            assert_eq!(
                (cpu_exhausted, timed_out),
                (true, false),
                "a run past both its CPU budget and its deadline is recorded CPU-exhausted: \
                 {cpu_exhausted}, timed out: {timed_out}"
            );
        });
    }

    /// Flags a stall of `execution`'s live output: a chunk waits out the stall deadline on a
    /// queue whose one slot is taken and which nobody reads.
    async fn flag_stall(execution: &std::sync::Arc<Execution>) {
        let (sender, _receiver) = tokio::sync::mpsc::channel(1);
        sender
            .try_send(crate::PipeFrame {
                stream: crate::PipeStream::Stdout,
                bytes: b"a".to_vec(),
            })
            .expect("the one slot");
        let forwarded = super::forward_frame(
            &sender,
            crate::PipeStream::Stdout,
            b"b",
            Some(execution),
            false,
        )
        .await;
        assert!(!forwarded, "the full queue stalls");
        assert!(
            execution
                .pipe_backpressure
                .load(std::sync::atomic::Ordering::Acquire)
        );
    }

    fn paused_runtime() -> tokio::runtime::Runtime {
        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .start_paused(true)
            .build()
            .expect("runtime")
    }

    fn cgroup_of_files(directory: &tempfile::TempDir) -> Cgroup {
        std::fs::write(directory.path().join("cpu.stat"), "usage_usec 0\n").expect("cpu.stat");
        Cgroup {
            path: directory.path().to_path_buf(),
            name: "substrate-ex_limit".to_owned(),
        }
    }

    /// Rule (design 36 D5): a stall after the program's own exit is marked after the exit, also
    /// where the supervision has not been polled since the exit, so `linux` names no limit for
    /// it. `cat` exits 0 when the case closes its input; only then does a chunk wait out the
    /// stall deadline, while the supervision is not polled; then the supervision takes the exit.
    #[test]
    fn a_stall_after_the_programs_own_exit_is_marked_after_the_exit_before_the_supervision_sees_it()
    {
        paused_runtime().block_on(async {
            let directory = tempfile::tempdir().expect("cgroup directory");
            let cgroup = cgroup_of_files(&directory);
            let execution =
                std::sync::Arc::new(Execution::new(observation(), None, Instant::now(), None));
            let output_bound = AtomicBool::new(false);
            let (mut child, stdin) = cat();
            let pid = child.id().expect("pid");
            let supervision = wait_for_child(
                &mut child,
                &cgroup,
                &execution,
                Duration::from_hours(1),
                u64::MAX,
                None,
                &output_bound,
            );
            tokio::pin!(supervision);
            assert!(pending(supervision.as_mut()).await, "cat reads its input");
            drop(stdin);
            await_exit(pid);
            flag_stall(&execution).await;
            let (status, timed_out, cpu_exhausted, failed, aperture, output) = supervision.await;
            assert_eq!(
                (
                    status.expect("waited").code(),
                    timed_out,
                    cpu_exhausted,
                    failed,
                    aperture,
                    output
                ),
                (Some(0), false, false, false, false, false),
                "the program ended on its own and no bound ended it"
            );
            assert!(
                execution
                    .backpressure_after_exit
                    .load(std::sync::atomic::Ordering::Acquire),
                "a stall of output left behind by a program that had exited 0 on its own is \
                 marked as before the exit, so `linux` names `OutputStall` for it"
            );
        });
    }

    /// Rule (design 36 D4, D5): a stall flagged after the supervision began to end the run by a
    /// bound of its own is not marked after the exit, whatever the child is by then: the record
    /// keeps the stall, which D4 names first. The deadline passes and the supervision kills (a
    /// cgroup of files, which kills nothing); `cat` then exits when the case closes its input,
    /// and only then does a chunk wait out the stall deadline.
    #[test]
    fn a_stall_after_the_supervisions_own_kill_is_not_marked_after_the_exit() {
        paused_runtime().block_on(async {
            let directory = tempfile::tempdir().expect("cgroup directory");
            let cgroup = cgroup_of_files(&directory);
            let execution =
                std::sync::Arc::new(Execution::new(observation(), None, Instant::now(), None));
            let output_bound = AtomicBool::new(false);
            let (mut child, stdin) = cat();
            let pid = child.id().expect("pid");
            let supervision = wait_for_child(
                &mut child,
                &cgroup,
                &execution,
                TIMEOUT,
                u64::MAX,
                None,
                &output_bound,
            );
            tokio::pin!(supervision);
            assert!(pending(supervision.as_mut()).await, "cat reads its input");
            tokio::time::advance(TIMEOUT * 2).await;
            assert!(
                pending(supervision.as_mut()).await,
                "the deadline's kill reaches no process; cat still reads its input"
            );
            drop(stdin);
            await_exit(pid);
            flag_stall(&execution).await;
            let (status, timed_out, ..) = supervision.await;
            assert_eq!((status.expect("waited").code(), timed_out), (Some(0), true));
            assert!(
                !execution
                    .backpressure_after_exit
                    .load(std::sync::atomic::Ordering::Acquire),
                "a stall after the supervision's own kill is marked after the exit, so the \
                 bound that ended the run is lost from the record and the limit"
            );
        });
    }

    /// Rule (design 36 D4, D5; `end_by_bound`): a stall flagged after the supervision began to
    /// end the run by a bound of its own is not marked after the exit, also once the supervision
    /// has reaped the child it killed. The deadline passes and the supervision kills (a cgroup of
    /// files, which kills nothing); `cat` then exits when the case closes its input, the
    /// supervision reaps it, and only then does a chunk wait out the stall deadline.
    #[test]
    fn a_stall_after_a_bounds_reap_is_not_marked_after_the_exit() {
        paused_runtime().block_on(async {
            let directory = tempfile::tempdir().expect("cgroup directory");
            let cgroup = cgroup_of_files(&directory);
            let execution =
                std::sync::Arc::new(Execution::new(observation(), None, Instant::now(), None));
            let output_bound = AtomicBool::new(false);
            let (mut child, stdin) = cat();
            let supervision = wait_for_child(
                &mut child,
                &cgroup,
                &execution,
                TIMEOUT,
                u64::MAX,
                None,
                &output_bound,
            );
            tokio::pin!(supervision);
            assert!(pending(supervision.as_mut()).await, "cat reads its input");
            tokio::time::advance(TIMEOUT * 2).await;
            assert!(
                pending(supervision.as_mut()).await,
                "the deadline's kill reaches no process; cat still reads its input"
            );
            drop(stdin);
            let (status, timed_out, ..) = supervision.await;
            assert_eq!((status.expect("waited").code(), timed_out), (Some(0), true));
            flag_stall(&execution).await;
            assert!(
                !execution
                    .backpressure_after_exit
                    .load(std::sync::atomic::Ordering::Acquire),
                "a stall after the reap that followed the supervision's own kill is marked after \
                 the exit, so `linux` names no limit for a run its deadline ended"
            );
        });
    }
}

#[cfg(test)]
#[path = "image_view_tests.rs"]
mod image_view_tests;

#[path = "workload/run.rs"]
pub(crate) mod workload_run;
