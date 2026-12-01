use std::os::unix::fs::PermissionsExt as _;
use std::path::PathBuf;
use std::time::Duration;

use b10x_substrate_sdk::{
    AppliedWritableRoot, Client, ExecMeasurement, ExecutionPolicy, ExpectedFileState,
    FileEditInput, FilePatchInput, ImageState, LinePatchEdit, MAX_WRITABLE_ROOTS, ManagedDaemon,
    MetricsObservation, MetricsResourceKind, PipeFrame, PtyWindow, RefusalClass, SdkError,
    TextMatchPolicy, WorkloadLimits, WorkloadLogStream, WorkloadObservation, WorkloadRestart,
    WorkloadState, WritableHostRoot, WritableRoot,
};

#[path = "../../../test-support/image_archive.rs"]
mod image_archive;
#[path = "../../../test-support/readiness.rs"]
mod readiness;
#[path = "../../../test-support/unix_socket.rs"]
mod unix_socket;

fn daemon_binary() -> PathBuf {
    if let Some(path) = std::env::var_os("SUBSTRATE_TEST_DAEMON") {
        return path.into();
    }
    let mut path = std::env::current_exe().expect("current test executable");
    path.pop();
    if path.file_name().is_some_and(|name| name == "deps") {
        path.pop();
    }
    path.push("substrate-daemon");
    path
}

#[tokio::test]
#[allow(clippy::too_many_lines)] // One clean-room SDK journey proves ordering across every API family.
async fn managed_external_daemon_serves_the_typed_workspace_journey() {
    let data = unix_socket::tempdir("owned/substrate.sock");
    let root = data.path().join("owned");
    let mut managed = ManagedDaemon::builder()
        .data_dir(&root)
        .deployment("sdk_test")
        .external_binary(daemon_binary())
        .startup_timeout(readiness::DAEMON_READINESS)
        .start()
        .await
        .expect("managed daemon starts");

    let workspace = managed
        .client()
        .workspace()
        .empty()
        .label("test", "sdk")
        .create()
        .await
        .expect("workspace create");
    let written = workspace
        .write_file("hello.txt", b"hello from the SDK")
        .await
        .expect("file write");
    assert_eq!(written.size, 18);
    let read = workspace
        .read_file("hello.txt", 0, 1024)
        .await
        .expect("file read");
    assert_eq!(read.bytes, b"hello from the SDK");

    let replace_operation = ulid::Ulid::generate().to_string();
    let replaced = workspace
        .replace_file(
            "nested/message.txt",
            b"one\ntwo\n",
            ExpectedFileState::Absent,
            true,
            Some(replace_operation.clone()),
        )
        .await
        .expect("guarded v2 replacement");
    let slice = workspace
        .read_file_v2("nested/message.txt", 0, 1024)
        .await
        .expect("digested v2 read");
    assert_eq!(slice.bytes, b"one\ntwo\n");
    assert_eq!(slice.sha256, replaced.after_sha256);
    let edit_operation = ulid::Ulid::generate().to_string();
    let edited = workspace
        .edit_file(
            "nested/message.txt",
            FileEditInput {
                expected_sha256: slice.sha256,
                old_text: "two".to_owned(),
                new_text: "second".to_owned(),
                match_policy: TextMatchPolicy::Exact,
            },
            Some(edit_operation),
        )
        .await
        .expect("guarded text edit");
    let patch_operation = ulid::Ulid::generate().to_string();
    workspace
        .patch_file(
            "nested/message.txt",
            FilePatchInput {
                expected_sha256: edited.after_sha256,
                edits: vec![LinePatchEdit::InsertAfter {
                    line: 2,
                    text: "third\n".to_owned(),
                }],
            },
            Some(patch_operation),
        )
        .await
        .expect("guarded line patch");
    let directory = workspace
        .read_directory("nested", None, 32)
        .await
        .expect("bounded directory page");
    assert_eq!(directory.items.len(), 1);
    let tree = workspace.tree(32, false).await.expect("bounded tree");
    assert!(
        tree.items
            .iter()
            .any(|entry| entry.path == "nested/message.txt")
    );
    let recorded = managed
        .client()
        .operation(&replace_operation)
        .await
        .expect("caller operation id is durable");
    assert_eq!(recorded.id, replace_operation);

    match managed.client().session_capabilities().await {
        Ok(session_capabilities) => {
            assert_eq!(session_capabilities.contract, b10x_substrate_sdk::CONTRACT);
        }
        Err(SdkError::Refusal(refusal)) => {
            assert_eq!(refusal.code, "session.confinement-unavailable");
        }
        Err(error) => panic!("session capabilities lost their named outcome: {error}"),
    }
    let snapshot = managed
        .client()
        .create_reconciliation_snapshot()
        .await
        .expect("snapshot create");
    let snapshot_page = managed
        .client()
        .reconciliation_snapshot_page(&snapshot.id, None, 64)
        .await
        .expect("snapshot page");
    assert_eq!(snapshot_page.snapshot, snapshot.id);

    let Err(SdkError::Refusal(metrics_refusal)) = managed
        .client()
        .metrics(MetricsResourceKind::Exec, "ex_missing")
        .await
    else {
        panic!("metrics for an absent exec must be a named refusal")
    };
    assert_eq!(metrics_refusal.code, "resource.not-found");
    let Err(SdkError::Refusal(stream_refusal)) =
        managed.client().metrics_stream("ex_missing").await
    else {
        panic!("metrics stream handshake must preserve its named refusal")
    };
    // ADR 0042 decision 5: a host that does not publish `metrics.stream` refuses the route before
    // it reads the exec.
    let expected = if managed.client().machine().facts.metrics_stream.is_some() {
        "resource.not-found"
    } else {
        "exec.metrics-unserved"
    };
    assert_eq!(stream_refusal.code, expected);
    // ADR 0036 S12: the process event stream handshake preserves its named refusal too.
    let Err(SdkError::Refusal(process_refusal)) =
        managed.client().process_events("proc_missing", None).await
    else {
        panic!("a process event stream of an absent record must be a named refusal")
    };
    assert_eq!(process_refusal.code, "process.not-found");

    let policy = ExecutionPolicy::builder()
        .timeout(Duration::from_secs(5))
        .cpu_time(Duration::from_secs(1))
        .memory_bytes(64 * 1024 * 1024)
        .processes(16)
        .output_bytes(64 * 1024)
        .build()
        .expect("complete execution policy");
    let operation_id = ulid::Ulid::generate().to_string();
    let result = workspace
        .command("/usr/bin/true")
        .policy(policy)
        .operation_id(&operation_id)
        .start()
        .await;
    let Err(SdkError::Refusal(refusal)) = result else {
        panic!("a daemon without cgroup delegation must refuse dispatch")
    };
    assert_eq!(refusal.class, RefusalClass::Unserved);
    assert_eq!(refusal.code, "exec.sandbox-unavailable");
    assert_eq!(refusal.operation_id.as_deref(), Some(operation_id.as_str()));
    let recorded = managed
        .client()
        .operation(&operation_id)
        .await
        .expect("durable refused operation");
    assert_eq!(
        recorded.refusal.as_ref().map(|value| value.code.as_str()),
        Some("exec.sandbox-unavailable")
    );
    let events = managed.client().events(None, 64).await.expect("event page");
    assert!(
        events
            .events
            .iter()
            .any(|event| event.transition == "workspace.created")
    );
    let destroy_operation = ulid::Ulid::generate().to_string();
    let destroyed = workspace.id().to_owned();
    let absent = workspace
        .destroy_with_operation_id(Some(destroy_operation.clone()))
        .await
        .expect("workspace destroy");
    // A destroy by id, without a read first, under the same operation id: the stored outcome.
    assert_eq!(
        managed
            .client()
            .destroy_workspace(&destroyed, Some(destroy_operation.clone()))
            .await
            .expect("a retried destroy replays its stored outcome"),
        absent
    );
    assert_eq!(
        managed
            .client()
            .operation(&destroy_operation)
            .await
            .expect("destroy operation is durable")
            .id,
        destroy_operation
    );
    managed.shutdown().await.expect("managed shutdown");

    assert!(root.join("state.db").is_file(), "durable state is retained");
    assert!(
        !root.join("substrate.sock").exists(),
        "owned child removes its socket"
    );
}

