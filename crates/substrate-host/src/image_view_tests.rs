//! A run on an unpacked tree (ADR 0055 decision 7, design 38 § 3.5): the argv the driver builds,
//! the refusals of a start that names an image, the probe, and, on the delegated lane, runs on
//! the host driver.
//!
//! The delegated cases need `SUBSTRATE_VECTORS_CGROUP_ROOT` naming a cgroup v2 subtree this
//! process is inside, `/usr/bin/bwrap`, a `cc` that links a static program and a host whose
//! confinement floor the driver proves. Without one of them each case prints `ABSENT (<cause>)`
//! and asserts nothing: absent, never reported as passed (invariant 3).

use std::collections::BTreeMap;
use std::fs::File;
use std::os::fd::{AsFd as _, AsRawFd as _, OwnedFd};
use std::os::unix::fs::{PermissionsExt as _, symlink};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use substrate_wire::{
    AppliedExecutionCapsule, CapabilityFacts, CapabilitySnapshot, ExecEnvironment, ExecLimits,
    ExecStartInput, ExecState, HostDriverKind, NetworkMode, SandboxProfile,
};

use super::{ChildChannel, PreparedCapsule, PreparedWorkspaceAccess, ProcessRuntime};
use crate::image::test_archive::{Tar, digest};
use crate::image::view::{ImageView, MountTarget, TargetKind, shadowed_names};
use crate::image::{
    IMAGE_ARCHIVE_UNSERVED, IMAGE_DIGEST_INVALID, IMAGE_ENV_PWD_UNSERVED,
    IMAGE_EXEC_LISTS_UNSERVED, IMAGE_MOUNT_TARGET_ABSENT, IMAGE_NOT_FOUND,
    IMAGE_VIEW_ENTRIES_EXCEEDED, ImageLimits, ImageStore, MAX_IMAGE_VIEW_ENTRIES,
};
use crate::{DispatchOutcome, Driver as _, DriverErrorClass, HostConfig};

const SNAPSHOT: &str = "sha256:7777777777777777777777777777777777777777777777777777777777777777";

fn runtime(root: &Path, facts: CapabilityFacts) -> (ProcessRuntime, PathBuf) {
    let workspace = root.join("ws_test");
    std::fs::create_dir_all(&workspace).expect("workspace");
    let cgroup_root = root.join("cgroups");
    std::fs::create_dir_all(&cgroup_root).expect("cgroup root");
    let mut config = HostConfig::minimum(root);
    config.cgroup_root = Some(cgroup_root);
    let capability = CapabilitySnapshot {
        snapshot: SNAPSHOT.to_owned(),
        driver: HostDriverKind::Host,
        driver_version: "test".to_owned(),
        config_generation: 1,
        probed_at: chrono::Utc::now(),
        valid_until: None,
        facts,
        withheld: Vec::new(),
    };
    let workspace_root = File::open(root)
        .ok()
        .map(|root| Arc::new(OwnedFd::from(root)));
    let runtime =
        ProcessRuntime::new_with_quotas(config, capability, None, workspace_root, None, false)
            .expect("runtime");
    (runtime, workspace)
}

fn exec_input(snapshot: &str, argv: &[&str]) -> ExecStartInput {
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
            timeout_ms: 20_000,
            output_bytes: 65_536,
            processes: 16,
            memory_bytes: 134_217_728,
            cpu_millis: 10_000,
        },
        wait: true,
        workspace_access: substrate_wire::WorkspaceAccess::ReadWrite,
        scratch: None,
        measurements: std::collections::BTreeSet::new(),
        capsule: None,
        lease_ttl_ms: Some(60_000),
        workdir: None,
    }
}

fn read_write(workspace: &Path) -> PreparedWorkspaceAccess {
    let pinned = crate::fs::pin_workspace_directory(workspace).expect("pinned workspace");
    ProcessRuntime::prepare_workspace_access(&pinned, &substrate_wire::WorkspaceAccess::ReadWrite)
        .expect("read-write access")
}

fn open_root(path: &Path) -> OwnedFd {
    use std::os::unix::fs::OpenOptionsExt as _;
    std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC)
        .open(path)
        .expect("the tree's root")
        .into()
}

/// A tree as the unpack leaves one: `usr/bin/tool`, `etc/os-release`, a file at the top, `bin`
/// a link to `usr/bin`, and three entries a run's own mounts take (`proc`, `workspace`,
/// `runtime`).
fn sample_tree(directory: &Path) -> PathBuf {
    let tree = directory.join("tree");
    for path in ["usr/bin", "etc", "proc", "workspace", "runtime"] {
        std::fs::create_dir_all(tree.join(path)).expect("a tree directory");
    }
    std::fs::write(tree.join("usr/bin/tool"), "tool").expect("a tree file");
    std::fs::write(tree.join("etc/os-release"), "ID=tree\n").expect("a tree file");
    std::fs::write(tree.join("etc/hosts"), "127.0.0.1 tree\n").expect("a tree file");
    std::fs::write(tree.join("top-file"), "top").expect("a tree file");
    symlink("usr/bin", tree.join("bin")).expect("a tree link");
    tree
}

/// The argv `command` builds for `input` with `image` and `capsule`, as text.
fn argv(
    runtime: &ProcessRuntime,
    input: &ExecStartInput,
    access: &PreparedWorkspaceAccess,
    capsule: Option<&PreparedCapsule>,
    image: Option<&ImageView>,
) -> Vec<String> {
    let slots = crate::secrets::SecretSlotSet::acquire(&[], &[]).expect("no slots");
    let sync = File::open("/dev/null").expect("a barrier descriptor");
    let (command, _seccomp) = runtime
        .command(
            input,
            sync.as_raw_fd(),
            ChildChannel::Quiet,
            capsule,
            &slots,
            None,
            None,
            None,
            access,
            &[],
            &[],
            &[],
            None,
            image,
        )
        .expect("the exec argv builds");
    command
        .as_std()
        .get_args()
        .map(|part| part.to_string_lossy().into_owned())
        .collect()
}