#[tokio::test]
#[allow(clippy::too_many_lines)] // One delegated lifecycle must retain the active process and cgroup identities.
async fn delegated_external_daemon_serves_pty_metrics_and_cleans_the_process_tree() {
    let Some(cgroup_root) = std::env::var_os("SUBSTRATE_VECTORS_CGROUP_ROOT") else {
        eprintln!("delegated SDK lane absent: SUBSTRATE_VECTORS_CGROUP_ROOT is not set");
        return;
    };
    let data = unix_socket::tempdir("delegated-owned/substrate.sock");
    let root = data.path().join("delegated-owned");
    let mut managed = ManagedDaemon::builder()
        .data_dir(&root)
        .deployment("sdk_delegated_test")
        .external_binary(daemon_binary())
        .startup_timeout(readiness::DAEMON_READINESS)
        .cgroup_root(&cgroup_root)
        .start()
        .await
        .expect("delegated managed daemon starts");
    assert_eq!(managed.client().machine().facts.sessions_pty, Some(true));
    let metrics_supported = managed
        .client()
        .machine()
        .facts
        .exec_resource_usage
        .is_some();

    let workspace = managed
        .client()
        .workspace()
        .empty()
        .create()
        .await
        .expect("workspace create");
    let policy = ExecutionPolicy::builder()
        .timeout(Duration::from_secs(30))
        .cpu_time(Duration::from_secs(5))
        .memory_bytes(64 * 1024 * 1024)
        .processes(16)
        .output_bytes(64 * 1024)
        .build()
        .expect("complete execution policy");
    let mut session_builder = workspace
        .pty_session(
            "/usr/bin/sh",
            PtyWindow {
                columns: 80,
                rows: 24,
            },
        )
        .args([
            "-c",
            "echo $$ >/workspace/child.pid; read line; stty size; printf ':%s\\n' \"$line\"; sleep 600",
        ])
        .policy(policy)
        .lease(Duration::from_secs(20))
        .input_limit_bytes(4096)
        .frame_limit_bytes(4096)
        .queued_frames(16);
    if metrics_supported {
        session_builder = session_builder.measure(ExecMeasurement::ResourceUsage);
    }
    let session = session_builder.start().await.expect("pty session starts");
    let exec_id = session.observation().exec_id.clone();
    let mut channel = session.attach().await.expect("pty attachment");
    channel
        .resize(PtyWindow {
            columns: 100,
            rows: 40,
        })
        .await
        .expect("pty resize");
    channel.write(b"hello\n").await.expect("pty input");

    let mut output = Vec::new();
    tokio::time::timeout(Duration::from_secs(5), async {
        while let Some(frame) = channel.next_frame().await.expect("pty frame") {
            if let PipeFrame::Output { bytes, .. } = frame {
                output.extend(bytes);
                if String::from_utf8_lossy(&output).contains("40 100")
                    && String::from_utf8_lossy(&output).contains(":hello")
                {
                    break;
                }
            }
        }
    })
    .await
    .expect("resized terminal output deadline");
    assert!(String::from_utf8_lossy(&output).contains(":hello"));

    if metrics_supported {
        let metrics = managed
            .client()
            .metrics(MetricsResourceKind::Exec, &exec_id)
            .await
            .expect("live metrics");
        assert!(matches!(metrics, MetricsObservation::Exec { .. }));
        // ADR 0032: the block I/O counters are present exactly when the snapshot says so, and
        // absent rather than zero on a delegation root without the io controller.
        let block_io = managed
            .client()
            .machine()
            .facts
            .exec_resource_usage
            .expect("metrics are supported")
            .block_io;
        if let MetricsObservation::Exec {
            usage: b10x_substrate_sdk::ExecUsage::Observed(usage),
            ..
        } = &metrics
        {
            assert_eq!(usage.io_read_bytes.is_some(), block_io, "{usage:?}");
            assert_eq!(usage.io_write_bytes.is_some(), block_io, "{usage:?}");
        }
        let mut stream = managed
            .client()
            .metrics_stream(&exec_id)
            .await
            .expect("metrics stream");
        assert!(
            tokio::time::timeout(Duration::from_secs(3), stream.next_sample())
                .await
                .expect("metrics sample deadline")
                .expect("metrics stream read")
                .is_some()
        );
    } else {
        assert!(
            managed
                .client()
                .machine()
                .facts
                .exec_resource_usage
                .is_none()
        );
        let Err(SdkError::Refusal(refusal)) = managed
            .client()
            .metrics(MetricsResourceKind::Exec, &exec_id)
            .await
        else {
            panic!("metrics absence must remain a named refusal")
        };
        assert_eq!(refusal.code, "exec.metrics-not-requested");
    }

    let exec_cgroup = loop {
        let exec = managed
            .client()
            .get_exec(&exec_id)
            .await
            .expect("exec observation");
        if let Some(applied) = &exec.observation().applied {
            break applied
                .cgroup
                .clone()
                .expect("the host driver names the exec cgroup");
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    };

    let child_pid = loop {
        match workspace.read_file("child.pid", 0, 64).await {
            Ok(file) => {
                break String::from_utf8(file.bytes)
                    .expect("child pid is utf8")
                    .trim()
                    .parse::<i32>()
                    .expect("child pid is numeric");
            }
            Err(_) => tokio::time::sleep(Duration::from_millis(25)).await,
        }
    };
    managed
        .shutdown()
        .await
        .expect("shutdown cleans an active pty tree");
    assert!(
        nix::sys::signal::kill(nix::unistd::Pid::from_raw(child_pid), None).is_err(),
        "the workload process survived managed-daemon shutdown"
    );
    assert!(
        !PathBuf::from(&cgroup_root).join(exec_cgroup).exists(),
        "this SDK run's exec cgroup survived orderly shutdown"
    );
}

/// ADR 0043 through the SDK: a FIFO in the workspace is counted by the two `_with_omissions`
/// methods, while `tree` and `read_directory` keep their signatures and `tree` still answers
/// `truncated: true` for the omission, as a consumer that reads it as "incomplete" relies on.
#[tokio::test]
async fn managed_listings_answer_the_omitted_entry_count() {
    let data = unix_socket::tempdir("owned/substrate.sock");
    let root = data.path().join("owned");
    let mut managed = ManagedDaemon::builder()
        .data_dir(&root)
        .deployment("sdk_omitted")
        .external_binary(daemon_binary())
        .startup_timeout(readiness::DAEMON_READINESS)
        .start()
        .await
        .expect("managed daemon starts");
    let workspace = managed
        .client()
        .workspace()
        .empty()
        .create()
        .await
        .expect("workspace create");
    workspace
        .replace_file("listing/b.txt", b"b", ExpectedFileState::Absent, true, None)
        .await
        .expect("file write with its parent");
    let fifo = root
        .join("workspaces")
        .join(workspace.id())
        .join("listing/a-fifo");
    nix::unistd::mkfifo(&fifo, nix::sys::stat::Mode::from_bits_truncate(0o644))
        .unwrap_or_else(|error| panic!("mkfifo {}: {error}", fifo.display()));

    let page = workspace
        .read_directory_with_omissions("listing", None, 32)
        .await
        .expect("directory page with its count");
    assert_eq!(page.omitted_entries, 1, "the FIFO is counted");
    let names: Vec<&str> = page
        .listing
        .items
        .iter()
        .map(|item| item.name.as_str())
        .collect();
    assert_eq!(names, ["b.txt"]);
    let plain = workspace
        .read_directory("listing", None, 32)
        .await
        .expect("directory page");
    assert_eq!(plain.items, page.listing.items, "same page either way");

    let tree = workspace
        .tree_with_omissions(32, false)
        .await
        .expect("tree with its count");
    assert_eq!(tree.omitted_entries, 1, "the FIFO is counted");
    assert!(tree.listing.truncated, "an omission still sets truncated");
    let plain = workspace.tree(32, false).await.expect("tree");
    assert!(
        plain.truncated,
        "tree() keeps answering truncated for an omission (ADR 0043)"
    );
    assert_eq!(plain.items, tree.listing.items);

    std::fs::remove_file(&fifo).expect("remove the FIFO");
    let tree = workspace
        .tree_with_omissions(32, false)
        .await
        .expect("complete tree");
    assert_eq!(tree.omitted_entries, 0, "no header means nothing omitted");
    assert!(!tree.listing.truncated);
    let page = workspace
        .read_directory_with_omissions("listing", None, 32)
        .await
        .expect("complete page");
    assert_eq!(page.omitted_entries, 0);

    managed.shutdown().await.expect("managed shutdown");
}

/// ADR 0052 through the SDK: `read_directory` and `read_directory_with_omissions` take `.`, the
/// workspace's root, and follow its cursor to the end; every other file call refuses `.` itself,
/// with `SdkError::Protocol`, before any request.
#[tokio::test]
#[allow(clippy::too_many_lines)] // One root, listed and then addressed by every other file call.
async fn managed_root_is_the_directory_dot_paged_by_its_cursor() {
    let data = unix_socket::tempdir("owned/substrate.sock");
    let root = data.path().join("owned");
    let mut managed = ManagedDaemon::builder()
        .data_dir(&root)
        .deployment("sdk_root")
        .external_binary(daemon_binary())
        .startup_timeout(readiness::DAEMON_READINESS)
        .start()
        .await
        .expect("managed daemon starts");
    let workspace = managed
        .client()
        .workspace()
        .empty()
        .create()
        .await
        .expect("workspace create");
    for name in ["a.txt", "b.txt", "c.txt", "e.txt"] {
        workspace
            .write_file(name, b"x")
            .await
            .expect("a file in the root");
    }
    workspace
        .replace_file(
            "d/inner.txt",
            b"inner",
            ExpectedFileState::Absent,
            true,
            None,
        )
        .await
        .expect("a file beneath a directory of the root");
    let fifo = root.join("workspaces").join(workspace.id()).join("a-fifo");
    nix::unistd::mkfifo(&fifo, nix::sys::stat::Mode::from_bits_truncate(0o644))
        .unwrap_or_else(|error| panic!("mkfifo {}: {error}", fifo.display()));

    // Five listed children at two a page: three pages, complete, in name order, each once, and
    // the FIFO counted on every page.
    let mut names = Vec::new();
    let mut pages = 0;
    let mut cursor: Option<String> = None;
    loop {
        let page = workspace
            .read_directory_with_omissions(".", cursor.as_deref(), 2)
            .await
            .expect("a page of the root");
        assert_eq!(page.listing.path, ".", "the root page names its path");
        assert_eq!(page.omitted_entries, 1, "the FIFO is counted on every page");
        names.extend(page.listing.items.into_iter().map(|item| item.name));
        pages += 1;
        let Some(next) = page.listing.next_cursor else {
            break;
        };
        cursor = Some(next);
    }
    assert_eq!(pages, 3);
    assert_eq!(names, ["a.txt", "b.txt", "c.txt", "d", "e.txt"]);
    let whole = workspace
        .read_directory(".", None, 32)
        .await
        .expect("the root in one page");
    assert_eq!(whole.items.len(), 5);
    assert_eq!(whole.next_cursor, None);

    // `.` is the whole path of a directory read, or the SDK refuses the path.
    for dotted in ["d/.", "./d", ".."] {
        let listed = workspace.read_directory(dotted, None, 2).await;
        assert!(
            matches!(listed, Err(SdkError::Protocol(_))),
            "{dotted}: {listed:?}"
        );
    }

    // Every other file call refuses `.` before it sends anything.
    let digest = "0".repeat(64);
    let refusals = [
        ("read_file", workspace.read_file(".", 0, 16).await.map(drop)),
        (
            "write_file",
            workspace.write_file(".", b"x").await.map(drop),
        ),
        ("delete_file", workspace.delete_file(".").await.map(drop)),
        (
            "read_file_v2",
            workspace.read_file_v2(".", 0, 16).await.map(drop),
        ),
        (
            "read_git_file",
            workspace.read_git_file(".", 16).await.map(drop),
        ),
        (
            "replace_file",
            workspace
                .replace_file(".", b"x", ExpectedFileState::Absent, true, None)
                .await
                .map(drop),
        ),
        (
            "edit_file",
            workspace
                .edit_file(
                    ".",
                    FileEditInput {
                        expected_sha256: digest.clone(),
                        old_text: "old".to_owned(),
                        new_text: "new".to_owned(),
                        match_policy: TextMatchPolicy::Exact,
                    },
                    None,
                )
                .await
                .map(drop),
        ),
        (
            "patch_file",
            workspace
                .patch_file(
                    ".",
                    FilePatchInput {
                        expected_sha256: digest,
                        edits: vec![LinePatchEdit::InsertBefore {
                            line: 1,
                            text: "new\n".to_owned(),
                        }],
                    },
                    None,
                )
                .await
                .map(drop),
        ),
    ];
    for (call, result) in refusals {
        assert!(
            matches!(result, Err(SdkError::Protocol(_))),
            "{call}: {result:?}"
        );
    }

    managed.shutdown().await.expect("managed shutdown");
}

#[cfg(feature = "linked-daemon")]
#[tokio::test]
async fn linked_mode_reexecutes_a_separate_process() {
    let data = unix_socket::tempdir("substrate.sock");
    let status = tokio::process::Command::new(env!("CARGO_BIN_EXE_sdk-linked-fixture"))
        .arg(data.path())
        .status()
        .await
        .expect("run linked fixture");
    assert!(status.success(), "linked fixture failed: {status}");
}

/// The name the writable-root cases declare their one host root under.
const WRITABLE_ROOT_NAME: &str = "shared";
/// Where those cases mount it inside the run.
const WRITABLE_ROOT_MOUNT: &str = "/srv/substrate-shared";

/// A shipped daemon started with `--writable-root shared=<root>` beside the flags
/// `ManagedDaemon` passes; `ManagedDaemon` declares no writable root, so the case starts the binary
/// itself and talks to it through the public `Client` only. The declared root is a canonical
/// directory under `CARGO_TARGET_TMPDIR`, apart from the daemon's state and workspaces.
struct DeclaredRootDaemon {
    child: tokio::process::Child,
    client: Client,
    root: PathBuf,
    _data: tempfile::TempDir,
    _fixture: tempfile::TempDir,
}

impl DeclaredRootDaemon {
    async fn start(deployment: &str, cgroup_root: Option<&std::ffi::OsStr>) -> Self {
        let data = unix_socket::tempdir("declared/substrate.sock");
        let owned = data.path().join("declared");
        std::fs::create_dir_all(&owned).expect("daemon data directory");
        std::fs::set_permissions(&owned, std::fs::Permissions::from_mode(0o700))
            .expect("owner-private data directory");
        let fixture = tempfile::Builder::new()
            .prefix("sdk-writable-")
            .tempdir_in(env!("CARGO_TARGET_TMPDIR"))
            .expect("fixture under CARGO_TARGET_TMPDIR");
        let root = std::fs::canonicalize(fixture.path())
            .expect("canonical fixture")
            .join(WRITABLE_ROOT_NAME);
        std::fs::create_dir(&root).expect("declared root directory");
        let socket = owned.join("substrate.sock");
        let log = owned.join("daemon.log");
        let mut command = tokio::process::Command::new(daemon_binary());
        command
            .arg("--socket")
            .arg(&socket)
            .arg("--state")
            .arg(owned.join("state.db"))
            .arg("--workspaces")
            .arg(owned.join("workspaces"))
            .arg("--deployment")
            .arg(deployment)
            .arg("--allow-uid")
            .arg(nix::unistd::geteuid().as_raw().to_string())
            .arg("--bubblewrap")
            .arg("/usr/bin/bwrap")
            .arg("--exit-on-stdin-close")
            .arg("--writable-root")
            .arg(format!("{WRITABLE_ROOT_NAME}={}", root.display()))
            .env_remove("SUBSTRATE_WRITABLE_ROOT")
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::null())
            .stderr(std::fs::File::create(&log).expect("daemon log"))
            .kill_on_drop(true);
        if let Some(cgroup_root) = cgroup_root {
            command.arg("--cgroup-root").arg(cgroup_root);
        }
        let mut child = command.spawn().expect("spawn the shipped daemon");
        let deadline = tokio::time::Instant::now() + readiness::DAEMON_READINESS;
        let client = loop {
            if let Some(status) = child.try_wait().expect("daemon status") {
                panic!(
                    "daemon exited with {status}: {}",
                    std::fs::read_to_string(&log).unwrap_or_default()
                );
            }
            match Client::builder().unix_socket(&socket).connect().await {
                Ok(client) => break client,
                Err(_) if tokio::time::Instant::now() < deadline => {
                    tokio::time::sleep(Duration::from_millis(25)).await;
                }
                Err(error) => panic!(
                    "daemon not ready ({error}): {}",
                    std::fs::read_to_string(&log).unwrap_or_default()
                ),
            }
        };
        Self {
            child,
            client,
            root,
            _data: data,
            _fixture: fixture,
        }
    }

    /// Closes the daemon's stdin, which `--exit-on-stdin-close` answers with an orderly stop, and
    /// waits for it.
    async fn stop(mut self) {
        drop(self.child.stdin.take());
        let status = tokio::time::timeout(Duration::from_secs(30), self.child.wait())
            .await
            .expect("daemon stops after stdin closes")
            .expect("daemon exit status");
        assert!(status.success(), "daemon exited with {status}");
    }
}

fn shared_root() -> WritableRoot {
    WritableRoot::Host(WritableHostRoot {
        host: WRITABLE_ROOT_NAME.to_owned(),
        mount: WRITABLE_ROOT_MOUNT.to_owned(),
    })
}

fn undeclared_root() -> WritableRoot {
    WritableRoot::Host(WritableHostRoot {
        host: "undeclared".to_owned(),
        mount: WRITABLE_ROOT_MOUNT.to_owned(),
    })
}

fn writable_policy() -> ExecutionPolicy {
    ExecutionPolicy::builder()
        .timeout(Duration::from_secs(30))
        .cpu_time(Duration::from_secs(5))
        .memory_bytes(64 * 1024 * 1024)
        .processes(16)
        .output_bytes(64 * 1024)
        .build()
        .expect("complete execution policy")
}

/// `story:sdk-writable-roots`, portable lane: a root the daemon does not declare, and portable the
/// declared root too (no probe proved the bind), is refused with the daemon's own
/// `exec.writable-roots-host-unserved`, naming it; a session start reaches the daemon and keeps its
/// named refusal; and more than `MAX_WRITABLE_ROOTS` are refused by the SDK, so the daemon never
/// records the operation.
#[tokio::test]
async fn writable_roots_are_refused_by_the_daemon_by_name_and_bounded_by_the_sdk() {
    let daemon = DeclaredRootDaemon::start("sdk_writable_refused", None).await;
    assert!(
        daemon
            .client
            .machine()
            .facts
            .exec_writable_roots_host
            .is_none(),
        "without confinement no probe proves the bind"
    );
    let workspace = daemon
        .client
        .workspace()
        .empty()
        .create()
        .await
        .expect("workspace create");
    for (root, name) in [
        (undeclared_root(), "undeclared"),
        (shared_root(), WRITABLE_ROOT_NAME),
    ] {
        let Err(SdkError::Refusal(refusal)) = workspace
            .command("/bin/true")
            .policy(writable_policy())
            .writable_root(root.clone())
            .start()
            .await
        else {
            panic!("an unserved writable root is refused by the daemon")
        };
        assert_eq!(refusal.code, "exec.writable-roots-host-unserved");
        assert_eq!(
            refusal.message,
            format!("Writable host root {name} is not served by this host.")
        );
        let Err(SdkError::Refusal(refusal)) = workspace
            .pipe_session("/bin/true")
            .policy(writable_policy())
            .lease(Duration::from_secs(20))
            .input_limit_bytes(1024)
            .frame_limit_bytes(1024)
            .queued_frames(4)
            .writable_root(root)
            .start()
            .await
        else {
            panic!("a session start keeps the daemon's named refusal")
        };
        // Without confinement the session route refuses before it reads the roots; the delegated
        // case observes a session's refusal of an undeclared root.
        assert_eq!(refusal.code, "session.confinement-unavailable");
    }

    let operation_id = ulid::Ulid::generate().to_string();
    let mut command = workspace
        .command("/bin/true")
        .policy(writable_policy())
        .operation_id(&operation_id);
    for index in 0..=MAX_WRITABLE_ROOTS {
        command = command.writable_root(WritableRoot::Host(WritableHostRoot {
            host: WRITABLE_ROOT_NAME.to_owned(),
            mount: format!("/srv/root-{index}"),
        }));
    }
    let Err(SdkError::Protocol(message)) = command.start().await else {
        panic!("more than MAX_WRITABLE_ROOTS are refused by the SDK")
    };
    assert!(message.contains("writable roots"), "{message}");
    let Err(SdkError::Refusal(refusal)) = daemon.client.operation(&operation_id).await else {
        panic!("the over-bound start never reached the daemon")
    };
    assert_eq!(refusal.code, "resource.not-found");
    assert_eq!(
        std::fs::read_dir(&daemon.root)
            .expect("declared root")
            .count(),
        0,
        "nothing was written to the declared root"
    );
    daemon.stop().await;
}