fn has_window(argv: &[String], window: &[&str]) -> bool {
    argv.windows(window.len()).any(|candidate| {
        candidate
            .iter()
            .zip(window)
            .all(|(part, want)| part == want)
    })
}

/// The `--ro-bind-fd` targets of an argv, in order.
fn descriptor_binds(argv: &[String]) -> Vec<&str> {
    argv.windows(3)
        .filter(|window| window[0] == "--ro-bind-fd")
        .map(|window| window[2].as_str())
        .collect()
}

/// **The image's entries replace the host's system paths, and the run's own mounts stay**:
/// no host `/usr`, `/bin`, `/lib`, `/lib64` or `/etc/alternatives` is bound; each top-level
/// directory and file of the tree is bound by descriptor and its link made again; the tree's
/// `proc`, `workspace` and `runtime` are not put in the view, because `/proc`, the workspace and
/// the capsule are mounted there after the image; the floor's options are all present; and the
/// program starts with no `env` stage.
#[test]
#[allow(clippy::too_many_lines)] // One argv, each of its claims beside the next.
fn an_image_view_replaces_the_system_binds_and_keeps_the_runs_own_mounts() {
    let directory = tempfile::tempdir().expect("a root");
    let (runtime, workspace) = runtime(directory.path(), CapabilityFacts::default());
    let tree = sample_tree(directory.path());
    let root = open_root(&tree);
    let view = ImageView::pin(root.as_fd(), shadowed_names(true, false)).expect("the view");
    let capsule = PreparedCapsule {
        directory: tempfile::tempdir().expect("a capsule directory"),
        applied: AppliedExecutionCapsule {
            manifest_sha256: SNAPSHOT.to_owned(),
            entrypoint: "run".to_owned(),
            mount: substrate_wire::EXECUTION_CAPSULE_MOUNT.to_owned(),
            file_count: 0,
            total_bytes: 0,
        },
    };
    let access = read_write(&workspace);
    let input = exec_input(SNAPSHOT, &["/bin/tool", "cat", "/etc/os-release"]);

    let base = argv(&runtime, &input, &access, Some(&capsule), None);
    assert!(
        has_window(&base, &["--ro-bind", "/usr", "/usr"]),
        "{base:?}"
    );
    assert!(
        has_window(&base, &["--ro-bind-try", "/lib64", "/lib64"]),
        "{base:?}"
    );

    let image = argv(&runtime, &input, &access, Some(&capsule), Some(&view));
    for host in ["/usr", "/bin", "/lib", "/lib64", "/etc/alternatives"] {
        assert!(
            !has_window(&image, &["--ro-bind", host, host])
                && !has_window(&image, &["--ro-bind-try", host, host]),
            "an image run binds the host's {host}: {image:?}"
        );
    }
    assert!(
        !image.iter().any(|part| part == "/usr/bin/env"),
        "{image:?}"
    );
    let mut bound = descriptor_binds(&image);
    bound.sort_unstable();
    let workspace_args = access.bind_args();
    let workspace_binds = descriptor_binds(&workspace_args);
    let mut expected = vec!["/etc", "/top-file", "/usr"];
    expected.extend(workspace_binds.iter().copied());
    expected.sort_unstable();
    assert_eq!(bound, expected, "{image:?}");
    assert!(
        has_window(&image, &["--symlink", "usr/bin", "/bin"]),
        "{image:?}"
    );
    for shadowed in ["/proc", "/workspace", "/runtime"] {
        assert!(
            !has_window(&image, &["--symlink", shadowed])
                && !descriptor_binds(
                    &view
                        .args()
                        .iter()
                        .map(|part| part.to_string_lossy().into_owned())
                        .collect::<Vec<_>>()
                )
                .contains(&shadowed),
            "the tree's {shadowed} is in the view: {image:?}"
        );
    }
    // The fixed mounts come after every image entry, and the run's own mounts are all there.
    let last_image = image
        .iter()
        .rposition(|part| part == "/usr" || part == "/etc" || part == "/top-file")
        .expect("an image entry");
    let proc = image
        .iter()
        .position(|part| part == "--proc")
        .expect("--proc");
    assert!(last_image < proc, "{image:?}");
    assert!(
        has_window(&image, &["--proc", "/proc", "--dev", "/dev"]),
        "{image:?}"
    );
    assert!(has_window(&image, &["--tmpfs", "/tmp"]), "{image:?}");
    assert!(
        has_window(
            &image,
            &[
                "--ro-bind",
                &capsule.directory.path().to_string_lossy(),
                substrate_wire::EXECUTION_CAPSULE_MOUNT
            ]
        ),
        "{image:?}"
    );
    let workspace_args = access.bind_args();
    let workspace_args: Vec<&str> = workspace_args.iter().map(String::as_str).collect();
    assert!(has_window(&image, &workspace_args), "{image:?}");
    for option in super::USER_NAMESPACE_ARGV.into_iter().chain([
        "--unshare-net",
        "--unshare-pid",
        "--clearenv",
        "--seccomp",
        "--die-with-parent",
    ]) {
        assert!(
            image.iter().any(|part| part == option),
            "{option}: {image:?}"
        );
    }
    assert_eq!(
        image[image.len() - 4..],
        ["--", "/bin/tool", "cat", "/etc/os-release"],
        "{image:?}"
    );
    let ceiling = i32::try_from(substrate_wire::MAX_SECRET_SLOT_FD).expect("fits");
    assert!(view.raw_fds().iter().all(|fd| *fd > ceiling));
    assert_eq!(view.raw_fds().len(), 3);
}