/// `story:sdk-writable-roots`, delegated lane: an exec and a pipe session each name the declared
/// root, write a file through its mount, and the host reads both files; the exec's applied record
/// names what was bound, and an undeclared root is `exec.writable-roots-host-unserved` from both.
#[tokio::test]
#[allow(clippy::too_many_lines)] // One confined journey: exec, session, and the refusal beside them.
async fn delegated_writable_root_is_written_by_an_exec_and_a_session_and_read_on_the_host() {
    let Some(cgroup_root) = std::env::var_os("SUBSTRATE_VECTORS_CGROUP_ROOT") else {
        eprintln!(
            "delegated SDK writable-root lane absent: SUBSTRATE_VECTORS_CGROUP_ROOT is not set"
        );
        return;
    };
    let daemon = DeclaredRootDaemon::start("sdk_writable_delegated", Some(&cgroup_root)).await;
    assert_eq!(
        daemon.client.machine().facts.exec_writable_roots_host,
        Some(vec![WRITABLE_ROOT_NAME.to_owned()]),
        "the probe proved the declared bind"
    );
    let workspace = daemon
        .client
        .workspace()
        .empty()
        .create()
        .await
        .expect("workspace create");

    let output = workspace
        .command("/bin/sh")
        .args(["-c", "echo from-exec >/srv/substrate-shared/exec.txt"])
        .policy(writable_policy())
        .writable_root(shared_root())
        .run()
        .await
        .expect("exec with a writable root runs");
    assert_eq!(
        output.exec.exit.as_ref().and_then(|exit| exit.code),
        Some(0),
        "{:?}",
        output.exec
    );
    assert_eq!(
        std::fs::read_to_string(daemon.root.join("exec.txt")).expect("exec write on the host"),
        "from-exec\n"
    );
    let applied = output.exec.applied.as_ref().expect("applied confinement");
    assert_eq!(
        applied.writable_roots,
        vec![AppliedWritableRoot::Host {
            name: WRITABLE_ROOT_NAME.to_owned(),
            host_path: daemon.root.display().to_string(),
            mount: WRITABLE_ROOT_MOUNT.to_owned(),
        }]
    );

    let session = workspace
        .pipe_session("/bin/sh")
        // It waits for its line, so it is still running when the attachment opens.
        .args([
            "-c",
            "read line; echo \"$line\" >/srv/substrate-shared/session.txt",
        ])
        .policy(writable_policy())
        .lease(Duration::from_secs(20))
        .input_limit_bytes(1024)
        .frame_limit_bytes(1024)
        .queued_frames(4)
        .writable_root(shared_root())
        .start()
        .await
        .expect("session with a writable root starts");
    let mut channel = session.attach().await.expect("session attachment");
    channel
        .write(b"from-session\n")
        .await
        .expect("session input");
    let exit = tokio::time::timeout(Duration::from_secs(10), async {
        while let Some(frame) = channel.next_frame().await.expect("session frame") {
            if let PipeFrame::Exit { exit, .. } = frame {
                return exit;
            }
        }
        None
    })
    .await
    .expect("session ends");
    assert_eq!(exit.and_then(|exit| exit.code), Some(0));
    assert_eq!(
        std::fs::read_to_string(daemon.root.join("session.txt"))
            .expect("session write on the host"),
        "from-session\n"
    );

    let Err(SdkError::Refusal(refusal)) = workspace
        .command("/bin/true")
        .policy(writable_policy())
        .writable_root(undeclared_root())
        .start()
        .await
    else {
        panic!("an undeclared writable root is refused by the daemon")
    };
    assert_eq!(refusal.code, "exec.writable-roots-host-unserved");
    assert_eq!(
        refusal.message,
        "Writable host root undeclared is not served by this host."
    );
    let Err(SdkError::Refusal(refusal)) = workspace
        .pipe_session("/bin/true")
        .policy(writable_policy())
        .lease(Duration::from_secs(20))
        .input_limit_bytes(1024)
        .frame_limit_bytes(1024)
        .queued_frames(4)
        .writable_root(undeclared_root())
        .start()
        .await
    else {
        panic!("an undeclared writable root is refused for a session")
    };
    assert_eq!(refusal.code, "exec.writable-roots-host-unserved");
    eprintln!("sdk writable root delegated: executed");
    daemon.stop().await;
}