/// Without a capsule or scratch only the four fixed names are shadowed, so a tree's `runtime`
/// and `scratch` are in the view.
#[test]
fn only_the_mounts_a_start_makes_shadow_a_tree_entry() {
    assert_eq!(
        shadowed_names(false, false),
        ["proc", "dev", "tmp", "workspace"]
    );
    assert_eq!(
        shadowed_names(true, true),
        ["proc", "dev", "tmp", "workspace", "runtime", "scratch"]
    );
    let directory = tempfile::tempdir().expect("a root");
    let tree = sample_tree(directory.path());
    let view =
        ImageView::pin(open_root(&tree).as_fd(), shadowed_names(false, false)).expect("the view");
    let args: Vec<String> = view
        .args()
        .iter()
        .map(|part| part.to_string_lossy().into_owned())
        .collect();
    assert!(descriptor_binds(&args).contains(&"/runtime"), "{args:?}");
    assert!(!descriptor_binds(&args).contains(&"/workspace"), "{args:?}");
}

#[test]
fn a_tree_with_more_top_level_entries_than_a_view_binds_is_refused() {
    let directory = tempfile::tempdir().expect("a root");
    for index in 0..=MAX_IMAGE_VIEW_ENTRIES {
        std::fs::write(directory.path().join(format!("f{index}")), "").expect("an entry");
    }
    let error = ImageView::pin(
        open_root(directory.path()).as_fd(),
        shadowed_names(false, false),
    )
    .expect_err("refused");
    assert_eq!(error.code, IMAGE_VIEW_ENTRIES_EXCEEDED, "{error:?}");
    assert_eq!(error.class, DriverErrorClass::Refused);
}

/// **A mount beneath a tree entry needs its target in the tree**, reached with no link and of
/// the mount's kind; a target whose first component the tree lacks, or that a run's own mount
/// shadows, needs nothing.
#[test]
fn a_mount_target_beneath_a_tree_entry_must_be_in_the_tree() {
    let directory = tempfile::tempdir().expect("a root");
    let tree = sample_tree(directory.path());
    let view =
        ImageView::pin(open_root(&tree).as_fd(), shadowed_names(false, false)).expect("the view");
    let target = |path, kind| MountTarget {
        path,
        kind,
        address: "read_only_roots",
    };
    for held in [
        target("/opt/tool", TargetKind::Directory),
        target("/etc", TargetKind::Directory),
        target("/etc/hosts", TargetKind::File),
        target("/usr/bin", TargetKind::Directory),
        target("/workspace/deeper/still", TargetKind::Directory),
        target("/proc/x", TargetKind::File),
    ] {
        view.require_targets(std::slice::from_ref(&held))
            .unwrap_or_else(|error| panic!("{}: {error:?}", held.path));
    }
    for absent in [
        target(substrate_wire::APERTURE_CA_BUNDLE_PATH, TargetKind::File),
        target("/etc/hosts", TargetKind::Directory),
        target("/etc", TargetKind::File),
        target("/bin/tool", TargetKind::File),
        target("/bin", TargetKind::Directory),
        target("/top-file/below", TargetKind::File),
    ] {
        let error = view
            .require_targets(std::slice::from_ref(&absent))
            .expect_err(absent.path);
        assert_eq!(
            error.code, IMAGE_MOUNT_TARGET_ABSENT,
            "{}: {error:?}",
            absent.path
        );
        assert_eq!(error.address.as_deref(), Some("read_only_roots"));
        assert!(error.message.contains(absent.path), "{error:?}");
    }
}

/// The refusals of a start that names an image, each before anything is pinned or run: the
/// digest's form before the store's fact, then the fact, an executable list, `PWD`, and a
/// controlling terminal.
#[tokio::test]
async fn a_start_on_an_image_is_refused_by_name_before_dispatch() {
    let digest = format!("sha256:{}", "a".repeat(64));
    let directory = tempfile::tempdir().expect("a root");
    let (bare, workspace) = runtime(directory.path(), CapabilityFacts::default());
    let refused = |outcome: DispatchOutcome<_>| match outcome {
        DispatchOutcome::NotDispatched(error) => error,
        _ => panic!("a start on an image was dispatched"),
    };
    let input = exec_input(SNAPSHOT, &["/bin/tool"]);
    let error = refused(
        bare.start_on_image("ex_image", &workspace, &[], &input, "sha256:A")
            .await,
    );
    assert_eq!(error.code, IMAGE_DIGEST_INVALID, "{error:?}");
    assert_eq!(error.class, DriverErrorClass::Refused);
    let error = refused(
        bare.start_on_image("ex_image", &workspace, &[], &input, &digest)
            .await,
    );
    assert_eq!(error.code, IMAGE_ARCHIVE_UNSERVED, "{error:?}");
    assert_eq!(error.class, DriverErrorClass::Unserved);
    assert_eq!(error.address.as_deref(), Some("image"));

    let store_directory = directory.path().join("images");
    std::fs::create_dir(&store_directory).expect("a store directory");
    std::fs::set_permissions(&store_directory, std::fs::Permissions::from_mode(0o700))
        .expect("owner-private");
    let store = ImageStore::open(&store_directory, ImageLimits::default()).expect("the store");
    let facts = CapabilityFacts {
        sessions_pty: Some(true),
        ..CapabilityFacts::default()
    };
    let (served, workspace) = {
        let root = directory.path().join("served");
        std::fs::create_dir(&root).expect("a root");
        let (runtime, workspace) = runtime(&root, facts);
        (runtime.serving_images(Some(store)), workspace)
    };

    let mut listed = input.clone();
    listed.sandbox.exec_subpaths = Some(vec!["/bin".to_owned()]);
    let error = refused(
        served
            .start_on_image("ex_image", &workspace, &[], &listed, &digest)
            .await,
    );
    assert_eq!(error.code, IMAGE_EXEC_LISTS_UNSERVED, "{error:?}");
    assert_eq!(error.class, DriverErrorClass::Unserved);

    let mut pwd = input.clone();
    pwd.env
        .set
        .insert("PWD".to_owned(), "/workspace".to_owned());
    let error = refused(
        served
            .start_on_image("ex_image", &workspace, &[], &pwd, &digest)
            .await,
    );
    assert_eq!(error.code, IMAGE_ENV_PWD_UNSERVED, "{error:?}");
    assert_eq!(error.address.as_deref(), Some("env.set"));

    let mut session = input.clone();
    session.wait = false;
    let error = refused(
        served
            .start_pipe_on_image(
                "ex_image",
                &workspace,
                &[],
                &substrate_wire::PipeSessionStartInput {
                    capture: substrate_wire::CaptureMode::Recorded,
                    exec: session,
                    input_limit_bytes: 65_536,
                    frame_limit_bytes: 4_096,
                    queued_frames: 4,
                    mode: substrate_wire::SessionMode::Pty,
                    window: Some(substrate_wire::PtyWindow {
                        columns: 80,
                        rows: 24,
                    }),
                },
                &digest,
            )
            .await,
    );
    assert_eq!(
        error.code,
        substrate_wire::SESSION_PTY_UNSERVED,
        "{error:?}"
    );
    assert!(error.message.contains("image"), "{error:?}");

    let Err(error) = served.prepare_image(&digest, &input, false, &[], &[], &[]) else {
        panic!("a tree was held for a digest the store does not hold");
    };
    assert_eq!(error.code, IMAGE_NOT_FOUND, "{error:?}");
    assert_eq!(error.class, DriverErrorClass::NotFound);
}

/// A published tree is held while a start holds its view, and delete is refused until the
/// hold goes; the mount targets of the start are judged in the published tree.
#[test]
fn a_prepared_image_holds_its_tree() {
    let directory = tempfile::tempdir().expect("a root");
    let store_directory = directory.path().join("images");
    std::fs::create_dir(&store_directory).expect("a store directory");
    std::fs::set_permissions(&store_directory, std::fs::Permissions::from_mode(0o700))
        .expect("owner-private");
    let store = ImageStore::open(&store_directory, ImageLimits::default()).expect("the store");
    let archive = Tar::default()
        .directory("etc", 0o755)
        .file("etc/os-release", 0o644, b"ID=tree\n")
        .gzip();
    let image = digest(&archive);
    store.create(&image, archive.as_slice()).expect("published");
    let root = directory.path().join("runtime");
    std::fs::create_dir(&root).expect("a root");
    let (runtime, _workspace) = runtime(&root, CapabilityFacts::default());
    let runtime = runtime.serving_images(Some(store.clone()));
    let input = exec_input(SNAPSHOT, &["/bin/tool"]);
    let (hold, view) = runtime
        .prepare_image(&image, &input, false, &[], &[], &[])
        .expect("prepared");
    assert!(store.is_held(&image).expect("held"));
    assert_eq!(
        store.delete(&image).expect_err("held").code(),
        "image.in-use"
    );
    view.require_targets(&[MountTarget {
        path: "/etc/os-release",
        kind: TargetKind::File,
        address: "read_only_files",
    }])
    .expect("in the tree");
    drop((hold, view));
    assert!(!store.is_held(&image).expect("released"));
    store.delete(&image).expect("deleted once released");
}

/// The probe's program is a static ELF image with no `PT_INTERP`, which the exec gate's own
/// reader classifies so.
#[test]
fn the_probe_program_is_a_static_executable() {
    let Some(program) = crate::image::view::probe_program() else {
        println!("image view probe program: ABSENT (no program for this architecture)");
        return;
    };
    assert_eq!(&program[..4], b"\x7fELF");
    assert_eq!(
        substrate_exec_gate::elf_linkage(&program),
        substrate_exec_gate::Linkage::Static
    );
}

/// The probe's sandbox carries the floor's user-namespace posture and binds no host system path.
#[test]
fn the_image_view_probe_carries_the_posture_and_no_host_system_path() {
    let directory = tempfile::tempdir().expect("a scratch root");
    let (backend, log) = super::recording_backend(directory.path());
    if crate::image::view::probe_program().is_none() {
        println!("image view probe posture: ABSENT (no program for this architecture)");
        return;
    }
    assert!(!crate::image::view::mechanism_is_provable(&backend));
    let sandboxes = super::recorded_sandboxes(&log);
    super::assert_recorded_posture("the image-view probe", &sandboxes, 1);
    let probe = &sandboxes[0];
    assert!(
        !probe.iter().any(|part| part == "/usr" || part == "/lib64"),
        "{probe:?}"
    );
    assert!(
        has_window(probe, &["--symlink", "pdir", "/sbin"]),
        "{probe:?}"
    );
    let mut bound = descriptor_binds(probe);
    bound.sort_unstable();
    assert_eq!(bound, ["/etc", "/pdir"], "{probe:?}");
    assert!(has_window(probe, &["--", "/sbin/probe"]), "{probe:?}");
}