/// Design 26 § 1, portable lane: a host that proved no working directory publishes no
/// `exec.workdir` fact, and an exec that names one is the daemon's `exec.workdir-unserved` (501),
/// recorded under its operation id, never a run started somewhere else. A session start keeps the
/// refusal its route answers first. A path the wire's lexical rule refuses is refused by the SDK,
/// so the daemon never records the operation.
#[tokio::test]
async fn a_working_directory_is_unserved_by_name_without_the_fact() {
    let data = unix_socket::tempdir("workdir/substrate.sock");
    let root = data.path().join("workdir");
    let mut managed = ManagedDaemon::builder()
        .data_dir(&root)
        .deployment("sdk_workdir_unserved")
        .external_binary(daemon_binary())
        .startup_timeout(readiness::DAEMON_READINESS)
        .start()
        .await
        .expect("managed daemon starts");
    assert!(
        managed.client().machine().facts.exec_workdir.is_none(),
        "without confinement no probe proves a working directory"
    );
    let workspace = managed
        .client()
        .workspace()
        .empty()
        .create()
        .await
        .expect("workspace create");

    let operation_id = ulid::Ulid::generate().to_string();
    let Err(SdkError::Refusal(refusal)) = workspace
        .command("/usr/bin/true")
        .policy(writable_policy())
        .workdir("/workspace")
        .operation_id(&operation_id)
        .start()
        .await
    else {
        panic!("a working directory the host has not proved is refused by the daemon")
    };
    assert_eq!(refusal.class, RefusalClass::Unserved);
    assert_eq!(refusal.code, "exec.workdir-unserved");
    assert_eq!(refusal.address.as_deref(), Some("workdir"));
    assert_eq!(refusal.operation_id.as_deref(), Some(operation_id.as_str()));

    let Err(SdkError::Refusal(refusal)) = workspace
        .pipe_session("/usr/bin/true")
        .policy(writable_policy())
        .lease(Duration::from_secs(20))
        .input_limit_bytes(1024)
        .frame_limit_bytes(1024)
        .queued_frames(4)
        .workdir("/workspace")
        .start()
        .await
    else {
        panic!("a session start keeps the daemon's named refusal")
    };
    // Without confinement the session route refuses before it reads the working directory; the
    // delegated case starts a session in one.
    assert_eq!(refusal.code, "session.confinement-unavailable");

    let operation_id = ulid::Ulid::generate().to_string();
    let Err(SdkError::Protocol(message)) = workspace
        .command("/usr/bin/true")
        .policy(writable_policy())
        .workdir("/tmp")
        .operation_id(&operation_id)
        .start()
        .await
    else {
        panic!("a working directory outside every mount is refused by the SDK")
    };
    assert!(message.contains("working directory"), "{message}");
    let Err(SdkError::Refusal(refusal)) = managed.client().operation(&operation_id).await else {
        panic!("the lexically refused start never reached the daemon")
    };
    assert_eq!(refusal.code, "resource.not-found");
    managed.shutdown().await.expect("managed shutdown");
}

/// Design 26 § 1, delegated lane: an exec started with a working directory beneath the workspace
/// prints it and its applied record names it, a pipe session started in it runs there, and an
/// absent directory is `exec.workdir-missing` before anything runs.
#[tokio::test]
#[allow(clippy::too_many_lines)] // One confined journey: exec, session, and the refusal beside them.
async fn delegated_working_directory_is_where_an_exec_and_a_session_start() {
    const WORKDIR: &str = "/workspace/workdir-probe/sub";
    let Some(cgroup_root) = std::env::var_os("SUBSTRATE_VECTORS_CGROUP_ROOT") else {
        eprintln!("delegated SDK workdir lane absent: SUBSTRATE_VECTORS_CGROUP_ROOT is not set");
        return;
    };
    let data = unix_socket::tempdir("delegated-workdir/substrate.sock");
    let root = data.path().join("delegated-workdir");
    let mut managed = ManagedDaemon::builder()
        .data_dir(&root)
        .deployment("sdk_workdir_delegated")
        .external_binary(daemon_binary())
        .startup_timeout(readiness::DAEMON_READINESS)
        .cgroup_root(&cgroup_root)
        .start()
        .await
        .expect("delegated managed daemon starts");
    assert_eq!(
        managed.client().machine().facts.exec_workdir,
        Some(true),
        "a delegated host proves and publishes the working directory"
    );
    let workspace = managed
        .client()
        .workspace()
        .empty()
        .create()
        .await
        .expect("workspace create");
    let prepared = workspace
        .command("/bin/sh")
        .args(["-c", "mkdir -p workdir-probe/sub"])
        .policy(writable_policy())
        .run()
        .await
        .expect("the directory is made by a run in /workspace");
    assert_eq!(
        prepared.exec.exit.as_ref().and_then(|exit| exit.code),
        Some(0),
        "{:?}",
        prepared.exec
    );

    let output = workspace
        .command("/bin/sh")
        .args(["-c", "pwd -P"])
        .policy(writable_policy())
        .workdir(WORKDIR)
        .run()
        .await
        .expect("exec with a working directory runs");
    assert_eq!(
        output.exec.exit.as_ref().and_then(|exit| exit.code),
        Some(0),
        "{:?}",
        output.exec
    );
    assert_eq!(
        String::from_utf8_lossy(&output.stdout),
        format!("{WORKDIR}\n"),
        "the program starts in the requested directory"
    );
    assert_eq!(
        output
            .exec
            .applied
            .as_ref()
            .and_then(|applied| applied.workdir.as_deref()),
        Some(WORKDIR),
        "the applied record names the directory"
    );

    let session = workspace
        .pipe_session("/bin/sh")
        // It waits for its line, so it is still running when the attachment opens.
        .args([
            "-c",
            "read line; test \"$(pwd -P)\" = /workspace/workdir-probe/sub",
        ])
        .policy(writable_policy())
        .lease(Duration::from_secs(20))
        .input_limit_bytes(1024)
        .frame_limit_bytes(1024)
        .queued_frames(4)
        .workdir(WORKDIR)
        .start()
        .await
        .expect("session with a working directory starts");
    let mut channel = session.attach().await.expect("session attachment");
    channel.write(b"go\n").await.expect("session input");
    let exit = tokio::time::timeout(Duration::from_secs(10), async {
        while let Some(frame) = channel.next_frame().await.expect("session frame") {
            if let PipeFrame::Exit { exit, .. } = frame {
                return exit;
            }
        }
        None
    })
    .await
    .expect("session ends");
    assert_eq!(
        exit.and_then(|exit| exit.code),
        Some(0),
        "the session's program ran in the requested directory"
    );

    let Err(SdkError::Refusal(refusal)) = workspace
        .command("/bin/true")
        .policy(writable_policy())
        .workdir("/workspace/workdir-probe/absent")
        .start()
        .await
    else {
        panic!("an absent working directory is refused by the daemon")
    };
    assert_eq!(refusal.code, "exec.workdir-missing");
    eprintln!("sdk workdir delegated: executed");
    managed.shutdown().await.expect("managed shutdown");
}

/// The image's `/etc/os-release`, which a run on it reads in place of the host's.
const OCI_OS_RELEASE: &str = "ID=substrate-sdk-oci\n";

fn sha256_digest(bytes: &[u8]) -> String {
    use sha2::Digest as _;
    use std::fmt::Write as _;
    sha2::Sha256::digest(bytes)
        .iter()
        .fold("sha256:".to_owned(), |mut out, byte| {
            let _ = write!(out, "{byte:02x}");
            out
        })
}

/// Writes an OCI image layout at `layout` (`oci-layout`, `index.json` naming one manifest, and
/// `blobs/sha256/<hex>`) of one `tar+gzip` layer, returning the digest of its manifest.
fn write_oci_layout(layout: &std::path::Path, layer: &[u8]) -> String {
    let blobs = layout.join("blobs/sha256");
    std::fs::create_dir_all(&blobs).expect("the blob directory");
    let write = |bytes: &[u8]| {
        let digest = sha256_digest(bytes);
        std::fs::write(blobs.join(&digest["sha256:".len()..]), bytes).expect("a blob");
        digest
    };
    let config = serde_json::to_vec(&serde_json::json!({
        "architecture": "amd64",
        "os": "linux",
        "rootfs": { "type": "layers", "diff_ids": [] },
    }))
    .expect("the config");
    let manifest = serde_json::to_vec(&serde_json::json!({
        "schemaVersion": 2,
        "mediaType": "application/vnd.oci.image.manifest.v1+json",
        "config": {
            "mediaType": "application/vnd.oci.image.config.v1+json",
            "digest": write(&config),
            "size": config.len(),
        },
        "layers": [{
            "mediaType": "application/vnd.oci.image.layer.v1.tar+gzip",
            "digest": write(layer),
            "size": layer.len(),
        }],
    }))
    .expect("the manifest");
    let digest = write(&manifest);
    std::fs::write(
        layout.join("oci-layout"),
        br#"{"imageLayoutVersion":"1.0.0"}"#,
    )
    .expect("oci-layout");
    let index = serde_json::to_vec(&serde_json::json!({
        "schemaVersion": 2,
        "mediaType": "application/vnd.oci.image.index.v1+json",
        "manifests": [{
            "mediaType": "application/vnd.oci.image.manifest.v1+json",
            "digest": digest,
            "size": manifest.len(),
        }],
    }))
    .expect("the index");
    std::fs::write(layout.join("index.json"), index).expect("index.json");
    digest
}

/// ADR 0059, portable lane: without an image store no probe proves an OCI image, so
/// `Machine::image_oci()` is false, and the upload of a layout is refused by the daemon's
/// `image.archive-unserved` at `digest`, before any byte.
#[tokio::test]
async fn an_oci_image_is_unserved_by_name_without_the_fact() {
    let data = unix_socket::tempdir("oci/substrate.sock");
    let root = data.path().join("oci");
    let mut managed = ManagedDaemon::builder()
        .data_dir(&root)
        .deployment("sdk_oci_unserved")
        .external_binary(daemon_binary())
        .startup_timeout(readiness::DAEMON_READINESS)
        .start()
        .await
        .expect("managed daemon starts");
    assert!(!managed.client().machine().image_oci());
    let layout = data.path().join("layout");
    let layer = image_archive::ImageTar::default()
        .directory("etc")
        .file("etc/os-release", 0o644, OCI_OS_RELEASE.as_bytes())
        .gzip();
    write_oci_layout(&layout, &layer);
    let Err(SdkError::Refusal(refusal)) = managed.client().upload_oci_layout(&layout).await else {
        panic!("an OCI image is refused where no image store was proved")
    };
    assert_eq!(refusal.class, RefusalClass::Unserved);
    assert_eq!(refusal.code, "image.archive-unserved");
    assert_eq!(refusal.address.as_deref(), Some("digest"));
    managed.shutdown().await.expect("managed shutdown");
}

/// ADR 0059, delegated lane: the SDK uploads an OCI image layout and reads the record
/// `available` under the digest of the manifest its `index.json` names; an exec built with
/// `CommandBuilder::image` on it reads the image's `/etc/os-release`; a tar archive uploaded with
/// the same client reads `available` under its sha256; and `Machine::image_oci()` is true.
#[tokio::test]
async fn delegated_oci_image_is_uploaded_from_its_layout_and_run() {
    let Some(cgroup_root) = std::env::var_os("SUBSTRATE_VECTORS_CGROUP_ROOT") else {
        eprintln!("delegated SDK OCI image lane absent: SUBSTRATE_VECTORS_CGROUP_ROOT is not set");
        return;
    };
    let data = unix_socket::tempdir("delegated-oci/substrate.sock");
    let root = data.path().join("delegated-oci");
    let store = data.path().join("images");
    std::fs::create_dir(&store).expect("the store directory");
    std::fs::set_permissions(&store, std::fs::Permissions::from_mode(0o700))
        .expect("an owner-private store");
    let program = match image_archive::image_program(data.path()) {
        Ok(program) => program,
        Err(cause) => {
            eprintln!("sdk oci image delegated: ABSENT ({cause})");
            return;
        }
    };
    let mut managed = ManagedDaemon::builder()
        .data_dir(&root)
        .deployment("sdk_oci_delegated")
        .external_binary(daemon_binary())
        .startup_timeout(readiness::DAEMON_READINESS)
        .cgroup_root(&cgroup_root)
        .image_store(&store)
        .start()
        .await
        .expect("delegated managed daemon starts");
    let client = managed.client().clone();
    assert!(client.machine().image_oci(), "{:?}", client.machine().facts);

    let layout = data.path().join("layout");
    let layer = image_archive::ImageTar::default()
        .directory("bin")
        .file("bin/probe", 0o755, &program)
        .directory("etc")
        .file("etc/os-release", 0o644, OCI_OS_RELEASE.as_bytes())
        .gzip();
    let digest = write_oci_layout(&layout, &layer);
    let image = client
        .upload_oci_layout(&layout)
        .await
        .expect("the layout uploads");
    assert_eq!(image.digest, digest);
    assert_eq!(image.state, ImageState::Available);
    let read = client.get_image(&digest).await.expect("the record reads");
    assert_eq!(read.state, ImageState::Available);

    let workspace = client
        .workspace()
        .empty()
        .create()
        .await
        .expect("workspace create");
    let output = workspace
        .command("/bin/probe")
        .args(["cat", "/etc/os-release"])
        .policy(writable_policy())
        .image(&digest)
        .run()
        .await
        .expect("an exec on the image runs");
    assert_eq!(
        output.exec.exit.as_ref().and_then(|exit| exit.code),
        Some(0),
        "{:?}",
        output.exec
    );
    assert_eq!(output.stdout, OCI_OS_RELEASE.as_bytes());

    let archive = image_archive::ImageTar::default()
        .directory("etc")
        .file("etc/os-release", 0o644, b"ID=substrate-sdk-archive\n")
        .gzip();
    let uploaded = client
        .upload_image_archive(&archive)
        .await
        .expect("the archive uploads");
    assert_eq!(uploaded.digest, sha256_digest(&archive));
    assert_eq!(uploaded.state, ImageState::Available);
    eprintln!("sdk oci image delegated: executed");
    managed.shutdown().await.expect("managed shutdown");
}

/// The bounds of every workload run of these cases.
const WORKLOAD_LIMITS: WorkloadLimits = WorkloadLimits {
    processes: 16,
    memory_bytes: 64 * 1024 * 1024,
    cpu_millicores: 500,
};

/// How often a workload poll reads, and how long it reads before it fails.
const WORKLOAD_POLL: Duration = Duration::from_millis(100);
const WORKLOAD_DEADLINE: Duration = Duration::from_secs(5);

/// `cargo test` kills nothing, so the delegated workload function holds itself to the 60 s a
/// test may run.
const WORKLOAD_FUNCTION_BOUND: Duration = Duration::from_mins(1);