/// Whether bubblewrap opens the floor's sandbox here at all, so a probe that answers false
/// is told apart from a host without one.
fn bubblewrap_runs() -> Result<PathBuf, String> {
    let bubblewrap = PathBuf::from("/usr/bin/bwrap");
    if !bubblewrap.is_file() {
        return Err("no bubblewrap at /usr/bin/bwrap".to_owned());
    }
    let ran = std::process::Command::new(&bubblewrap)
        .env_clear()
        .args(super::USER_NAMESPACE_ARGV)
        .args(["--unshare-net", "--ro-bind", "/usr", "/usr"])
        .args([
            "--ro-bind-try",
            "/lib",
            "/lib",
            "--ro-bind-try",
            "/lib64",
            "/lib64",
        ])
        .args(["--ro-bind-try", "/bin", "/bin", "--", "/usr/bin/true"])
        .output()
        .map_err(|error| format!("bubblewrap does not start: {error}"))?;
    if ran.status.success() {
        Ok(bubblewrap)
    } else {
        Err(format!(
            "bubblewrap opens no sandbox here: {}",
            String::from_utf8_lossy(&ran.stderr).trim()
        ))
    }
}

/// The probe holds wherever bubblewrap opens the floor's sandbox (design 38 § 16 I3): a root of
/// descriptor binds and a link on bubblewrap's tmpfs, a file bound inside the tree's read-only
/// `/etc`, and the tree's program run through the link.
#[test]
fn the_image_view_probe_holds_where_bubblewrap_runs() {
    if crate::image::view::probe_program().is_none() {
        println!("image view probe: ABSENT (no program for this architecture)");
        return;
    }
    let bubblewrap = match bubblewrap_runs() {
        Ok(bubblewrap) => bubblewrap,
        Err(cause) => {
            println!("image view probe: ABSENT ({cause})");
            return;
        }
    };
    let directory = tempfile::tempdir().expect("a scratch root");
    let tree = crate::image::view::probe_tree_for_tests(directory.path()).expect("the tree");
    let view =
        ImageView::pin(open_root(&tree).as_fd(), shadowed_names(false, false)).expect("the view");
    let descriptors = view.raw_fds();
    let mut command = crate::image::view::probe_command_for_tests(
        &bubblewrap,
        &view,
        &directory.path().join("bound-hosts"),
    );
    // SAFETY: `pre_exec` runs after the fork and calls only async-signal-safe `fcntl`.
    unsafe {
        std::os::unix::process::CommandExt::pre_exec(&mut command, move || {
            super::inherit(&descriptors)
        });
    }
    let output = command.output().expect("the probe's sandbox");
    assert!(
        output.status.success(),
        "the image-view probe's sandbox failed: {output:?}"
    );
    assert!(crate::image::view::mechanism_is_provable(&bubblewrap));
    println!("image view probe: executed");
}

/// The program the delegated cases put in their image's `/bin`. One verb per case; each line it
/// prints names what the call answered.
const PROGRAM: &str = r#"
#define _GNU_SOURCE
#include <arpa/inet.h>
#include <errno.h>
#include <fcntl.h>
#include <netinet/in.h>
#include <sched.h>
#include <signal.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/socket.h>
#include <sys/stat.h>
#include <unistd.h>

extern char **environ;

int main(int argc, char **argv) {
    if (argc < 2) return 2;
    if (!strcmp(argv[1], "cat") && argc == 3) {
        int fd = open(argv[2], O_RDONLY);
        if (fd < 0) { printf("open errno=%d\n", errno); return 3; }
        char buffer[4096];
        ssize_t n;
        while ((n = read(fd, buffer, sizeof buffer)) > 0) fwrite(buffer, 1, (size_t)n, stdout);
        return 0;
    }
    if (!strcmp(argv[1], "create") && argc == 3) {
        int fd = open(argv[2], O_WRONLY | O_CREAT | O_TRUNC, 0644);
        if (fd >= 0) { write(fd, "written\n", 8); close(fd); }
        printf("create %s rc=%d errno=%d\n", argv[2], fd < 0 ? -1 : 0, fd < 0 ? errno : 0);
        return 0;
    }
    if (!strcmp(argv[1], "chmod") && argc == 3) {
        int rc = chmod(argv[2], 0777);
        printf("chmod %s rc=%d errno=%d\n", argv[2], rc, rc ? errno : 0);
        return 0;
    }
    if (!strcmp(argv[1], "exists") && argc == 3) {
        struct stat s;
        int rc = lstat(argv[2], &s);
        printf("exists %s rc=%d errno=%d\n", argv[2], rc, rc ? errno : 0);
        return 0;
    }
    if (!strcmp(argv[1], "connect") && argc == 4) {
        int s = socket(AF_INET, SOCK_STREAM, 0);
        struct sockaddr_in a;
        memset(&a, 0, sizeof a);
        a.sin_family = AF_INET;
        a.sin_port = htons((unsigned short)atoi(argv[3]));
        inet_pton(AF_INET, argv[2], &a.sin_addr);
        int rc = connect(s, (struct sockaddr *)&a, sizeof a);
        printf("connect %s rc=%d errno=%d\n", argv[2], rc, rc ? errno : 0);
        return 0;
    }
    if (!strcmp(argv[1], "userns")) {
        int rc = unshare(CLONE_NEWUSER);
        printf("userns rc=%d errno=%d\n", rc, rc ? errno : 0);
        return 0;
    }
    if (!strcmp(argv[1], "env")) {
        for (char **e = environ; *e; e++) puts(*e);
        return 0;
    }
    if (!strcmp(argv[1], "pids")) {
        int children = 0;
        for (int i = 0; i < 64; i++) {
            pid_t pid = fork();
            if (pid < 0) break;
            if (pid == 0) { usleep(200000); _exit(0); }
            children++;
        }
        printf("%d\n", children);
        return 0;
    }
    if (!strcmp(argv[1], "memory")) {
        size_t size = (size_t)256 << 20;
        char *bytes = malloc(size);
        if (!bytes) { puts("malloc failed"); return 4; }
        for (size_t i = 0; i < size; i += 4096) bytes[i] = 1;
        printf("%zu\n", size);
        return 0;
    }
    if (!strcmp(argv[1], "tree")) {
        signal(SIGTERM, SIG_IGN);
        fork();
        int fd = open("/workspace/.tree-ready", O_WRONLY | O_CREAT, 0644);
        if (fd >= 0) { write(fd, "ready", 5); fsync(fd); close(fd); }
        sleep(60);
        return 0;
    }
    if (!strcmp(argv[1], "sleep") && argc == 3) {
        sleep((unsigned)atoi(argv[2]));
        return 0;
    }
    return 2;
}
"#;