/// `story:sdk-drives-workload-routes` item 2, portable lane: without the delegated root no probe
/// proves a supervised workload, so `Machine::workload_supervised()` is false and a deploy is the
/// daemon's `workload.unserved` with status 501.
#[tokio::test]
async fn a_workload_deploy_is_unserved_by_name_without_the_fact() {
    let data = unix_socket::tempdir("workload/substrate.sock");
    let root = data.path().join("workload");
    let mut managed = ManagedDaemon::builder()
        .data_dir(&root)
        .deployment("sdk_workload_unserved")
        .external_binary(daemon_binary())
        .startup_timeout(readiness::DAEMON_READINESS)
        .start()
        .await
        .expect("managed daemon starts");
    assert!(!managed.client().machine().workload_supervised());
    let Err(SdkError::Refusal(refusal)) = managed
        .client()
        .workload("sdk-unserved")
        .image(format!("sha256:{}", "a".repeat(64)))
        .argv(["/bin/probe", "say", "sdk"])
        .limits(WORKLOAD_LIMITS)
        .deploy()
        .await
    else {
        panic!("a workload is refused where no probe proved one")
    };
    assert_eq!(refusal.class, RefusalClass::Unserved);
    assert_eq!(refusal.code, "workload.unserved");
    assert_eq!(refusal.status, Some(501));
    managed.shutdown().await.expect("managed shutdown");
}

/// Reads the workload `id` every [`WORKLOAD_POLL`] until its observed state is `state`, for at
/// most [`WORKLOAD_DEADLINE`].
async fn await_workload(client: &Client, id: &str, state: WorkloadState) -> WorkloadObservation {
    let deadline = tokio::time::Instant::now() + WORKLOAD_DEADLINE;
    loop {
        let workload = client.get_workload(id).await.expect("the workload reads");
        if workload.state == Some(state) {
            return workload;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "{id} is not {state:?} within {WORKLOAD_DEADLINE:?}: {workload:?}"
        );
        tokio::time::sleep(WORKLOAD_POLL).await;
    }
}

/// Follows the events of the workload `id` from `cursor` every [`WORKLOAD_POLL`] until one is
/// `transition`, for at most [`WORKLOAD_DEADLINE`], and returns the cursor after the page that
/// held it, so an event later on that page is not read again by the next call.
async fn await_workload_event(
    client: &Client,
    id: &str,
    cursor: Option<String>,
    transition: &str,
) -> Option<String> {
    let deadline = tokio::time::Instant::now() + WORKLOAD_DEADLINE;
    let mut cursor = cursor;
    let mut seen = Vec::new();
    loop {
        let page = client
            .workload_events(id, cursor.as_deref(), 1000)
            .await
            .expect("the workload's events read");
        cursor = Some(page.next_cursor.clone());
        for event in page.events {
            assert_eq!(event.workload, id, "only the workload's own events");
            if event.transition == transition {
                return cursor;
            }
            seen.push(event.transition);
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "no {transition} of {id} within {WORKLOAD_DEADLINE:?}; seen {seen:?}"
        );
        tokio::time::sleep(WORKLOAD_POLL).await;
    }
}

/// `story:sdk-drives-workload-routes` items 1, 3, 4, 10 and 11, delegated lane, on one daemon:
/// the SDK uploads a tar image, reads `Machine::workload_supervised()` true, deploys a workload
/// on the image's digest twice under one operation id and lists one, sees it `running`, reads
/// its log and its `workload.running` event, stops it and receives `workload.stopped`, starts it
/// again and reads run 2 on the uploaded digest, stops it again and deletes it.
#[tokio::test]
#[allow(clippy::too_many_lines)] // One daemon drives one workload from deploy to delete.
async fn delegated_workload_is_driven_from_deploy_to_delete() {
    let began = std::time::Instant::now();
    let Some(cgroup_root) = std::env::var_os("SUBSTRATE_VECTORS_CGROUP_ROOT") else {
        eprintln!("delegated SDK workload lane absent: SUBSTRATE_VECTORS_CGROUP_ROOT is not set");
        return;
    };
    let data = unix_socket::tempdir("delegated-wl/substrate.sock");
    let root = data.path().join("delegated-wl");
    let store = data.path().join("images");
    std::fs::create_dir(&store).expect("the store directory");
    std::fs::set_permissions(&store, std::fs::Permissions::from_mode(0o700))
        .expect("an owner-private store");
    let program = match image_archive::image_program(data.path()) {
        Ok(program) => program,
        Err(cause) => {
            eprintln!("sdk workload delegated: ABSENT ({cause})");
            return;
        }
    };
    let mut managed = ManagedDaemon::builder()
        .data_dir(&root)
        .deployment("sdk_workload_delegated")
        .external_binary(daemon_binary())
        .startup_timeout(readiness::DAEMON_READINESS)
        .cgroup_root(&cgroup_root)
        .image_store(&store)
        .start()
        .await
        .expect("delegated managed daemon starts");
    let client = managed.client().clone();

    // Item 3: the fact before the first deploy.
    assert!(
        client.machine().workload_supervised(),
        "{:?}",
        client.machine().facts
    );
    eprintln!("sdk workload supervised delegated: executed");

    let archive = image_archive::ImageTar::default()
        .directory("bin")
        .file("bin/probe", 0o755, &program)
        .gzip();
    let image = client
        .upload_image_archive(&archive)
        .await
        .expect("the archive uploads");
    assert_eq!(image.state, ImageState::Available);
    let digest = image.digest;

    // Item 4: the first deploy, sent twice under one operation id.
    let deploy = client
        .workload("sdk-workload")
        .image(&digest)
        .argv(["/bin/probe", "say", "sdk"])
        .limits(WORKLOAD_LIMITS)
        .label("case", "sdk")
        .operation_id(ulid::Ulid::generate().to_string());
    let first = deploy
        .clone()
        .deploy()
        .await
        .expect("the deploy is answered");
    let second = deploy
        .deploy()
        .await
        .expect("the replayed deploy is answered");
    assert_eq!(first.id, second.id, "one operation id names one workload");
    let listed = client.list_workloads().await.expect("the workloads list");
    assert_eq!(
        listed
            .iter()
            .map(|workload| workload.id.as_str())
            .collect::<Vec<_>>(),
        [first.id.as_str()],
        "the replay deployed nothing more"
    );
    eprintln!("sdk workload deploy replay delegated: executed");
    let id = first.id;

    // Item 1: running, a log line, `workload.running`, a stop and `workload.stopped`.
    await_workload(&client, &id, WorkloadState::Running).await;
    let deadline = tokio::time::Instant::now() + WORKLOAD_DEADLINE;
    loop {
        let logs = client.workload_logs(&id).await.expect("the log ring reads");
        assert_eq!(logs.workload, id);
        if logs
            .lines
            .iter()
            .any(|line| line.stream == WorkloadLogStream::Stdout && line.text == "sdk out")
        {
            break;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "no log line within {WORKLOAD_DEADLINE:?}: {logs:?}"
        );
        tokio::time::sleep(WORKLOAD_POLL).await;
    }
    let cursor = await_workload_event(&client, &id, None, "workload.running").await;
    client
        .stop_workload(&id, None)
        .await
        .expect("the stop is answered");
    await_workload(&client, &id, WorkloadState::Stopped).await;
    let cursor = await_workload_event(&client, &id, cursor, "workload.stopped").await;

    // Item 10: a start, `running` again, run 2 on the uploaded digest, and the list.
    client
        .start_workload(&id, None)
        .await
        .expect("the start is answered");
    await_workload(&client, &id, WorkloadState::Running).await;
    let workload = client.get_workload(&id).await.expect("the workload reads");
    let applied = workload
        .applied
        .expect("a running workload's applied record");
    assert_eq!(applied.run, 2);
    assert_eq!(applied.image.digest, digest);
    let listed = client.list_workloads().await.expect("the workloads list");
    assert!(
        listed.iter().any(|workload| workload.id == id),
        "{listed:?}"
    );
    client
        .stop_workload(&id, None)
        .await
        .expect("the second stop is answered");
    await_workload(&client, &id, WorkloadState::Stopped).await;
    await_workload_event(&client, &id, cursor, "workload.stopped").await;
    eprintln!("sdk workload start list get delegated: executed");

    assert!(
        client
            .delete_workload(&id, None)
            .await
            .expect("the delete is answered")
    );
    let Err(SdkError::Refusal(refusal)) = client.get_workload(&id).await else {
        panic!("a deleted workload is no record")
    };
    assert_eq!(refusal.code, "workload.not-found");
    eprintln!("sdk workload delegated: executed");
    managed.shutdown().await.expect("managed shutdown");

    // Item 11.
    let elapsed = began.elapsed();
    eprintln!("sdk workload elapsed {}", elapsed.as_millis());
    assert!(
        elapsed < WORKLOAD_FUNCTION_BOUND,
        "the workload cases ran {elapsed:?}, over {WORKLOAD_FUNCTION_BOUND:?}"
    );
}