/// The delegated cgroup v2 subtree this process is inside, with its controllers, or the reason
/// the case is absent. The driver is opened on the delegation root itself, as the daemon's lane
/// opens it: its probe requires the root to hold this process's own group.
fn delegated() -> Result<PathBuf, String> {
    let root = PathBuf::from(
        std::env::var_os("SUBSTRATE_VECTORS_CGROUP_ROOT")
            .ok_or("SUBSTRATE_VECTORS_CGROUP_ROOT is unset")?,
    );
    std::fs::write(root.join("cgroup.subtree_control"), "+cpu +memory +pids")
        .map_err(|_| "the delegated cgroup root does not accept controllers")?;
    Ok(root)
}

/// `PROGRAM` built with the host's `cc` as a static program, or the reason it is not.
fn program(directory: &Path) -> Result<Vec<u8>, String> {
    let source = directory.join("image-program.c");
    let built = directory.join("image-program");
    std::fs::write(&source, PROGRAM).expect("the source");
    let output = std::process::Command::new("cc")
        .args(["-static", "-O1", "-o"])
        .arg(&built)
        .arg(&source)
        .output()
        .map_err(|error| format!("no C compiler named cc: {error}"))?;
    if !output.status.success() {
        return Err(format!(
            "cc built no static program: {}",
            String::from_utf8_lossy(&output.stderr).trim()
        ));
    }
    let bytes = std::fs::read(&built).expect("the program");
    if substrate_exec_gate::elf_linkage(&bytes) != substrate_exec_gate::Linkage::Static {
        return Err("cc -static built a program with a PT_INTERP".to_owned());
    }
    Ok(bytes)
}

/// The start of `argv` on `image` with `input` shaped by `shape`, observed.
async fn start(
    driver: &crate::HostDriver,
    id: &str,
    image: &str,
    argv: &[&str],
    shape: impl FnOnce(&mut ExecStartInput),
) -> crate::ExecObservation {
    let mut input = exec_input(&driver.machine().snapshot, argv);
    shape(&mut input);
    match driver
        .start_exec_on_image(id, "ws_test", &[], &input, image)
        .await
    {
        DispatchOutcome::Observed(observed) => observed,
        DispatchOutcome::NotDispatched(error)
        | DispatchOutcome::ContainedAbsent(error)
        | DispatchOutcome::OutcomeUnknown(error) => {
            panic!("{id}: the run on the image was not observed: {error:?}")
        }
    }
}

/// The waited run of `argv` on `image`, its standard output as text.
async fn run(
    driver: &crate::HostDriver,
    id: &str,
    image: &str,
    argv: &[&str],
    env: &[(&str, &str)],
) -> String {
    let mut input = exec_input(&driver.machine().snapshot, argv);
    for (name, value) in env {
        input
            .env
            .set
            .insert((*name).to_owned(), (*value).to_owned());
    }
    match driver
        .start_exec_on_image(id, "ws_test", &[], &input, image)
        .await
    {
        DispatchOutcome::Observed(observed) => {
            assert_eq!(
                observed.resource.state,
                ExecState::Exited,
                "{id}: {:?} {}",
                observed.resource,
                String::from_utf8_lossy(&observed.stderr)
            );
            String::from_utf8_lossy(&observed.stdout).into_owned()
        }
        DispatchOutcome::NotDispatched(error)
        | DispatchOutcome::ContainedAbsent(error)
        | DispatchOutcome::OutcomeUnknown(error) => {
            panic!("{id}: the run on the image was not observed: {error:?}")
        }
    }
}