/// A managed daemon on the delegated root with an image of the probe program, and the image's
/// digest; `None` where the lane is absent, its line printed.
async fn delegated_workload_daemon(
    case: &str,
    deployment: &str,
) -> Option<(tempfile::TempDir, ManagedDaemon, String)> {
    let Some(cgroup_root) = std::env::var_os("SUBSTRATE_VECTORS_CGROUP_ROOT") else {
        eprintln!("{case}: absent: SUBSTRATE_VECTORS_CGROUP_ROOT is not set");
        return None;
    };
    let data = unix_socket::tempdir("policy-wl/substrate.sock");
    let root = data.path().join("policy-wl");
    let store = data.path().join("images");
    std::fs::create_dir(&store).expect("the store directory");
    std::fs::set_permissions(&store, std::fs::Permissions::from_mode(0o700))
        .expect("an owner-private store");
    let program = match image_archive::image_program(data.path()) {
        Ok(program) => program,
        Err(reason) => {
            eprintln!("{case}: ABSENT ({reason})");
            return None;
        }
    };
    let managed = ManagedDaemon::builder()
        .data_dir(&root)
        .deployment(deployment)
        .external_binary(daemon_binary())
        .startup_timeout(readiness::DAEMON_READINESS)
        .cgroup_root(&cgroup_root)
        .image_store(&store)
        .start()
        .await
        .expect("delegated managed daemon starts");
    assert!(managed.client().machine().workload_supervised());
    let archive = image_archive::ImageTar::default()
        .directory("bin")
        .file("bin/probe", 0o755, &program)
        .gzip();
    let image = managed
        .client()
        .upload_image_archive(&archive)
        .await
        .expect("the archive uploads");
    Some((data, managed, image.digest))
}

/// Reads the workload `id` every [`WORKLOAD_POLL`] until `holds` is true of it, for at most
/// `deadline`.
async fn await_workload_where(
    client: &Client,
    id: &str,
    deadline: Duration,
    holds: impl Fn(&WorkloadObservation) -> bool,
) -> WorkloadObservation {
    let until = tokio::time::Instant::now() + deadline;
    loop {
        let workload = client.get_workload(id).await.expect("the workload reads");
        if holds(&workload) {
            return workload;
        }
        assert!(
            tokio::time::Instant::now() < until,
            "{id} within {deadline:?}: {workload:?}"
        );
        tokio::time::sleep(WORKLOAD_POLL).await;
    }
}

/// Holds a delegated case to the 60 s a test may run, which `cargo test` does not.
fn within_the_bound(began: std::time::Instant, case: &str) {
    let elapsed = began.elapsed();
    assert!(
        elapsed < WORKLOAD_FUNCTION_BOUND,
        "{case} ran {elapsed:?}, over {WORKLOAD_FUNCTION_BOUND:?}"
    );
}

/// `story:a-workload-restarts-by-policy-and-ends-with-its-lease` § 7 item 1: a workload deployed
/// with the `on-failure` policy on a program that exits 3 is restarted within 4 s.
#[tokio::test]
async fn delegated_workload_restarts_by_its_policy() {
    const CASE: &str = "sdk workload policy restart delegated";
    let began = std::time::Instant::now();
    let Some((_data, mut managed, digest)) =
        delegated_workload_daemon(CASE, "sdk_workload_policy").await
    else {
        return;
    };
    let client = managed.client().clone();
    let deployed = client
        .workload("sdk-crashing")
        .image(&digest)
        .argv(["/bin/probe", "cat", "/absent"])
        .restart(WorkloadRestart::OnFailure)
        .limits(WORKLOAD_LIMITS)
        .deploy()
        .await
        .expect("the deploy is answered");
    assert_eq!(deployed.restart, WorkloadRestart::OnFailure);
    let restarted =
        await_workload_where(&client, &deployed.id, Duration::from_secs(4), |workload| {
            workload.restarts >= 1
        })
        .await;
    assert_eq!(restarted.last_exit.and_then(|exit| exit.code), Some(3));
    client
        .stop_workload(&deployed.id, None)
        .await
        .expect("the stop is answered");
    eprintln!("{CASE}: executed");
    managed.shutdown().await.expect("managed shutdown");
    within_the_bound(began, CASE);
}

/// § 7 item 2: the client's restart call raises `restarts` by one.
#[tokio::test]
async fn delegated_workload_restart_call_counts_one() {
    const CASE: &str = "sdk workload restart call delegated";
    let began = std::time::Instant::now();
    let Some((_data, mut managed, digest)) =
        delegated_workload_daemon(CASE, "sdk_workload_restart").await
    else {
        return;
    };
    let client = managed.client().clone();
    let deployed = client
        .workload("sdk-restarted")
        .image(&digest)
        .argv(["/bin/probe", "say", "sdk"])
        .limits(WORKLOAD_LIMITS)
        .deploy()
        .await
        .expect("the deploy is answered");
    let restarted = client
        .restart_workload(&deployed.id, None)
        .await
        .expect("the restart is answered");
    assert_eq!(restarted.restarts, deployed.restarts + 1);
    assert_eq!(restarted.state, Some(WorkloadState::Running));
    let read = await_workload(&client, &deployed.id, WorkloadState::Running).await;
    assert_eq!(read.restarts, deployed.restarts + 1);
    client
        .stop_workload(&deployed.id, None)
        .await
        .expect("the stop is answered");
    eprintln!("{CASE}: executed");
    managed.shutdown().await.expect("managed shutdown");
    within_the_bound(began, CASE);
}

/// § 7 item 3: a workload deployed with a lease of 2,000 ms and renewed after 1,000 ms still runs
/// 2,500 ms after its deploy.
#[tokio::test]
async fn delegated_workload_lease_renewed_keeps_it_running() {
    const CASE: &str = "sdk workload lease renewed delegated";
    let began = std::time::Instant::now();
    let Some((_data, mut managed, digest)) =
        delegated_workload_daemon(CASE, "sdk_workload_lease").await
    else {
        return;
    };
    let client = managed.client().clone();
    let deployed_at = tokio::time::Instant::now();
    let deployed = client
        .workload("sdk-leased")
        .image(&digest)
        .argv(["/bin/probe", "say", "sdk"])
        .limits(WORKLOAD_LIMITS)
        .lease(Duration::from_secs(2))
        .deploy()
        .await
        .expect("the deploy is answered");
    assert_eq!(deployed.lease_ttl, Some(Duration::from_secs(2)));
    tokio::time::sleep_until(deployed_at + Duration::from_secs(1)).await;
    client
        .renew_workload_lease(&deployed.id, Duration::from_secs(2), None)
        .await
        .expect("the renewal is answered");
    tokio::time::sleep_until(deployed_at + Duration::from_millis(2_500)).await;
    let read = client
        .get_workload(&deployed.id)
        .await
        .expect("the workload reads");
    assert_eq!(read.state, Some(WorkloadState::Running), "{read:?}");
    client
        .stop_workload(&deployed.id, None)
        .await
        .expect("the stop is answered");
    eprintln!("{CASE}: executed");
    managed.shutdown().await.expect("managed shutdown");
    within_the_bound(began, CASE);
}

/// Adversary pass on the SDK and CLI review of 0.24.0 (`tests/adversary_review_0_24/mod.rs`).
#[path = "adversary_review_0_24/mod.rs"]
mod adversary_review_0_24;