/// **Runs on an image, on the host driver, through its open**: the open proves the image view
/// and serves the store; a run reads the tree's `/etc/os-release` and not the host's, cannot
/// write or change the tree, sees no host system path, writes its workspace, has no route out
/// and no nested user namespace, gets only the variables it was given, keeps the tree held
/// while it runs and lets it go when it ended; and a raw-pipe session runs on the tree too.
#[tokio::test(flavor = "multi_thread")]
#[allow(clippy::too_many_lines)] // One driver, one image, the cases in the order a reader checks them.
async fn runs_on_an_image_hold_the_view_on_the_host_driver() {
    let cgroup = match delegated() {
        Ok(cgroup) => cgroup,
        Err(cause) => {
            println!("image view runs: ABSENT ({cause})");
            return;
        }
    };
    if let Err(cause) = bubblewrap_runs() {
        println!("image view runs: ABSENT ({cause})");
        return;
    }
    let directory = tempfile::tempdir().expect("a scratch root");
    let program = match program(directory.path()) {
        Ok(program) => program,
        Err(cause) => {
            println!("image view runs: ABSENT ({cause})");
            return;
        }
    };
    let store_directory = directory.path().join("images");
    std::fs::create_dir(&store_directory).expect("a store directory");
    std::fs::set_permissions(&store_directory, std::fs::Permissions::from_mode(0o700))
        .expect("owner-private");
    let workspaces = directory.path().join("workspaces");
    let mut config = HostConfig::minimum(&workspaces);
    config.cgroup_root = Some(cgroup.clone());
    config.image_store = Some(store_directory.clone());
    let store_path = store_directory;
    let cgroup_root = cgroup;
    let driver = crate::HostDriver::open(config).expect("the driver opens");
    if driver.machine().facts.exec_namespaces.is_none() {
        println!("image view runs: ABSENT (the driver proved no confinement floor here)");
        return;
    }
    let store = driver
        .images()
        .expect("the open proved the image view on a host whose floor holds")
        .clone();
    std::fs::create_dir(workspaces.join("ws_test")).expect("the workspace");
    let os_release = "ID=substrate-image-view\nNAME=\"the image's own\"\n";
    let archive = Tar::default()
        .directory("bin", 0o755)
        .file("bin/probe", 0o4755, &program)
        .directory("etc", 0o755)
        .file("etc/os-release", 0o644, os_release.as_bytes())
        .symlink("sbin", "bin")
        .directory("workspace", 0o755)
        .gzip();
    let image = digest(&archive);
    store.create(&image, archive.as_slice()).expect("published");
    {
        use std::os::unix::fs::MetadataExt as _;
        let published = store_path
            .join("trees")
            .join(image.trim_start_matches("sha256:"))
            .join("bin/probe");
        let mode = std::fs::metadata(&published)
            .expect("the published program")
            .mode();
        assert_eq!(
            mode & 0o6000,
            0,
            "a setuid bit survived the unpack: {mode:o}"
        );
    }

    let read = run(
        &driver,
        "ex_img_release",
        &image,
        &["/bin/probe", "cat", "/etc/os-release"],
        &[],
    )
    .await;
    assert_eq!(read, os_release);
    assert_ne!(
        std::fs::read_to_string("/etc/os-release").unwrap_or_default(),
        read,
        "the host's own file"
    );
    let linked = run(
        &driver,
        "ex_img_link",
        &image,
        &["/sbin/probe", "cat", "/etc/os-release"],
        &[],
    )
    .await;
    assert_eq!(
        linked, os_release,
        "the tree's top-level link resolves in the run's root"
    );
    println!("image view os-release: executed");

    for (id, verb, path) in [
        ("ex_img_ro1", "create", "/etc/written"),
        ("ex_img_ro2", "create", "/bin/probe"),
        ("ex_img_ro3", "chmod", "/bin/probe"),
        ("ex_img_ro4", "create", "/sbin/through-the-link"),
    ] {
        let answer = run(&driver, id, &image, &["/bin/probe", verb, path], &[]).await;
        assert!(answer.contains("rc=-1"), "{verb} {path}: {answer}");
        assert!(
            answer.contains(&format!("errno={}", libc::EROFS))
                || answer.contains(&format!("errno={}", libc::EACCES))
                || answer.contains(&format!("errno={}", libc::EPERM)),
            "{verb} {path}: {answer}"
        );
    }
    let mode = run(
        &driver,
        "ex_img_mode",
        &image,
        &["/bin/probe", "exists", "/bin/probe"],
        &[],
    )
    .await;
    assert!(mode.contains("rc=0"), "{mode}");
    println!("image view read-only tree: executed");

    for (index, path) in ["/usr", "/lib", "/lib64", "/etc/alternatives", "/etc/passwd"]
        .into_iter()
        .enumerate()
    {
        let id = format!("ex_img_host{index}");
        let answer = run(&driver, &id, &image, &["/bin/probe", "exists", path], &[]).await;
        assert!(
            answer.contains(&format!("rc=-1 errno={}", libc::ENOENT)),
            "the host's {path} is in the view: {answer}"
        );
    }
    println!("image view no host system paths: executed");

    let written = run(
        &driver,
        "ex_img_ws",
        &image,
        &["/bin/probe", "create", "/workspace/out"],
        &[],
    )
    .await;
    assert!(written.contains("rc=0"), "{written}");
    assert_eq!(
        std::fs::read_to_string(workspaces.join("ws_test/out")).expect("on the host"),
        "written\n"
    );
    println!("image view workspace writable: executed");

    let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("a host listener");
    listener.set_nonblocking(true).expect("non-blocking");
    let port = listener.local_addr().expect("its port").port().to_string();
    let local = run(
        &driver,
        "ex_img_net1",
        &image,
        &["/bin/probe", "connect", "127.0.0.1", &port],
        &[],
    )
    .await;
    assert!(local.contains("rc=-1"), "{local}");
    assert!(listener.accept().is_err(), "the host listener was reached");
    let outbound = run(
        &driver,
        "ex_img_net2",
        &image,
        &["/bin/probe", "connect", "192.0.2.1", "80"],
        &[],
    )
    .await;
    assert!(
        outbound.contains(&format!("rc=-1 errno={}", libc::ENETUNREACH)),
        "{outbound}"
    );
    println!("image view no egress: executed");

    let nested = run(
        &driver,
        "ex_img_userns",
        &image,
        &["/bin/probe", "userns"],
        &[],
    )
    .await;
    assert!(nested.contains("rc=-1"), "{nested}");
    println!("image view no nested user namespace: executed");

    let environment = run(
        &driver,
        "ex_img_env",
        &image,
        &["/bin/probe", "env"],
        &[("IMAGE_VIEW", "1")],
    )
    .await;
    let mut lines: Vec<&str> = environment.lines().collect();
    lines.sort_unstable();
    assert_eq!(lines, ["IMAGE_VIEW=1", "PWD=/workspace"], "{environment}");
    println!("image view cleared environment: executed");

    let children: u32 = run(&driver, "ex_img_pids", &image, &["/bin/probe", "pids"], &[])
        .await
        .trim()
        .parse()
        .expect("a child count");
    assert!(0 < children && children < 16, "{children}");
    let memory = start(
        &driver,
        "ex_img_memory",
        &image,
        &["/bin/probe", "memory"],
        |_| {},
    )
    .await;
    assert_ne!(
        memory.resource.exit,
        Some(substrate_wire::ExecExit {
            code: Some(0),
            signal: None
        }),
        "{:?}",
        memory.resource
    );
    let timed_out = start(
        &driver,
        "ex_img_timeout",
        &image,
        &["/bin/probe", "sleep", "60"],
        |input| {
            input.limits.timeout_ms = 100;
        },
    )
    .await;
    assert_eq!(timed_out.resource.state, ExecState::Cancelled);
    assert_eq!(
        timed_out.resource.exit.and_then(|exit| exit.signal),
        Some(substrate_wire::Signal::Kill)
    );
    let tree = start(
        &driver,
        "ex_img_tree",
        &image,
        &["/bin/probe", "tree"],
        |input| {
            input.wait = false;
        },
    )
    .await;
    let ready = workspaces.join("ws_test/.tree-ready");
    let deadline = Instant::now() + Duration::from_secs(10);
    while !ready.exists() {
        assert!(Instant::now() < deadline, "the tree never got ready");
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    let cancelled = driver
        .signal(
            "ex_img_tree",
            &substrate_wire::ExecSignalInput {
                signal: substrate_wire::Signal::Term,
                grace_ms: 100,
            },
        )
        .await
        .expect("the tree is signalled");
    assert_eq!(cancelled.resource.state, ExecState::Cancelled);
    let tree_cgroup = cgroup_root.join(tree.cgroup.expect("a cgroup"));
    assert!(!tree_cgroup.exists(), "the whole tree's cgroup is gone");
    println!("image view bounds and whole-tree kill: executed");

    let mut input = exec_input(&driver.machine().snapshot, &["/bin/probe", "sleep", "1"]);
    input.wait = false;
    match driver
        .start_exec_on_image("ex_img_held", "ws_test", &[], &input, &image)
        .await
    {
        DispatchOutcome::Observed(observed) => {
            assert_eq!(observed.resource.state, ExecState::Running);
        }
        _ => panic!("the held run was not started"),
    }
    assert!(store.is_held(&image).expect("asked"));
    assert_eq!(
        store.delete(&image).expect_err("held").code(),
        "image.in-use"
    );
    let deadline = Instant::now() + Duration::from_secs(20);
    loop {
        let observed = driver.observe_exec("ex_img_held").await.expect("observed");
        if observed.resource.state != ExecState::Running {
            assert_eq!(observed.resource.state, ExecState::Exited);
            break;
        }
        assert!(Instant::now() < deadline, "the held run did not end");
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    assert!(
        !store.is_held(&image).expect("asked"),
        "the ended run still holds the tree"
    );
    println!("image view held while running: executed");

    let session_archive = Tar::default()
        .directory("bin", 0o755)
        .file("bin/probe", 0o755, &program)
        .directory("etc", 0o755)
        .file("etc/os-release", 0o644, b"ID=session\n")
        .gzip();
    let session_digest = digest(&session_archive);
    store
        .create(&session_digest, session_archive.as_slice())
        .expect("published");
    let mut session = exec_input(
        &driver.machine().snapshot,
        &["/bin/probe", "cat", "/etc/os-release"],
    );
    session.wait = false;
    match driver
        .start_pipe_session_on_image(
            "ex_img_pipe",
            "ws_test",
            &[],
            &substrate_wire::PipeSessionStartInput {
                capture: substrate_wire::CaptureMode::Recorded,
                exec: session,
                input_limit_bytes: 65_536,
                frame_limit_bytes: 4_096,
                queued_frames: 4,
                mode: substrate_wire::SessionMode::Pipes,
                window: None,
            },
            &session_digest,
        )
        .await
    {
        DispatchOutcome::Observed(_) => {}
        DispatchOutcome::NotDispatched(error)
        | DispatchOutcome::ContainedAbsent(error)
        | DispatchOutcome::OutcomeUnknown(error) => {
            panic!("the session on the image was not started: {error:?}")
        }
    }
    let mut transcript = Vec::new();
    while let Some(frame) = driver
        .read_pipe_session("ex_img_pipe", Duration::from_secs(10))
        .await
        .expect("the session reads")
    {
        if frame.stream == super::PipeStream::Stdout {
            transcript.extend_from_slice(&frame.bytes);
        }
    }
    assert_eq!(String::from_utf8_lossy(&transcript), "ID=session\n");
    println!("image view pipe session: executed");

    // Once every run of a tree ended, its delete succeeds and the tree is gone.
    let deadline = Instant::now() + Duration::from_secs(20);
    while store.is_held(&session_digest).expect("asked") {
        assert!(
            Instant::now() < deadline,
            "the ended session still holds its tree"
        );
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    for digest in [&image, &session_digest] {
        store.delete(digest).expect("deleted after the runs ended");
        assert!(!store.contains(digest).expect("asked"));
    }
}
