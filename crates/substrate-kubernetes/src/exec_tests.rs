//! The exec path on the fake API server (design 34 § 12 U9): each § 5 exec row, signals, a force
//! delete, a 410 in the middle of a run, the frame a child cannot forge and the non-frame line
//! that is refused. The fake has no kubelet; a case plays it, writing the Pod's status and its
//! log, and two cases run the real executor in-process to make that log. Every case runs once, in
//! seconds.

use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use chrono::Utc;
use serde_json::{Value, json};
use substrate_executor::frame::{Applied, Control, ExitRecord, Frame, Refusal};
use substrate_executor::spec::RunSpec;
use substrate_host::{
    BackendKind, BackendLedger, BackendName, BackendRecord, BackendRole, DispatchOutcome,
    Driver as _, DriverError, DriverErrorClass, ExecObservation, UidBinding,
};
use substrate_kubernetes_client::fake::{FakeCluster, Fault};
use substrate_kubernetes_client::{Api, Method, kubeconfig};
use substrate_wire::{
    BaselineEnvironment, ConfinementRequest, ExecEnvironment, ExecLimits, ExecMeasurement,
    ExecOutputQuery, ExecSignalInput, ExecStartInput, ExecState, ExecutionCapsuleInput,
    NetworkMode, OutputStream, ReadOnlyFile, ReadOnlyRoot, SandboxProfile, SecretSlotRequest,
    Signal, StorageLimit, WorkspaceAccess, WritableGitRoot, WritableHostRoot, WritableRoot,
};

use crate::driver_tests::ManualClock;
use crate::lease::Clock;
use crate::logs::EXECUTOR_PROTOCOL;
use crate::names::{self, DEPLOYMENT_LABEL, MANAGED_BY, MANAGED_BY_LABEL, OPERATION_ANNOTATION};
use crate::rules::{DEFAULT_RESOURCE_RULES, ROLE_RULES};
use crate::{API_FAILED, CAPABILITY_STALE, EXTENSION, NamespaceDriver};

const DEPLOYMENT: &str = "deploy-a";
const TOKEN: &str = "fake-token-never-quoted";
const POLICY: &str = "default-deny";
const DIGEST: &str = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";
const WORKSPACE: &str = "ws_0001";
const NODE: &str = "node-a";
/// What [`input`] names for the admitted snapshot: [`Rig::start`] puts the digest of the snapshot
/// the driver states at that moment in its place.
const SNAPSHOT: &str = "sha256:the-snapshot-stated-when-the-start-is-made";
const POD_CREATE: &str = "POST /api/v1/namespaces/substrate/pods";

/// The daemon's ledger, in memory: one row per reserved name, paged as the store pages it.
#[derive(Default)]
struct MemoryLedger {
    rows: Mutex<BTreeMap<String, BackendRecord>>,
}

impl MemoryLedger {
    fn reserve(&self, kind: BackendKind, id: &str, role: BackendRole, name: &str) {
        self.lock().insert(
            name.to_owned(),
            BackendRecord {
                kind,
                resource_id: id.to_owned(),
                role,
                name: name.to_owned(),
                operation_digest: "ab".repeat(32),
                uid: None,
                created_at: Utc::now(),
                settled_at: None,
            },
        );
    }

    fn row(&self, name: &str) -> BackendRecord {
        self.lock().get(name).cloned().expect("the row is reserved")
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, BTreeMap<String, BackendRecord>> {
        self.rows.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

impl BackendLedger for MemoryLedger {
    fn recorded(&self, kind: BackendKind, id: &str) -> Result<Vec<BackendRecord>, DriverError> {
        Ok(self
            .lock()
            .values()
            .filter(|row| row.kind == kind && row.resource_id == id)
            .cloned()
            .collect())
    }

    fn bind_uid(&self, name: &str, uid: &str) -> Result<UidBinding, DriverError> {
        let mut rows = self.lock();
        let Some(row) = rows.get_mut(name) else {
            return Ok(UidBinding::Unrecorded);
        };
        if row.settled_at.is_some() {
            return Ok(UidBinding::Settled);
        }
        match &row.uid {
            Some(bound) if bound != uid => Ok(UidBinding::Collision {
                bound: bound.clone(),
            }),
            _ => {
                row.uid = Some(uid.to_owned());
                Ok(UidBinding::Bound)
            }
        }
    }

    fn settle(&self, name: &str) -> Result<bool, DriverError> {
        Ok(self.lock().get_mut(name).is_some_and(|row| {
            row.settled_at = Some(Utc::now());
            true
        }))
    }

    fn reserve_probe(&self, _nonce: &str, _names: &[BackendName]) -> Result<(), DriverError> {
        Ok(())
    }

    fn unsettled(&self, after: Option<&str>) -> Result<Vec<BackendRecord>, DriverError> {
        Ok(self
            .lock()
            .values()
            .filter(|row| row.settled_at.is_none())
            .filter(|row| after.is_none_or(|after| row.name.as_str() > after))
            .take(2)
            .cloned()
            .collect())
    }
}

fn extension() -> Value {
    json!({
        "storage_class": "standard",
        "workspace_size_bytes": 1_073_741_824_u64,
        "executor_image": format!("registry.invalid/substrate/executor@sha256:{DIGEST}"),
        "exec_image": format!("registry.invalid:5000/busybox@sha256:{DIGEST}"),
        "default_deny_policy": POLICY,
        "egress_probe_address": "192.0.2.10:443",
        "pod_pids_limit": 1024,
        "container_log_max_bytes": 10_485_760,
    })
}

fn kubeconfig_with(fake: &FakeCluster, extension: Option<Value>) -> Vec<u8> {
    let mut config = fake.kubeconfig();
    if let Some(extension) = extension {
        config["contexts"][0]["context"]["extensions"] =
            json!([{"name": EXTENSION, "extension": extension}]);
    }
    serde_json::to_vec(&config).expect("the kubeconfig serializes")
}

/// A driver over `fake` that records in `ledger` and reads `clock`, not yet opened.
fn driver_over(
    fake: &FakeCluster,
    ledger: &Arc<MemoryLedger>,
    clock: &Arc<ManualClock>,
) -> NamespaceDriver {
    NamespaceDriver::parse_with_clock(
        &kubeconfig_with(fake, Some(extension())),
        DEPLOYMENT,
        Arc::clone(ledger) as Arc<dyn BackendLedger>,
        Arc::clone(clock) as Arc<dyn Clock>,
    )
    .expect("the configuration loads")
}

/// A client of the fake with no driver settings: the kubelet, an operator or another party.
fn admin(fake: &FakeCluster) -> Api {
    let bytes = kubeconfig_with(fake, None);
    kubeconfig::parse(&bytes, |_, _| Ok(()))
        .expect("the fake's kubeconfig loads")
        .0
}

fn exact_rules() -> Vec<Value> {
    ROLE_RULES
        .iter()
        .chain(DEFAULT_RESOURCE_RULES.iter())
        .map(|(group, resource, verbs)| {
            json!({"verbs": verbs, "apiGroups": [group], "resources": [resource]})
        })
        .collect()
}

/// An open driver over a fake whose workspace `ws_0001` has its PVC and keeper bound, with a
/// probe that proved every fact on `NODE`, the keeper's node.
struct Rig {
    fake: FakeCluster,
    driver: NamespaceDriver,
    ledger: Arc<MemoryLedger>,
    clock: Arc<ManualClock>,
    admin: Api,
    pvc: String,
    pvc_uid: String,
}

async fn rig() -> Rig {
    let fake = FakeCluster::start("substrate", TOKEN).expect("the fake starts");
    fake.set_rules(exact_rules());
    fake.seed(
        "networkpolicies",
        json!({
            "metadata": {"name": POLICY},
            "spec": {"podSelector": {}, "policyTypes": ["Ingress", "Egress"]},
        }),
    )
    .expect("the policy is stored");
    fake.enforce_restricted(true);
    let ledger = Arc::new(MemoryLedger::default());
    let clock = ManualClock::new();
    let driver = driver_over(&fake, &ledger, &clock);
    driver.open().await.expect("the driver opens");
    driver.prove_on(NODE);

    let labels = |role: &str| {
        json!({
            MANAGED_BY_LABEL: MANAGED_BY,
            DEPLOYMENT_LABEL: names::deployment_label(DEPLOYMENT),
            "b10x-substrate/role": role,
        })
    };
    let pvc = names::workspace_pvc(DEPLOYMENT, WORKSPACE);
    let keeper = names::keeper_pod(DEPLOYMENT, WORKSPACE);
    let claim = fake
        .seed(
            "persistentvolumeclaims",
            json!({"metadata": {"name": pvc, "labels": labels("pvc")}, "spec": {}}),
        )
        .expect("the PVC is stored");
    let held = fake
        .seed(
            "pods",
            json!({
                "metadata": {"name": keeper, "labels": labels("keeper")},
                "spec": {"nodeName": NODE, "restartPolicy": "Always"},
            }),
        )
        .expect("the keeper is stored");
    ledger.reserve(BackendKind::Workspace, WORKSPACE, BackendRole::Pvc, &pvc);
    ledger.reserve(
        BackendKind::Workspace,
        WORKSPACE,
        BackendRole::Keeper,
        &keeper,
    );
    let pvc_uid = uid(&claim);
    ledger.bind_uid(&pvc, &pvc_uid).expect("binds");
    ledger.bind_uid(&keeper, &uid(&held)).expect("binds");
    let admin = admin(&fake);
    Rig {
        fake,
        driver,
        ledger,
        clock,
        admin,
        pvc,
        pvc_uid,
    }
}

fn uid(object: &Value) -> String {
    object["metadata"]["uid"]
        .as_str()
        .expect("a stored object has a uid")
        .to_owned()
}

fn input(argv: &[&str]) -> ExecStartInput {
    ExecStartInput {
        image: None,
        workspace: WORKSPACE.to_owned(),
        argv: argv.iter().map(|part| (*part).to_owned()).collect(),
        env: ExecEnvironment {
            allow: vec![BaselineEnvironment::Path, BaselineEnvironment::Lang],
            set: BTreeMap::from([("GREETING".to_owned(), "$(HOME) $$".to_owned())]),
        },
        sandbox: ConfinementRequest {
            requires: None,
            capability_snapshot: SNAPSHOT.to_owned(),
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
            timeout_ms: 10_000,
            output_bytes: 65_536,
            processes: 1_024,
            memory_bytes: 67_108_864,
            cpu_millis: 5_000,
        },
        wait: false,
        workspace_access: WorkspaceAccess::ReadWrite,
        scratch: None,
        measurements: BTreeSet::new(),
        read_only_roots: Vec::new(),
        read_only_files: Vec::new(),
        secret_slots: Vec::new(),
        capsule: None,
        lease_ttl_ms: None,
        workdir: None,
        writable_roots: Vec::new(),
    }
}

impl Rig {
    /// Reserves the exec's `pod` row, as the daemon does with the operation's `accepted` state.
    fn reserve(&self, id: &str) -> String {
        let pod = names::exec_pod(DEPLOYMENT, id);
        self.ledger
            .reserve(BackendKind::Exec, id, BackendRole::Pod, &pod);
        pod
    }

    /// Starts `input` as the daemon dispatches it. An input that names [`SNAPSHOT`] is admitted
    /// now: it names the snapshot the driver states when the start is made, as a client that has
    /// just read the machine route does.
    async fn start(&self, id: &str, input: &ExecStartInput) -> DispatchOutcome<ExecObservation> {
        self.reserve(id);
        let mut admitted = input.clone();
        if admitted.sandbox.capability_snapshot == SNAPSHOT {
            admitted.sandbox.capability_snapshot = self.driver.machine().snapshot;
        }
        self.driver.exec_start(id, &self.pvc, &admitted).await
    }

    async fn started(&self, id: &str, input: &ExecStartInput) -> ExecObservation {
        match self.start(id, input).await {
            DispatchOutcome::Observed(observation) => observation,
            DispatchOutcome::NotDispatched(error)
            | DispatchOutcome::ContainedAbsent(error)
            | DispatchOutcome::OutcomeUnknown(error) => {
                panic!(
                    "the start was not observed: {} {}",
                    error.code, error.message
                )
            }
        }
    }

    fn pod(&self, name: &str) -> Option<Value> {
        self.fake.object("pods", name)
    }

    fn pod_creates(&self) -> usize {
        self.fake
            .requests()
            .iter()
            .filter(|request| request.starts_with(POD_CREATE) && !request.contains("dryRun="))
            .count()
    }

    /// The kubelet writes `status` (and binds the Pod to `NODE`) through the API.
    async fn kubelet_status(&self, name: &str, status: Value) {
        let mut pod = self.pod(name).expect("the Pod is present");
        pod["spec"]["nodeName"] = json!(NODE);
        pod["status"] = status;
        self.admin
            .update(&format!("{}/{name}", self.admin.pods()), &pod)
            .await
            .expect("the kubelet's status is stored");
    }

    async fn running(&self, name: &str) {
        self.kubelet_status(
            name,
            json!({"phase": "Running", "containerStatuses": [{"name": "run", "state": {"running": {}}}]}),
        )
        .await;
    }

    /// The run container ended with `code`, `log` is its log, and the Pod's phase says so.
    async fn terminated(&self, name: &str, code: i32, log: &[u8]) {
        self.fake.set_log(name, log);
        let phase = if code == 0 { "Succeeded" } else { "Failed" };
        self.kubelet_status(
            name,
            json!({
                "phase": phase,
                "containerStatuses": [{"name": "run", "state": {"terminated": {"exitCode": code, "reason": if code == 0 { "Completed" } else { "Error" }}}}],
            }),
        )
        .await;
    }

    /// Plays the kubelet with the real executor: decodes the Pod's run spec from its command,
    /// runs it under a test cgroup root that applies exactly its bounds, and stores the log and
    /// the terminated status. Returns the spec the Pod carried.
    async fn run_executor(&self, name: &str) -> RunSpec {
        let pod = self.pod(name).expect("the Pod is present");
        let command: Vec<String> = pod["spec"]["containers"][0]["command"]
            .as_array()
            .expect("a command")
            .iter()
            .map(|part| part.as_str().expect("a string").to_owned())
            .collect();
        assert_eq!(command[..2], ["/.substrate/substrate-executor", "run"]);
        let spec = RunSpec::decode_parts(&command[2..]).expect("the spec decodes");
        let cgroup = tempfile::tempdir().expect("a test cgroup root");
        std::fs::write(
            cgroup.path().join("memory.max"),
            spec.memory_bytes.to_string(),
        )
        .expect("memory.max");
        std::fs::write(
            cgroup.path().join("cpu.max"),
            format!("{} 100000", spec.cpu_millicores * 100),
        )
        .expect("cpu.max");
        std::fs::write(cgroup.path().join("pids.max"), "max").expect("pids.max");
        let root: PathBuf = cgroup.path().to_owned();
        let run = spec.clone();
        let (code, log) = tokio::task::spawn_blocking(move || {
            let mut log = Vec::new();
            let code = substrate_executor::run::run(&run, &root, &mut log).expect("the run");
            (code, log)
        })
        .await
        .expect("the executor thread");
        self.terminated(name, code, &log).await;
        spec
    }

    async fn deleted_grace(&self, name: &str) -> Option<u64> {
        let path = format!(
            "{}?watch=1&fieldSelector=metadata.name%3D{name}&resourceVersion=1&timeoutSeconds=1",
            self.admin.pods()
        );
        let mut watch = self.admin.watch(&path).await.ok()?;
        while let Ok(Some(event)) = watch.next_event().await {
            if event.kind == "DELETED" {
                return event.object["metadata"]["deletionGracePeriodSeconds"].as_u64();
            }
        }
        None
    }

    fn output(&self, id: &str, stream: OutputStream) -> Result<Vec<u8>, DriverError> {
        use base64::Engine as _;
        let slice = self.driver.exec_output(
            id,
            &ExecOutputQuery {
                stream,
                offset: 0,
                limit_bytes: 65_536,
            },
        )?;
        assert!(slice.eof, "a terminal exec's output is whole");
        Ok(base64::engine::general_purpose::STANDARD
            .decode(slice.content.data)
            .expect("base64"))
    }
}

fn frame(frame: &Frame) -> String {
    frame.encode().expect("encodes") + "\n"
}

fn applied_line(memory_bytes: u64, cpu_millicores: u64) -> String {
    frame(&Frame::Control(Control::Applied(Applied {
        memory_bytes: Some(memory_bytes),
        cpu_millicores: Some(cpu_millicores),
        pids_max: Some("max".to_owned()),
    })))
}

fn exit_line(code: i32) -> String {
    frame(&Frame::Control(Control::Exit(ExitRecord::Code(code))))
}

/// § 5 exec start: the Pod is created with the workspace PVC as owner and the keeper's node as
/// its only node, its uid is bound to the row, and the start answers running. The kubelet then
/// runs the real executor: the end comes from the API's exit code, the output byte for byte from
/// the log (`$`, spaces and non-ASCII untouched, the environment exactly the host rule's), and
/// the Pod is deleted under its uid.
#[tokio::test]
async fn a_start_creates_the_pod_binds_its_uid_and_reads_the_end_from_its_log() {
    let rig = rig().await;
    let id = "exec_0001";
    let script = "printf '%s|%s|%s' \"$1\" \"$GREETING\" \"$PATH\"; printf 'to err' >&2; exit 3";
    let start = input(&["/bin/sh", "-c", script, "sh", "$(HOME) $$ \u{fc} x"]);
    let observation = rig.started(id, &start).await;
    assert_eq!(observation.resource.state, ExecState::Running);
    assert_eq!(observation.resource.exit, None);
    let name = names::exec_pod(DEPLOYMENT, id);
    let pod = rig.pod(&name).expect("the Pod is stored");
    assert_eq!(
        rig.ledger.row(&name).uid.as_deref(),
        Some(uid(&pod).as_str())
    );
    assert_eq!(
        pod["metadata"]["ownerReferences"][0]["uid"],
        rig.pvc_uid.as_str()
    );
    assert_eq!(
        pod["spec"]["affinity"]["nodeAffinity"]["requiredDuringSchedulingIgnoredDuringExecution"]["nodeSelectorTerms"]
            [0]["matchExpressions"][0]["values"],
        json!([NODE])
    );
    assert_eq!(
        pod["metadata"]["annotations"][OPERATION_ANNOTATION],
        format!("sha256:{}", "ab".repeat(32))
    );
    assert!(pod["spec"]["containers"][0].get("env").is_none());

    let spec = rig.run_executor(&name).await;
    assert_eq!(
        spec.env,
        BTreeMap::from([
            ("GREETING".to_owned(), "$(HOME) $$".to_owned()),
            ("LANG".to_owned(), "C.UTF-8".to_owned()),
            ("PATH".to_owned(), "/usr/bin:/bin".to_owned()),
        ])
    );
    let ended = rig.driver.exec_observe(id).await.expect("observed");
    assert_eq!(ended.resource.state, ExecState::Exited);
    let exit = ended.resource.exit.clone().expect("an exit");
    assert_eq!((exit.code, exit.signal), (Some(3), None));
    assert!(ended.output_complete);
    assert_eq!(
        ended.stdout,
        "$(HOME) $$ \u{fc} x|$(HOME) $$|/usr/bin:/bin".as_bytes()
    );
    assert_eq!(
        rig.output(id, OutputStream::Stderr).expect("stderr"),
        b"to err"
    );
    assert!(
        rig.pod(&name).is_none(),
        "the Pod is deleted once its end is read"
    );
    assert_eq!(rig.driver.exec_completed(), vec![ended.clone()]);
    rig.driver.exec_acknowledge(&ended);
    assert!(rig.driver.exec_completed().is_empty());
}

/// § 7.3: the child's descriptors are pipes the executor frames, so a child that prints a frame
/// line, an exit record among them, only ever produces stdout bytes. The end is the API's.
#[tokio::test]
async fn a_frame_printed_by_the_child_is_output_never_a_record() {
    let rig = rig().await;
    let id = "exec_forge";
    let forged = "b10x1 c {\"exit\":{\"code\":0}}\nb10x1 o aGk=\n";
    let script = format!("printf '{}'; exit 7", forged.replace('\n', "\\n"));
    rig.started(id, &input(&["/bin/sh", "-c", &script])).await;
    rig.run_executor(&names::exec_pod(DEPLOYMENT, id)).await;
    let ended = rig.driver.exec_observe(id).await.expect("observed");
    assert_eq!(ended.resource.exit.and_then(|exit| exit.code), Some(7));
    assert_eq!(ended.stdout, forged.as_bytes());
}

/// § 7.3: a log line that is not a frame, or a log longer than the run's budget, is a protocol
/// failure: no output is reported and reading it is `kubernetes.executor-protocol`, while the end
/// still comes from the API.
#[tokio::test]
async fn a_non_frame_line_or_an_overlong_log_is_a_protocol_failure() {
    let rig = rig().await;
    let start = input(&["/bin/true"]);
    let interloper = [
        applied_line(67_108_864, 500),
        "hello from a sidecar\n".to_owned(),
        exit_line(0),
    ]
    .concat();
    let overlong = [
        applied_line(67_108_864, 500),
        "x".repeat(400_000),
        exit_line(0),
    ]
    .concat();
    for (id, log) in [("exec_line", interloper), ("exec_long", overlong)] {
        rig.started(id, &start).await;
        rig.terminated(&names::exec_pod(DEPLOYMENT, id), 0, log.as_bytes())
            .await;
        let ended = rig.driver.exec_observe(id).await.expect("observed");
        assert_eq!(ended.resource.state, ExecState::Exited, "{id}");
        assert_eq!(ended.resource.exit.and_then(|exit| exit.code), Some(0));
        assert!(!ended.output_complete, "{id}");
        assert!(ended.stdout.is_empty(), "{id}");
        let refused = rig
            .output(id, OutputStream::Stdout)
            .expect_err("no output is served");
        assert_eq!(refused.code, EXECUTOR_PROTOCOL, "{id}: {}", refused.message);
    }
}

/// § 7.3 run step 1: bounds the executor read back that differ leave the exec `unknown`, counted,
/// with no exit fabricated from the 125 the executor exits with.
#[tokio::test]
async fn limits_not_applied_leave_the_exec_unknown_without_an_exit() {
    let rig = rig().await;
    let id = "exec_limits";
    rig.started(id, &input(&["/bin/true"])).await;
    let log = [
        applied_line(1, 1),
        frame(&Frame::Control(Control::Refused(Refusal::LimitsUnapplied))),
    ]
    .concat();
    rig.terminated(&names::exec_pod(DEPLOYMENT, id), 125, log.as_bytes())
        .await;
    let ended = rig.driver.exec_observe(id).await.expect("observed");
    assert_eq!(ended.resource.state, ExecState::Unknown);
    assert_eq!(ended.resource.exit, None);
    assert_eq!(rig.driver.limits_unapplied_total(), 1);
}

/// § 6.3: a start naming another snapshot, or one admitted before the namespace's policy set
/// moved, is `exec.capability-stale` and creates no Pod.
#[tokio::test]
async fn a_foreign_snapshot_or_a_moved_binding_is_stale_before_any_pod() {
    let rig = rig().await;
    let mut foreign = input(&["/bin/true"]);
    foreign.sandbox.capability_snapshot = "sha256:another".to_owned();
    let DispatchOutcome::NotDispatched(stale) = rig.start("exec_foreign", &foreign).await else {
        panic!("a foreign snapshot was dispatched");
    };
    assert_eq!(stale.code, CAPABILITY_STALE);

    rig.fake
        .seed(
            "networkpolicies",
            json!({"metadata": {"name": "allow-all"}, "spec": {"podSelector": {}, "policyTypes": ["Egress"], "egress": [{}]}}),
        )
        .expect("an added policy is stored");
    let DispatchOutcome::NotDispatched(moved) =
        rig.start("exec_moved", &input(&["/bin/true"])).await
    else {
        panic!("a start over a moved binding was dispatched");
    };
    assert_eq!(moved.code, CAPABILITY_STALE, "{}", moved.message);
    assert_eq!(rig.pod_creates(), 0, "no Pod create was sent");
}

/// O7 and D184: a 403 `Forbidden` whose message says the namespace's quota is exceeded is
/// `exec.capacity` (exhausted, retriable); any other 403 is `kubernetes.api-failed`.
#[tokio::test]
async fn a_quota_refusal_is_exec_capacity_and_any_other_403_is_api_failed() {
    let rig = rig().await;
    let quota = |message: &str| Fault::Answer {
        method: Method::POST,
        path: "/api/v1/namespaces/substrate/pods".to_owned(),
        status: 403,
        body: json!({"kind": "Status", "apiVersion": "v1", "status": "Failure", "reason": "Forbidden", "code": 403, "message": message}),
    };
    let name = names::exec_pod(DEPLOYMENT, "exec_quota");
    rig.fake.fault(quota(&format!(
        "pods \"{name}\" is forbidden: exceeded quota: substrate-lane, requested: pods=1, used: pods=4, limited: pods=4"
    )));
    let DispatchOutcome::NotDispatched(capacity) =
        rig.start("exec_quota", &input(&["/bin/true"])).await
    else {
        panic!("a quota refusal was not a refusal");
    };
    assert_eq!(capacity.code, "exec.capacity");
    assert_eq!(capacity.class, DriverErrorClass::Exhausted);
    assert_eq!(capacity.address.as_deref(), Some("exec"));
    assert!(capacity.retriable);

    rig.fake.fault(quota(
        "pods \"sbx-ex-x\" is forbidden: User \"driver\" cannot create resource \"pods\"",
    ));
    let DispatchOutcome::NotDispatched(other) =
        rig.start("exec_denied", &input(&["/bin/true"])).await
    else {
        panic!("a 403 was not a refusal");
    };
    assert_eq!(other.code, API_FAILED);
    assert_eq!(other.class, DriverErrorClass::Failed);

    // The quota message under another reason is not a quota refusal either.
    rig.fake.fault(Fault::Answer {
        method: Method::POST,
        path: "/api/v1/namespaces/substrate/pods".to_owned(),
        status: 403,
        body: json!({"kind": "Status", "apiVersion": "v1", "status": "Failure", "reason": "Invalid", "code": 403, "message": "pods \"sbx-ex-x\" is forbidden: exceeded quota: substrate-lane"}),
    });
    let DispatchOutcome::NotDispatched(reasoned) =
        rig.start("exec_reasoned", &input(&["/bin/true"])).await
    else {
        panic!("a 403 was not a refusal");
    };
    assert_eq!(reasoned.code, API_FAILED);
}

/// § 4: a name held by an object that is not ours is a retriable failure; the holder is never
/// modified, and no uid is bound to the row.
#[tokio::test]
async fn a_held_name_is_a_retriable_failure_and_its_holder_is_untouched() {
    let rig = rig().await;
    let name = names::exec_pod(DEPLOYMENT, "exec_held");
    let holder = rig
        .fake
        .seed("pods", json!({"metadata": {"name": name}, "spec": {}}))
        .expect("a foreign Pod holds the name");
    let DispatchOutcome::NotDispatched(held) = rig.start("exec_held", &input(&["/bin/true"])).await
    else {
        panic!("a held name was dispatched");
    };
    assert_eq!(held.class, DriverErrorClass::Failed);
    assert!(held.retriable);
    assert_eq!(rig.pod(&name), Some(holder), "the holder is untouched");
    assert_eq!(rig.ledger.row(&name).uid, None);
}

/// Adversary, `story:kubernetes-collisions-metric`: an exec start that meets a foreign Pod under
/// the exec Pod's name is exactly the object the series' help text describes ("met under a name
/// it would use and did not create, each left untouched"), and § 4 says such an object is counted.
/// The scrape must show it.
#[tokio::test]
async fn a_held_exec_pod_name_at_start_is_one_collision_on_the_port() {
    let rig = rig().await;
    assert_eq!(
        substrate_host::Driver::backend_collisions(&rig.driver),
        Some(0)
    );
    let name = names::exec_pod(DEPLOYMENT, "exec_held_counted");
    let holder = rig
        .fake
        .seed("pods", json!({"metadata": {"name": name}, "spec": {}}))
        .expect("a foreign Pod holds the name");
    let DispatchOutcome::NotDispatched(_) =
        rig.start("exec_held_counted", &input(&["/bin/true"])).await
    else {
        panic!("a held name was dispatched");
    };
    assert_eq!(rig.pod(&name), Some(holder), "the holder is untouched");
    assert_eq!(
        substrate_host::Driver::backend_collisions(&rig.driver),
        Some(1),
        "story:kubernetes-collisions-metric: a foreign Pod under the exec Pod's name at start is a \
         collision (design 34 § 4) and the port's count must move by one"
    );
}

/// § 4: a create whose answer was lost after the API stored the Pod is adopted by its operation
/// annotation, and the start is observed.
#[tokio::test]
async fn a_lost_create_answer_is_adopted_by_its_annotation() {
    let rig = rig().await;
    rig.fake.fault(Fault::DropAnswer {
        method: Method::POST,
        path: "/api/v1/namespaces/substrate/pods".to_owned(),
    });
    let observation = rig.started("exec_lost", &input(&["/bin/true"])).await;
    assert_eq!(observation.resource.state, ExecState::Running);
    let name = names::exec_pod(DEPLOYMENT, "exec_lost");
    let pod = rig.pod(&name).expect("the Pod was stored");
    assert_eq!(rig.ledger.row(&name).uid, Some(uid(&pod)));
}

/// § 5 signal: `term` deletes with grace 5 s and `kill` with 1 s; `int` is `exec.signal-unserved`.
/// The end is committed once shown: here the Pod was never bound to a node, so it stopped.
#[tokio::test]
async fn term_and_kill_delete_with_their_grace_and_int_is_unserved() {
    let rig = rig().await;
    for (id, signal, grace) in [
        ("exec_term", Signal::Term, 5),
        ("exec_kill", Signal::Kill, 1),
    ] {
        rig.started(id, &input(&["/bin/sleep", "60"])).await;
        rig.driver
            .exec_signal(
                id,
                &ExecSignalInput {
                    signal,
                    grace_ms: 0,
                },
            )
            .await
            .expect("signalled");
        let name = names::exec_pod(DEPLOYMENT, id);
        assert_eq!(rig.deleted_grace(&name).await, Some(grace), "{id}");
        let ended = rig.driver.exec_observe(id).await.expect("observed");
        assert_eq!(ended.resource.state, ExecState::Cancelled, "{id}");
        assert_eq!(ended.resource.exit, None, "{id}: no exit is fabricated");
    }
    rig.started("exec_int", &input(&["/bin/sleep", "60"])).await;
    let refused = rig
        .driver
        .exec_signal(
            "exec_int",
            &ExecSignalInput {
                signal: Signal::Int,
                grace_ms: 0,
            },
        )
        .await
        .expect_err("int is not served");
    assert_eq!(refused.code, substrate_wire::EXEC_SIGNAL_UNSERVED);
    assert_eq!(refused.class, DriverErrorClass::Unserved);
    assert_eq!(refused.address.as_deref(), Some("signal"));
    assert!(rig.pod(&names::exec_pod(DEPLOYMENT, "exec_int")).is_some());
}

/// § 4: a signal deletes only under the bound uid, so a same-named replacement, even one that
/// carries our labels and annotation, is never deleted.
#[tokio::test]
async fn a_signal_never_deletes_a_same_named_replacement() {
    let rig = rig().await;
    let id = "exec_swap";
    rig.started(id, &input(&["/bin/sleep", "60"])).await;
    let name = names::exec_pod(DEPLOYMENT, id);
    let mut replacement = rig.pod(&name).expect("present");
    rig.admin
        .delete(&format!("{}/{name}", rig.admin.pods()), 0)
        .await
        .expect("an operator deletes it");
    for member in ["uid", "resourceVersion", "creationTimestamp"] {
        replacement["metadata"]
            .as_object_mut()
            .expect("metadata")
            .remove(member);
    }
    let replaced = rig.fake.seed("pods", replacement).expect("replaced");
    rig.driver
        .exec_signal(
            id,
            &ExecSignalInput {
                signal: Signal::Kill,
                grace_ms: 0,
            },
        )
        .await
        .expect("the signal is answered");
    assert_eq!(
        rig.pod(&name),
        Some(replaced),
        "the replacement is untouched"
    );
}

/// Design 28's gone-Pod rule: a Pod bound to a node and force-deleted while running shows no
/// terminated container, so the exec is `unknown` with no exit.
#[tokio::test]
async fn a_force_deleted_running_pod_leaves_the_exec_unknown() {
    let rig = rig().await;
    let id = "exec_forced";
    rig.started(id, &input(&["/bin/sleep", "60"])).await;
    let name = names::exec_pod(DEPLOYMENT, id);
    rig.running(&name).await;
    let running = rig.driver.exec_observe(id).await.expect("observed");
    assert_eq!(running.resource.state, ExecState::Running);
    rig.admin
        .delete(&format!("{}/{name}", rig.admin.pods()), 0)
        .await
        .expect("force-deleted");
    let gone = rig.driver.exec_observe(id).await.expect("observed");
    assert_eq!(gone.resource.state, ExecState::Unknown);
    assert_eq!(gone.resource.exit, None);
}

/// § 5.2: a watch round ends an exec from its events; after the history is compacted, the next
/// round's 410 relists and re-reads every non-terminal exec by name, which ends the second.
#[tokio::test]
async fn a_watch_round_ends_execs_and_a_410_relists_and_rereads_by_name() {
    let rig = rig().await;
    let start = input(&["/bin/true"]);
    rig.started("exec_w1", &start).await;
    rig.started("exec_w2", &start).await;
    let log = [applied_line(67_108_864, 500), exit_line(0)].concat();
    let round = Duration::from_secs(1);
    rig.driver
        .exec_watch_round(round)
        .await
        .expect("the first round lists");

    rig.terminated(&names::exec_pod(DEPLOYMENT, "exec_w1"), 0, log.as_bytes())
        .await;
    rig.driver
        .exec_watch_round(round)
        .await
        .expect("a watch round");
    let states: Vec<ExecState> = rig
        .driver
        .exec_completed()
        .iter()
        .map(|observation| observation.resource.state)
        .collect();
    assert_eq!(
        states,
        vec![ExecState::Exited],
        "the event ended the first exec"
    );

    rig.terminated(&names::exec_pod(DEPLOYMENT, "exec_w2"), 0, log.as_bytes())
        .await;
    rig.fake.compact();
    let lists_before = list_requests(&rig);
    rig.driver
        .exec_watch_round(round)
        .await
        .expect("a 410 relists");
    assert!(list_requests(&rig) > lists_before, "the 410 relisted");
    assert_eq!(rig.driver.exec_completed().len(), 2, "re-read by name");
}

fn list_requests(rig: &Rig) -> usize {
    rig.fake
        .requests()
        .iter()
        .filter(|request| {
            request.starts_with("GET /api/v1/namespaces/substrate/pods?")
                && request.contains("labelSelector")
                && !request.contains("watch=1")
        })
        .count()
}

/// § 5 garbage: a Pod whose deletion failed when its end was read is deleted by the next round,
/// and its row is settled once it reads absent; a running exec's Pod and row are left alone.
#[tokio::test]
async fn a_garbage_round_settles_the_rows_of_ended_execs_once_their_pods_are_absent() {
    let rig = rig().await;
    rig.started("exec_g1", &input(&["/bin/true"])).await;
    rig.started("exec_g2", &input(&["/bin/sleep", "60"])).await;
    let ended = names::exec_pod(DEPLOYMENT, "exec_g1");
    let running = names::exec_pod(DEPLOYMENT, "exec_g2");
    let log = [applied_line(67_108_864, 500), exit_line(0)].concat();
    rig.terminated(&ended, 0, log.as_bytes()).await;
    rig.fake.fault(Fault::Answer {
        method: Method::DELETE,
        path: format!("/api/v1/namespaces/substrate/pods/{ended}"),
        status: 500,
        body: json!({"kind": "Status", "status": "Failure", "code": 500, "message": "etcdserver: request timed out"}),
    });
    let observed = rig.driver.exec_observe("exec_g1").await.expect("observed");
    assert_eq!(observed.resource.state, ExecState::Exited);
    assert!(
        rig.pod(&ended).is_some(),
        "the failed deletion left the Pod"
    );

    rig.driver.exec_garbage_round().await.expect("a round");
    assert!(rig.pod(&ended).is_none(), "the round deleted it");
    assert!(
        rig.ledger.row(&ended).settled_at.is_some(),
        "and settled its row"
    );
    assert!(rig.pod(&running).is_some());
    assert!(rig.ledger.row(&running).settled_at.is_none());
}

/// § 8: every start member this driver does not serve is refused by name before any request,
/// as are bounds a Pod cannot hold and an environment outside the host rule.
#[tokio::test]
async fn members_this_driver_does_not_serve_are_refused_before_any_request() {
    type Change = fn(&mut ExecStartInput);
    let rig = rig().await;
    let base = input(&["/bin/true"]);
    let cases: Vec<(&str, Change)> = vec![
        ("exec.egress-apertures-unserved", |i| {
            i.sandbox.network = NetworkMode::Aperture;
            i.sandbox.aperture = Some("registry".to_owned());
        }),
        ("exec.egress-apertures-unserved", |i| {
            i.sandbox.apertures = vec!["a".to_owned(), "b".to_owned()];
        }),
        ("exec.secret-slots-unserved", |i| {
            i.secret_slots = vec![SecretSlotRequest {
                slot: "key".to_owned(),
                fd: 3,
            }];
        }),
        (substrate_wire::READ_ONLY_FILES_UNSERVED, |i| {
            i.read_only_files = vec![ReadOnlyFile {
                host_path: "/etc/hosts".to_owned(),
                mount: "/etc/hosts".to_owned(),
            }];
        }),
        (substrate_wire::EXEC_WRITABLE_ROOTS_HOST_UNSERVED, |i| {
            i.writable_roots = vec![WritableRoot::Host(WritableHostRoot {
                host: "cache".to_owned(),
                mount: "/cache".to_owned(),
            })];
        }),
        (substrate_wire::EXEC_WRITABLE_ROOTS_GIT_UNSERVED, |i| {
            i.writable_roots = vec![WritableRoot::Git(WritableGitRoot {
                workspace: "ws_0002".to_owned(),
                mount: "/src".to_owned(),
            })];
        }),
        (substrate_wire::EXEC_WORKDIR_UNSERVED, |i| {
            i.workdir = Some("/workspace/sub".to_owned());
        }),
        ("exec.sandbox-unavailable", |i| {
            i.read_only_roots = vec![ReadOnlyRoot {
                host_path: "/opt/tools".to_owned(),
                mount: "/opt/tools".to_owned(),
            }];
        }),
        (substrate_wire::EXEC_METRICS_UNSERVED, |i| {
            i.measurements = BTreeSet::from([ExecMeasurement::ResourceUsage]);
        }),
        (substrate_wire::EXEC_SCRATCH_QUOTA_UNSERVED, |i| {
            i.scratch = Some(StorageLimit {
                max_bytes: 1_048_576,
                max_inodes: 64,
            });
        }),
        (substrate_wire::EXEC_WORKSPACE_SCOPED_WRITE_UNSERVED, |i| {
            i.workspace_access = WorkspaceAccess::Scoped {
                writable_subtrees: vec!["out".to_owned()],
            };
        }),
        (substrate_wire::EXEC_INLINE_CAPSULE_UNSERVED, |i| {
            i.capsule = Some(ExecutionCapsuleInput {
                manifest_sha256: "0".repeat(64),
                entrypoint: "main".to_owned(),
                files: Vec::new(),
            });
        }),
        ("exec.limit-unserved", |i| i.limits.processes = 512),
        ("exec.limit-unserved", |i| i.limits.output_bytes = 2_000_000),
        ("exec.limit-unserved", |i| {
            i.limits.cpu_millis = 1;
        }),
        ("exec.environment-refused", |i| {
            i.env.set.insert("API_TOKEN".to_owned(), "x".to_owned());
        }),
    ];
    for (index, (code, change)) in cases.into_iter().enumerate() {
        let mut changed = base.clone();
        change(&mut changed);
        let id = format!("exec_unserved_{index}");
        let DispatchOutcome::NotDispatched(refused) = rig.start(&id, &changed).await else {
            panic!("{code}: dispatched");
        };
        assert_eq!(refused.code, code, "case {index}: {}", refused.message);
    }
    assert_eq!(rig.pod_creates(), 0, "no Pod create was sent");
}

/// § 8 for the executable lists of design 37: this driver proves neither
/// `confinement.exec-subpaths` nor `confinement.exec-denied-paths` and enforces neither list,
/// so a start that names one is refused by name before any request (`AGENTS.md` invariant 3),
/// `confinement.fact-unserved` at the member, as the daemon answers it (row 4 of design 37
/// § 6). It is never started without its list.
#[tokio::test]
async fn a_start_naming_an_executable_list_is_refused_before_any_request() {
    let rig = rig().await;
    let mut allow = input(&["/bin/true"]);
    allow.sandbox.exec_subpaths = Some(vec!["/usr/bin".to_owned()]);
    let mut both = allow.clone();
    both.sandbox.exec_denied_paths = vec!["/usr/bin/env".to_owned()];
    for (index, (start, address)) in [
        (allow, substrate_wire::EXEC_SUBPATHS_ADDRESS),
        (both, substrate_wire::EXEC_SUBPATHS_ADDRESS),
    ]
    .into_iter()
    .enumerate()
    {
        let id = format!("exec_listed_{index}");
        let DispatchOutcome::NotDispatched(refused) = rig.start(&id, &start).await else {
            panic!("case {index}: a start naming an executable list was dispatched");
        };
        assert_eq!(
            (refused.code, refused.address.as_deref()),
            (substrate_wire::CONFINEMENT_FACT_UNSERVED, Some(address)),
            "case {index}: {}",
            refused.message
        );
    }
    assert_eq!(rig.pod_creates(), 0, "no Pod create was sent");
}

/// A start with `wait` answers once the run has ended, read from the API and the log.
#[tokio::test]
async fn a_waiting_start_answers_the_end() {
    let rig = rig().await;
    let id = "exec_wait";
    let mut start = input(&["/bin/true"]);
    start.wait = true;
    let name = names::exec_pod(DEPLOYMENT, id);
    let log = [applied_line(67_108_864, 500), exit_line(0)].concat();
    let kubelet = async {
        let deadline = Instant::now() + Duration::from_secs(10);
        while rig.pod(&name).is_none() {
            if Instant::now() > deadline {
                return;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        rig.terminated(&name, 0, log.as_bytes()).await;
    };
    let (outcome, ()) = tokio::time::timeout(Duration::from_secs(20), async {
        tokio::join!(Box::pin(rig.start(id, &start)), kubelet)
    })
    .await
    .expect("the waiting start answers within its bound");
    let DispatchOutcome::Observed(ended) = outcome else {
        panic!("the waiting start was not observed");
    };
    assert_eq!(ended.resource.state, ExecState::Exited);
}

/// Security review, design 34 U9 (§ 4 uid rule, § 7.3 *Reading output*): `pods/log` addresses a
/// Pod by name only. Once our Pod ended, was deleted and a same-named Pod took the name, the end
/// is taken from our uid-proven terminated object, but the log read by name is the replacement's.
/// The exec's output must never be bytes the replacement wrote: a log read is evidence about our
/// run only while the name is shown to hold our uid.
#[tokio::test]
async fn output_is_never_read_from_a_same_named_replacement() {
    let rig = rig().await;
    let id = "exec_relog";
    rig.started(id, &input(&["/bin/true"])).await;
    let name = names::exec_pod(DEPLOYMENT, id);
    rig.running(&name).await;
    let running = rig.driver.exec_observe(id).await.expect("observed");
    assert_eq!(running.resource.state, ExecState::Running);

    let ours = [applied_line(67_108_864, 500), exit_line(0)].concat();
    rig.terminated(&name, 0, ours.as_bytes()).await;
    let mut replacement = rig.pod(&name).expect("present");
    rig.admin
        .delete(&format!("{}/{name}", rig.admin.pods()), 0)
        .await
        .expect("an operator deletes the ended Pod");
    for member in ["uid", "resourceVersion", "creationTimestamp"] {
        replacement["metadata"]
            .as_object_mut()
            .expect("metadata")
            .remove(member);
    }
    replacement["status"] = json!({});
    rig.fake.seed("pods", replacement).expect("replaced");
    let forged = [
        applied_line(67_108_864, 500),
        frame(&Frame::Output {
            stream: substrate_executor::frame::Stream::Stdout,
            bytes: b"written by the replacement".to_vec(),
        }),
        exit_line(0),
    ]
    .concat();
    rig.fake.set_log(&name, forged.as_bytes());

    let ended = rig.driver.exec_observe(id).await.expect("observed");
    assert_eq!(
        ended.resource.exit.as_ref().and_then(|exit| exit.code),
        Some(0),
        "the end is our uid-proven one"
    );
    assert!(
        ended.stdout.is_empty(),
        "the exec reported the replacement's log as its stdout: {:?}",
        String::from_utf8_lossy(&ended.stdout)
    );
}

/// The ended Pod `name` is deleted and a same-named Pod with no status takes the name, with
/// `log` as its log.
async fn replace(rig: &Rig, name: &str, log: &[u8]) {
    let mut replacement = rig.pod(name).expect("present");
    rig.admin
        .delete(&format!("{}/{name}", rig.admin.pods()), 0)
        .await
        .expect("an operator deletes the ended Pod");
    for member in ["uid", "resourceVersion", "creationTimestamp"] {
        replacement["metadata"]
            .as_object_mut()
            .expect("metadata")
            .remove(member);
    }
    replacement["status"] = json!({});
    rig.fake.seed("pods", replacement).expect("replaced");
    rig.fake.set_log(name, log);
}

/// Security review, design 34 U9, the second half of the uid rule on `pods/log`: a GET before
/// the read shows the bound uid, the name is replaced while the log is read, and the GET after
/// shows another uid. The bytes read are not proven ours, so no output is reported as the exec's;
/// the exit stays the one our uid-proven object shows.
#[tokio::test]
async fn a_log_read_while_the_name_is_replaced_is_not_the_execs_output() {
    let rig = rig().await;
    let id = "exec_midlog";
    rig.started(id, &input(&["/bin/true"])).await;
    let name = names::exec_pod(DEPLOYMENT, id);
    rig.running(&name).await;
    let ours = [applied_line(67_108_864, 500), exit_line(0)].concat();
    rig.terminated(&name, 0, ours.as_bytes()).await;
    rig.fake.fault(Fault::Delay {
        method: Method::GET,
        path: format!("{}/{name}/log", rig.admin.pods()),
        by: Duration::from_millis(400),
    });
    let forged = [
        applied_line(67_108_864, 500),
        frame(&Frame::Output {
            stream: substrate_executor::frame::Stream::Stdout,
            bytes: b"written by the replacement".to_vec(),
        }),
        exit_line(0),
    ]
    .concat();

    let (ended, ()) = tokio::join!(rig.driver.exec_observe(id), async {
        tokio::time::sleep(Duration::from_millis(100)).await;
        replace(&rig, &name, forged.as_bytes()).await;
    });
    let ended = ended.expect("observed");
    assert_eq!(
        ended.resource.exit.as_ref().and_then(|exit| exit.code),
        Some(0),
        "the end is our uid-proven one"
    );
    assert!(
        ended.stdout.is_empty(),
        "the exec reported a log read across a replacement as its stdout: {:?}",
        String::from_utf8_lossy(&ended.stdout)
    );
    assert!(
        !ended.output_complete,
        "an output not proven ours is not whole"
    );
}

/// Two observations of one ended exec race: the first reads the Pod shown ended and waits on its
/// log, the second ends the exec meanwhile and deletes its Pod. Returns the first's answer and
/// the second's end; `acknowledge` has the daemon acknowledge that end before the first resumes,
/// so the driver forgets the exec.
async fn race_two_ends(
    rig: &Rig,
    id: &str,
    acknowledge: bool,
) -> (Result<ExecObservation, DriverError>, ExecObservation) {
    rig.started(id, &input(&["/bin/true"])).await;
    let name = names::exec_pod(DEPLOYMENT, id);
    rig.running(&name).await;
    let log = [
        applied_line(67_108_864, 500),
        frame(&Frame::Output {
            stream: substrate_executor::frame::Stream::Stdout,
            bytes: b"the first end".to_vec(),
        }),
        exit_line(0),
    ]
    .concat();
    rig.terminated(&name, 0, log.as_bytes()).await;
    rig.fake.fault(Fault::Delay {
        method: Method::GET,
        path: format!("{}/{name}/log", rig.admin.pods()),
        by: Duration::from_millis(400),
    });
    tokio::join!(rig.driver.exec_observe(id), async {
        tokio::time::sleep(Duration::from_millis(100)).await;
        let first = rig.driver.exec_observe(id).await.expect("the first end");
        assert_eq!(first.resource.state, ExecState::Exited);
        assert_eq!(first.stdout, b"the first end");
        if acknowledge {
            rig.driver.exec_acknowledge(&first);
        }
        first
    })
}

/// D339 U3: an end decided after a GET await, when a concurrent observation ended the exec and
/// the daemon acknowledged it meanwhile, finds the exec forgotten. It is answered, never a panic,
/// and the forgotten exec is not tracked again.
#[tokio::test]
async fn an_end_decided_after_a_concurrent_acknowledged_end_does_not_panic() {
    let rig = rig().await;
    let id = "exec_late_acknowledged";
    let (late, _first) = Box::pin(race_two_ends(&rig, id, true)).await;
    let late = late.expect("the late observation is answered");
    assert_ne!(late.resource.state, ExecState::Running, "{late:?}");
    assert!(
        rig.driver.exec_completed().is_empty(),
        "a late end tracks the acknowledged exec again"
    );
    let forgotten = rig
        .driver
        .exec_observe(id)
        .await
        .expect_err("the acknowledged exec stays forgotten");
    assert_eq!(forgotten.class, DriverErrorClass::NotFound);
}

/// D339 U3: an end decided after a GET await, when a concurrent observation ended the exec and
/// the daemon has not yet acknowledged it, returns the recorded end and never overwrites it.
#[tokio::test]
async fn an_end_decided_after_a_concurrent_end_returns_the_recorded_end() {
    let rig = rig().await;
    let id = "exec_late_recorded";
    let (late, first) = Box::pin(race_two_ends(&rig, id, false)).await;
    let late = late.expect("the late observation is answered");
    assert_eq!(late, first, "the late observation is the recorded end");
    assert_eq!(
        rig.driver.exec_completed(),
        vec![first],
        "the recorded end is not overwritten"
    );
    assert_eq!(
        rig.output(id, OutputStream::Stdout)
            .expect("the recorded output is still served"),
        b"the first end"
    );
}

/// Design 34 § 7.3: the exit alone cannot tell a run from a refusal, because the executor exits
/// 125 when the limits read back differ and writes the refusal only to the log. A Pod deleted
/// before its log was read leaves the exec `unknown` with no exit, for the limits-unapplied 125
/// shape and for an ordinary 0 alike, and its output is never served as whole.
#[tokio::test]
async fn a_gone_log_leaves_the_exec_unknown_without_an_exit() {
    let rig = rig().await;
    let refused = [
        applied_line(1, 1),
        frame(&Frame::Control(Control::Refused(Refusal::LimitsUnapplied))),
    ]
    .concat();
    let exited = [applied_line(67_108_864, 500), exit_line(0)].concat();
    for (id, code, log) in [
        ("exec_gone125", 125, refused.as_bytes()),
        ("exec_gone0", 0, exited.as_bytes()),
    ] {
        rig.started(id, &input(&["/bin/true"])).await;
        let name = names::exec_pod(DEPLOYMENT, id);
        rig.running(&name).await;
        let running = rig.driver.exec_observe(id).await.expect("observed");
        assert_eq!(running.resource.state, ExecState::Running);
        rig.terminated(&name, code, log).await;
        rig.admin
            .delete(&format!("{}/{name}", rig.admin.pods()), 0)
            .await
            .expect("an operator deletes the ended Pod");

        let ended = rig.driver.exec_observe(id).await.expect("observed");
        assert_eq!(ended.resource.state, ExecState::Unknown, "{id}");
        assert_eq!(ended.resource.exit, None, "{id}: no exit without its log");
        assert!(!ended.output_complete, "{id}");
    }
    assert_eq!(
        rig.driver.limits_unapplied_total(),
        0,
        "a refusal never read is not counted"
    );
}

/// Design 28 and design 34 § 9: the wall bound is `activeDeadlineSeconds`, and a Pod not ended 60 s
/// after it is deleted under its uid and ends as a `Kill`. A Pod the kubelet never started
/// (unschedulable, image not pulled) shows no terminated container, so only the driver's own
/// deletion ends it: past the bound plus 60 s the exec is `Cancelled` and its Pod is gone.
#[tokio::test]
async fn a_pod_never_started_is_deleted_sixty_seconds_past_its_wall_bound() {
    let rig = rig().await;
    let id = "exec_wall";
    rig.started(id, &input(&["/bin/sleep", "60"])).await;
    let name = names::exec_pod(DEPLOYMENT, id);
    rig.clock.set(Duration::from_secs(10 + 60 + 1));
    let ended = rig.driver.exec_observe(id).await.expect("observed");
    assert_eq!(
        ended.resource.state,
        ExecState::Cancelled,
        "the wall bound and its 60 s deletion ended the exec"
    );
    assert!(
        rig.pod(&name).is_none(),
        "the Pod is deleted under its uid past the wall bound"
    );
}

/// § 4: the wall-bound deletion is a deletion under the bound uid, so a same-named replacement,
/// even one that carries our labels and annotation, is never deleted past the bound.
#[tokio::test]
async fn a_replacement_past_the_wall_bound_is_never_deleted() {
    let rig = rig().await;
    let id = "exec_wall_swap";
    rig.started(id, &input(&["/bin/sleep", "60"])).await;
    let name = names::exec_pod(DEPLOYMENT, id);
    let mut replacement = rig.pod(&name).expect("present");
    rig.admin
        .delete(&format!("{}/{name}", rig.admin.pods()), 0)
        .await
        .expect("an operator deletes it");
    for member in ["uid", "resourceVersion", "creationTimestamp"] {
        replacement["metadata"]
            .as_object_mut()
            .expect("metadata")
            .remove(member);
    }
    let replaced = rig.fake.seed("pods", replacement).expect("replaced");
    rig.clock.set(Duration::from_secs(10 + 60 + 1));
    let _ = rig.driver.exec_observe(id).await;
    assert_eq!(
        rig.pod(&name),
        Some(replaced),
        "the replacement is untouched past the wall bound"
    );
}

/// The next `count` deletions of the Pod `name` are accepted and do nothing: a kubelet that does
/// not confirm them, so the Pod keeps its uid and its running container.
fn ignore_deletes(rig: &Rig, name: &str, count: usize) {
    let mut accepted = rig.pod(name).expect("the Pod is present");
    accepted["metadata"]["deletionTimestamp"] = json!(Utc::now().to_rfc3339());
    for _ in 0..count {
        rig.fake.fault(Fault::Answer {
            method: Method::DELETE,
            path: format!("/api/v1/namespaces/substrate/pods/{name}"),
            status: 200,
            body: accepted.clone(),
        });
    }
}

fn deletes(rig: &Rig, name: &str) -> usize {
    let target = format!("DELETE /api/v1/namespaces/substrate/pods/{name}");
    rig.fake
        .requests()
        .iter()
        .filter(|request| **request == target)
        .count()
}

fn kill() -> ExecSignalInput {
    ExecSignalInput {
        signal: Signal::Kill,
        grace_ms: 0,
    }
}

/// Design 28: a kubelet that has not confirmed a deletion within 60 s leaves the run `Unknown`,
/// because its container may still run. The bound is the driver's own wall clock from the
/// accepted delete, and the garbage round observes it with no timer of its own; once the exec is
/// `Unknown` the same round keeps deleting the Pod under its uid.
#[tokio::test]
async fn a_kill_the_kubelet_does_not_confirm_within_sixty_seconds_ends_unknown() {
    let rig = rig().await;
    let id = "exec_unconfirmed";
    rig.started(id, &input(&["/bin/sleep", "600"])).await;
    let name = names::exec_pod(DEPLOYMENT, id);
    rig.running(&name).await;
    ignore_deletes(&rig, &name, 5);
    rig.driver
        .exec_signal(id, &kill())
        .await
        .expect("signalled");

    rig.clock.set(Duration::from_secs(59));
    rig.driver.exec_garbage_round().await.expect("a round");
    let waiting = rig.driver.exec_observe(id).await.expect("observed");
    assert_eq!(
        waiting.resource.state,
        ExecState::Running,
        "story:unconfirmed-pod-deletion-ends-unknown: 59 s after the accepted delete it is not yet \
         unconfirmed"
    );

    rig.clock.set(Duration::from_mins(1));
    rig.driver.exec_garbage_round().await.expect("a round");
    let ended = rig.driver.exec_observe(id).await.expect("observed");
    assert_eq!(
        ended.resource.state,
        ExecState::Unknown,
        "story:unconfirmed-pod-deletion-ends-unknown: a deletion unconfirmed 60 s after it was \
         accepted leaves the run unknown, never cancelled"
    );
    assert_eq!(ended.resource.exit, None, "no exit is fabricated");
    assert!(!ended.output_complete, "what the run wrote is not known");
    assert!(rig.pod(&name).is_some(), "the Pod still holds its uid");

    let before = deletes(&rig, &name);
    rig.driver.exec_garbage_round().await.expect("a round");
    assert!(
        deletes(&rig, &name) > before,
        "story:unconfirmed-pod-deletion-ends-unknown: the garbage round deletes the Pod again"
    );
    assert!(
        rig.ledger.row(&name).settled_at.is_none(),
        "its row stays open while the Pod is present"
    );
}

/// The wall-bound deletion is the same deletion as `kill` and shares its bound: a Pod still
/// holding its uid 60 s after the driver's own deletion was accepted leaves the exec `Unknown`.
#[tokio::test]
async fn a_wall_bound_deletion_unconfirmed_within_sixty_seconds_ends_unknown() {
    let rig = rig().await;
    let id = "exec_wall_unconfirmed";
    rig.started(id, &input(&["/bin/sleep", "600"])).await;
    let name = names::exec_pod(DEPLOYMENT, id);
    rig.running(&name).await;
    ignore_deletes(&rig, &name, 1);
    let deleted_at = 10 + 60 + 1;
    rig.clock.set(Duration::from_secs(deleted_at));
    let deleting = rig.driver.exec_observe(id).await.expect("observed");
    assert_eq!(deleting.resource.state, ExecState::Running);
    assert_eq!(deletes(&rig, &name), 1, "deleted past the wall bound");

    rig.clock.set(Duration::from_secs(deleted_at + 59));
    let waiting = rig.driver.exec_observe(id).await.expect("observed");
    assert_eq!(waiting.resource.state, ExecState::Running);

    rig.clock.set(Duration::from_secs(deleted_at + 60));
    let ended = rig.driver.exec_observe(id).await.expect("observed");
    assert_eq!(
        ended.resource.state,
        ExecState::Unknown,
        "story:unconfirmed-pod-deletion-ends-unknown: the wall-bound deletion unconfirmed for 60 s \
         leaves the run unknown"
    );
    assert_eq!(ended.resource.exit, None, "no exit is fabricated");
}

/// A Pod gone after the accepted delete, or a name now holding another uid, ends as before the
/// 60 s bound existed, however late it is observed: the bound only reads a Pod that still holds
/// the bound uid.
#[tokio::test]
async fn a_pod_gone_or_replaced_after_its_delete_ends_as_before() {
    let rig = rig().await;
    let gone = "exec_gone";
    let swapped = "exec_swapped";
    rig.started(gone, &input(&["/bin/sleep", "600"])).await;
    rig.started(swapped, &input(&["/bin/sleep", "600"])).await;
    let gone_pod = names::exec_pod(DEPLOYMENT, gone);
    let swapped_pod = names::exec_pod(DEPLOYMENT, swapped);
    for (id, name) in [(gone, &gone_pod), (swapped, &swapped_pod)] {
        ignore_deletes(&rig, name, 1);
        rig.driver
            .exec_signal(id, &kill())
            .await
            .expect("signalled");
    }
    rig.clock.set(Duration::from_secs(30));
    rig.admin
        .delete(&format!("{}/{gone_pod}", rig.admin.pods()), 1)
        .await
        .expect("the deletion completes");
    let mut replacement = rig.pod(&swapped_pod).expect("present");
    rig.admin
        .delete(&format!("{}/{swapped_pod}", rig.admin.pods()), 1)
        .await
        .expect("the deletion completes");
    for member in ["uid", "resourceVersion", "creationTimestamp"] {
        replacement["metadata"]
            .as_object_mut()
            .expect("metadata")
            .remove(member);
    }
    let replaced = rig.fake.seed("pods", replacement).expect("replaced");

    rig.clock.set(Duration::from_secs(61));
    for id in [gone, swapped] {
        let ended = rig.driver.exec_observe(id).await.expect("observed");
        assert_eq!(
            ended.resource.state,
            ExecState::Cancelled,
            "{id}: a Pod shown stopped ends as the signal"
        );
    }
    assert_eq!(
        rig.pod(&swapped_pod),
        Some(replaced),
        "the replacement is untouched"
    );
}

/// Design 34 § 7.3: an exec Pod is owned by the workspace PVC by uid and mounts it by name. A PVC
/// deleted and created again under the same name has another uid, so a start over the workspace's
/// bound rows is refused before any Pod create.
#[tokio::test]
async fn a_replaced_workspace_pvc_refuses_the_start_before_any_pod() {
    let rig = rig().await;
    rig.admin
        .delete(&format!("{}/{}", rig.admin.claims(), rig.pvc), 0)
        .await
        .expect("the PVC is deleted");
    let replacement = rig
        .fake
        .seed(
            "persistentvolumeclaims",
            json!({"metadata": {"name": rig.pvc}, "spec": {}}),
        )
        .expect("the PVC is stored again");
    assert_ne!(
        uid(&replacement),
        rig.pvc_uid,
        "the replacement has another uid"
    );
    let outcome = rig.start("exec_pvc", &input(&["/bin/true"])).await;
    assert_eq!(
        rig.pod_creates(),
        0,
        "a Pod was created over a replaced PVC"
    );
    let DispatchOutcome::NotDispatched(_) = outcome else {
        panic!("the start over a replaced PVC was dispatched");
    };
}

/// Adversary, story:unconfirmed-pod-deletion-ends-unknown: the garbage round itself reads the
/// 60 s bound. `exec_completed` makes no API call, so only the round can have ended the exec; the
/// unit's own case calls `exec_observe` after the round and would stay green with the round's
/// observation removed.
#[tokio::test]
async fn adversary_the_garbage_round_itself_ends_an_unconfirmed_deletion_unknown() {
    let rig = rig().await;
    let id = "exec_round_reads";
    rig.started(id, &input(&["/bin/sleep", "600"])).await;
    let name = names::exec_pod(DEPLOYMENT, id);
    rig.running(&name).await;
    ignore_deletes(&rig, &name, 3);
    rig.driver
        .exec_signal(id, &kill())
        .await
        .expect("signalled");
    rig.clock.set(Duration::from_mins(1));
    rig.driver.exec_garbage_round().await.expect("a round");
    let completed = rig.driver.exec_completed();
    assert_eq!(
        completed
            .iter()
            .map(|observation| (observation.resource.id.as_str(), observation.resource.state))
            .collect::<Vec<_>>(),
        vec![(id, ExecState::Unknown)],
        "story:unconfirmed-pod-deletion-ends-unknown: the round alone ends the exec unknown"
    );
}

/// Adversary, story:unconfirmed-pod-deletion-ends-unknown: once `Unknown`, a kubelet that confirms
/// late does not turn the end into another one, through an observe or a garbage round.
#[tokio::test]
async fn adversary_a_late_confirmation_never_overwrites_unknown() {
    let rig = rig().await;
    let id = "exec_stays_unknown";
    rig.started(id, &input(&["/bin/sleep", "600"])).await;
    let name = names::exec_pod(DEPLOYMENT, id);
    rig.running(&name).await;
    ignore_deletes(&rig, &name, 1);
    rig.driver
        .exec_signal(id, &kill())
        .await
        .expect("signalled");
    rig.clock.set(Duration::from_secs(61));
    let unknown = rig.driver.exec_observe(id).await.expect("observed");
    assert_eq!(unknown.resource.state, ExecState::Unknown);
    let log = [applied_line(67_108_864, 500), exit_line(0)].concat();
    rig.terminated(&name, 0, log.as_bytes()).await;
    rig.clock.set(Duration::from_secs(70));
    let again = rig.driver.exec_observe(id).await.expect("observed");
    rig.driver.exec_garbage_round().await.expect("a round");
    assert_eq!(
        (again.resource.state, again.resource.exit),
        (ExecState::Unknown, None),
        "story:unconfirmed-pod-deletion-ends-unknown: an Unknown end is final"
    );
    assert_eq!(
        rig.driver
            .exec_completed()
            .iter()
            .map(|observation| observation.resource.state)
            .collect::<Vec<_>>(),
        vec![ExecState::Unknown],
        "story:unconfirmed-pod-deletion-ends-unknown: the round keeps it Unknown"
    );
}

/// Adversary, story:unconfirmed-pod-deletion-ends-unknown, acceptance "a delete accepted for a Pod
/// whose uid is still present 60 s later ends the exec Unknown" and design 28 "a kubelet that has
/// not confirmed it within 60 seconds leaves the run Unknown". Two execs share one history: the
/// kill is accepted at 0 s, the Pod still holds its uid at 61 s, and the kubelet shows the
/// container terminated only at 65 s. The first is observed at 61 s, the second first at 70 s.
/// The end is a fact of that history, so both must end alike; the driver reads the bound only
/// when somebody observes, and no daemon task runs the garbage round (design 34 § 15).
#[tokio::test]
async fn adversary_the_end_of_a_late_confirmed_deletion_does_not_depend_on_when_it_is_observed() {
    let rig = rig().await;
    let early = "exec_seen_early";
    let late = "exec_seen_late";
    let mut pods = Vec::new();
    for id in [early, late] {
        rig.started(id, &input(&["/bin/sleep", "600"])).await;
        let name = names::exec_pod(DEPLOYMENT, id);
        rig.running(&name).await;
        ignore_deletes(&rig, &name, 1);
        rig.driver
            .exec_signal(id, &kill())
            .await
            .expect("signalled");
        pods.push(name);
    }
    rig.clock.set(Duration::from_secs(61));
    let seen_early = rig.driver.exec_observe(early).await.expect("observed");
    assert_eq!(seen_early.resource.state, ExecState::Unknown);

    rig.clock.set(Duration::from_secs(65));
    let log = [applied_line(67_108_864, 500), exit_line(0)].concat();
    for name in &pods {
        rig.terminated(name, 0, log.as_bytes()).await;
    }
    rig.clock.set(Duration::from_secs(70));
    let seen_late = rig.driver.exec_observe(late).await.expect("observed");
    assert_eq!(
        seen_late.resource.state, seen_early.resource.state,
        "story:unconfirmed-pod-deletion-ends-unknown: the same history (uid still present 60 s \
         after the accepted kill, the container shown ended at 65 s) ended {:?} when observed at \
         61 s and {:?} when first observed at 70 s",
        seen_early.resource.state, seen_late.resource.state
    );
}

/// Adversary, story:unconfirmed-pod-deletion-ends-unknown: the API acts on the kill (the Pod
/// carries `deletionTimestamp` under its bound uid) but its answer is lost (504), and the kubelet
/// never confirms. The driver reads that Pod on every observe and never starts the 60 s bound,
/// and `kill` suppresses the wall-bound deletion, so without a garbage round (design 34 § 15: no
/// daemon task calls it) the exec stays `Running` for good: the defect the story fixes.
#[tokio::test]
async fn adversary_a_kill_whose_accepted_answer_was_lost_still_ends_unknown() {
    let rig = rig().await;
    let id = "exec_answer_lost";
    rig.started(id, &input(&["/bin/sleep", "600"])).await;
    let name = names::exec_pod(DEPLOYMENT, id);
    rig.running(&name).await;
    let mut deleting = rig.pod(&name).expect("the Pod is present");
    deleting["metadata"]["deletionTimestamp"] = json!(Utc::now().to_rfc3339());
    deleting["metadata"]["deletionGracePeriodSeconds"] = json!(1);
    rig.admin
        .update(&format!("{}/{name}", rig.admin.pods()), &deleting)
        .await
        .expect("the API marks the Pod deleted");
    rig.fake.fault(Fault::Answer {
        method: Method::DELETE,
        path: format!("/api/v1/namespaces/substrate/pods/{name}"),
        status: 504,
        body: json!({"kind": "Status", "apiVersion": "v1", "status": "Failure",
            "reason": "Timeout", "code": 504,
            "message": "Timeout: request did not complete within requested timeout"}),
    });
    rig.driver
        .exec_signal(id, &kill())
        .await
        .expect_err("the kill's answer is lost");

    rig.clock.set(Duration::from_hours(1));
    let observed = rig.driver.exec_observe(id).await.expect("observed");
    assert_eq!(
        rig.pod(&name).map(|pod| uid(&pod)),
        Some(rig.ledger.row(&name).uid.expect("bound")),
        "the Pod still holds its bound uid"
    );
    assert_eq!(
        observed.resource.state,
        ExecState::Unknown,
        "story:unconfirmed-pod-deletion-ends-unknown: an hour after the API marked the Pod deleted \
         under its bound uid, with the kubelet silent, the exec still reads Running"
    );
}

/// story:unconfirmed-pod-deletion-ends-unknown, the watch path of the same rule: the kill is
/// accepted at 0 s, the Pod still holds its uid, and the kubelet shows the container terminated
/// only at 65 s. A watch round that first sees that event at 70 s ends the exec as an observe at
/// 61 s would, `Unknown`, and not from the event's terminated container.
#[tokio::test]
async fn a_watch_event_after_the_bound_ends_an_unconfirmed_deletion_unknown() {
    let rig = rig().await;
    let id = "exec_watched_late";
    rig.started(id, &input(&["/bin/sleep", "600"])).await;
    let name = names::exec_pod(DEPLOYMENT, id);
    rig.running(&name).await;
    ignore_deletes(&rig, &name, 1);
    rig.driver
        .exec_signal(id, &kill())
        .await
        .expect("signalled");
    let round = Duration::from_secs(1);
    rig.driver
        .exec_watch_round(round)
        .await
        .expect("the first round lists");

    rig.clock.set(Duration::from_secs(65));
    let log = [applied_line(67_108_864, 500), exit_line(0)].concat();
    rig.terminated(&name, 0, log.as_bytes()).await;
    rig.clock.set(Duration::from_secs(70));
    rig.driver
        .exec_watch_round(round)
        .await
        .expect("a watch round");
    assert_eq!(
        rig.driver
            .exec_completed()
            .iter()
            .map(|observation| (
                observation.resource.state,
                observation.resource.exit.clone()
            ))
            .collect::<Vec<_>>(),
        vec![(ExecState::Unknown, None)],
        "story:unconfirmed-pod-deletion-ends-unknown: the bound uid present 70 s after the \
         accepted kill ends the exec unknown, through the watch as through an observe"
    );
}

/// story:unconfirmed-pod-deletion-ends-unknown: a `term` whose accepted answer was lost starts
/// the bound as a lost `kill` does. The read right after the lost answer shows the Pod under its
/// bound uid with `deletionTimestamp`, so the bound runs from the signal, and 61 s later (before
/// the wall bound's own deletion at 70 s) the exec is `Unknown`.
#[tokio::test]
async fn a_term_whose_accepted_answer_was_lost_starts_the_bound_too() {
    let rig = rig().await;
    let id = "exec_term_lost";
    rig.started(id, &input(&["/bin/sleep", "600"])).await;
    let name = names::exec_pod(DEPLOYMENT, id);
    rig.running(&name).await;
    let mut deleting = rig.pod(&name).expect("the Pod is present");
    deleting["metadata"]["deletionTimestamp"] = json!(Utc::now().to_rfc3339());
    deleting["metadata"]["deletionGracePeriodSeconds"] = json!(5);
    rig.admin
        .update(&format!("{}/{name}", rig.admin.pods()), &deleting)
        .await
        .expect("the API marks the Pod deleted");
    rig.fake.fault(Fault::Answer {
        method: Method::DELETE,
        path: format!("/api/v1/namespaces/substrate/pods/{name}"),
        status: 504,
        body: json!({"kind": "Status", "apiVersion": "v1", "status": "Failure",
            "reason": "Timeout", "code": 504, "message": "Timeout"}),
    });
    rig.driver
        .exec_signal(
            id,
            &ExecSignalInput {
                signal: Signal::Term,
                grace_ms: 0,
            },
        )
        .await
        .expect_err("the term's answer is lost");

    rig.clock.set(Duration::from_secs(61));
    let observed = rig.driver.exec_observe(id).await.expect("observed");
    assert_eq!(
        (observed.resource.state, observed.resource.exit),
        (ExecState::Unknown, None),
        "story:unconfirmed-pod-deletion-ends-unknown: 61 s after a term the API acted on, with \
         its answer lost and the kubelet silent, the exec is unknown"
    );
}

/// Adversary pass 2, `story:kubernetes-collisions-metric`: the same exec Pod name held first by
/// one foreign Pod and, once that one is removed, by another (a new uid) is two objects. A start
/// retried over the first holder meets the same object and does not move the count.
#[tokio::test]
async fn adversary_one_name_held_by_two_foreign_pods_in_turn_counts_two() {
    let rig = rig().await;
    let id = "exec_held_in_turn";
    let name = names::exec_pod(DEPLOYMENT, id);
    let count = || substrate_host::Driver::backend_collisions(&rig.driver);
    rig.fake
        .seed("pods", json!({"metadata": {"name": name}, "spec": {}}))
        .expect("a foreign Pod holds the name");
    for attempt in 0..2 {
        let DispatchOutcome::NotDispatched(_) = rig.start(id, &input(&["/bin/true"])).await else {
            panic!("attempt {attempt}: a held name was dispatched");
        };
    }
    assert_eq!(count(), Some(1), "one holder met twice is one object");
    rig.admin
        .delete(&format!("{}/{name}", rig.admin.pods()), 0)
        .await
        .expect("its owner removes the first holder");
    rig.fake
        .seed("pods", json!({"metadata": {"name": name}, "spec": {}}))
        .expect("another foreign Pod takes the name");
    let DispatchOutcome::NotDispatched(_) = rig.start(id, &input(&["/bin/true"])).await else {
        panic!("a held name was dispatched");
    };
    assert_eq!(
        count(),
        Some(2),
        "story:kubernetes-collisions-metric: a second object under the same name is counted"
    );
}

/// Marks the exec Pod `name` deleted under its uid, as the API does when it acts on a deletion.
async fn mark_deleting(rig: &Rig, name: &str) {
    let mut deleting = rig.pod(name).expect("the Pod is present");
    deleting["metadata"]["deletionTimestamp"] = json!(Utc::now().to_rfc3339());
    deleting["metadata"]["deletionGracePeriodSeconds"] = json!(1);
    rig.admin
        .update(&format!("{}/{name}", rig.admin.pods()), &deleting)
        .await
        .expect("the API marks the Pod deleted");
}

fn lost_answer(method: Method, name: &str, status: u16) -> Fault {
    Fault::Answer {
        method,
        path: format!("/api/v1/namespaces/substrate/pods/{name}"),
        status,
        body: json!({"kind": "Status", "apiVersion": "v1", "status": "Failure",
            "reason": "Timeout", "code": status, "message": "Timeout"}),
    }
}

/// Adversary pass 2, `story:unconfirmed-pod-deletion-ends-unknown`, acceptance "a kill the API
/// acted on whose answer was lost starts the bound at the first observation that sees it". The
/// kill's answer is lost and `deliver_tracked`'s own read fails too: the signal returns the lost
/// answer, records nothing, and the bound starts at the first observe that reads the Pod under
/// its bound uid with `deletionTimestamp` (30 s), not at the signal (0 s). So 89 s is still
/// running and 90 s is `Unknown`. With `read_deleting` only in the lost-answer read, or the
/// acceptance taken at the signal, one of the two assertions fails.
#[tokio::test]
async fn adversary_a_lost_kill_whose_own_read_fails_starts_the_bound_at_the_first_observe() {
    let rig = rig().await;
    let id = "exec_read_lost_too";
    rig.started(id, &input(&["/bin/sleep", "600"])).await;
    let name = names::exec_pod(DEPLOYMENT, id);
    rig.running(&name).await;
    mark_deleting(&rig, &name).await;
    rig.fake.fault(lost_answer(Method::DELETE, &name, 504));
    rig.fake.fault(lost_answer(Method::GET, &name, 503));
    let lost = rig
        .driver
        .exec_signal(id, &kill())
        .await
        .expect_err("the kill's answer is lost");
    assert_eq!(lost.code, API_FAILED, "{}", lost.message);
    assert!(
        lost.message.contains("504"),
        "the DELETE's answer: {}",
        lost.message
    );

    rig.clock.set(Duration::from_secs(30));
    let first = rig.driver.exec_observe(id).await.expect("observed");
    assert_eq!(first.resource.state, ExecState::Running);
    rig.clock.set(Duration::from_secs(89));
    let waiting = rig.driver.exec_observe(id).await.expect("observed");
    assert_eq!(
        waiting.resource.state,
        ExecState::Running,
        "story:unconfirmed-pod-deletion-ends-unknown: the bound runs from the first observation \
         that saw the deletion (30 s), not from the signal whose read failed"
    );
    rig.clock.set(Duration::from_secs(90));
    let ended = rig.driver.exec_observe(id).await.expect("observed");
    assert_eq!(
        (ended.resource.state, ended.resource.exit),
        (ExecState::Unknown, None),
        "story:unconfirmed-pod-deletion-ends-unknown: 60 s after the first observation saw the \
         deletion, the bound uid still present ends the exec unknown"
    );
}

/// Adversary pass 2, `story:unconfirmed-pod-deletion-ends-unknown`: a `deletionTimestamp` the
/// driver did not cause (an eviction, an operator) while the driver holds no signal intent is no
/// accepted deletion of the driver's: 65 s later, before the wall bound's own deletion at 70 s,
/// the exec is still running. Without `read_deleting`'s intent guard it would read `Unknown`.
#[tokio::test]
async fn adversary_a_deletion_the_driver_did_not_ask_for_starts_no_bound() {
    let rig = rig().await;
    let id = "exec_evicted";
    rig.started(id, &input(&["/bin/sleep", "600"])).await;
    let name = names::exec_pod(DEPLOYMENT, id);
    rig.running(&name).await;
    mark_deleting(&rig, &name).await;
    let seen = rig.driver.exec_observe(id).await.expect("observed");
    assert_eq!(seen.resource.state, ExecState::Running);
    rig.clock.set(Duration::from_secs(65));
    let later = rig.driver.exec_observe(id).await.expect("observed");
    assert_eq!(
        later.resource.state,
        ExecState::Running,
        "story:unconfirmed-pod-deletion-ends-unknown: only the driver's own deletion starts the bound"
    );
}

/// Security review, wave 2026-10-31 (design 30 § 4.4, ADR 0048 D4): the daemon now admits a
/// namespace-driver start on the neutral set (design 34 § 6.4), so this driver's applied record
/// reaches the client wire. A start carrying `sandbox.requires` that the daemon checked and
/// admitted is echoed in the applied record, as the host driver echoes it.
#[tokio::test]
async fn security_the_applied_record_echoes_the_requires_the_start_carried() {
    let rig = rig().await;
    let mut start = input(&["/bin/true"]);
    start.sandbox.requires = Some(substrate_wire::ConfinementRequires {
        families: Some(vec![
            substrate_wire::ConfinementFamily::ProcessRun,
            substrate_wire::ConfinementFamily::Limits,
        ]),
        facts: Some(vec![substrate_wire::ConfinementProperty::WholeTreeKill]),
    });
    let observation = rig.started("exec_requires", &start).await;
    let applied = observation
        .resource
        .applied
        .expect("a running exec states what was applied");
    assert_eq!(
        applied.requires, start.sandbox.requires,
        "ADR 0048 D4: the applied record echoes `requires` when the start carried it"
    );
}

#[path = "restart_tests.rs"]
mod restart;

#[path = "review2_proof_cases.rs"]
mod review2_proof_cases;

/// Adversary, wave 2026-10-31 (design 30 § 4.4, claim 2): the applied record echoes exactly the
/// `sandbox.requires` that was checked. Design 34 § 6.4 now admits an exec on the neutral set, so
/// a start whose requirement the daemon checked and found held reaches this driver; the record it
/// observes must say which requirement held, as the host driver's does.
#[tokio::test]
async fn adversary_w1031_the_applied_record_echoes_the_starts_requires() {
    let rig = rig().await;
    let requires = substrate_wire::ConfinementRequires {
        families: Some(vec![
            substrate_wire::ConfinementFamily::ProcessRun,
            substrate_wire::ConfinementFamily::Limits,
        ]),
        facts: Some(vec![substrate_wire::ConfinementProperty::WholeTreeKill]),
    };
    let mut start = input(&["/bin/true"]);
    start.sandbox.requires = Some(requires.clone());
    let observation = rig.started("exec_requires", &start).await;
    assert_eq!(
        observation.resource.requested.requires.as_ref(),
        Some(&requires),
        "the requested half keeps the start's sandbox"
    );
    let applied = observation
        .resource
        .applied
        .as_ref()
        .expect("a running exec has an applied record");
    assert_eq!(
        applied.requires.as_ref(),
        Some(&requires),
        "design 30 § 4.4: the applied record echoes the requires that was checked"
    );
}

/// Design 34 § 6.4 and its amendment of 2026-11-01 (D339),
/// `story:namespace-no-egress-observed-on-every-node`: the probe observed one node, the driver
/// published it with the snapshot, and a start whose workspace keeper is on any other node is
/// `exec.sandbox-unavailable` (501) after the snapshot check and before any Pod.
mod d354 {
    use super::*;

    const OTHER_NODE: &str = "node-b";
    const SANDBOX_UNAVAILABLE: &str = "exec.sandbox-unavailable";

    /// `id`'s start was refused `exec.sandbox-unavailable`, unserved (the daemon's 501, recorded
    /// as refused), and nothing was created under its row.
    async fn refused_before_any_pod(rig: &Rig, id: &str) -> DriverError {
        let creates = rig.pod_creates();
        let DispatchOutcome::NotDispatched(refused) = rig.start(id, &input(&["/bin/true"])).await
        else {
            panic!(
                "story:namespace-no-egress-observed-on-every-node: a start on a node the probe \
                 did not observe was dispatched"
            );
        };
        assert_eq!(refused.code, SANDBOX_UNAVAILABLE, "{}", refused.message);
        assert_eq!(
            refused.class,
            DriverErrorClass::Unserved,
            "the daemon answers 501"
        );
        assert!(!refused.retriable);
        assert_eq!(rig.pod_creates(), creates, "no Pod create was sent");
        let pod = names::exec_pod(DEPLOYMENT, id);
        assert_eq!(rig.ledger.row(&pod).uid, None, "no uid is bound to the row");
        assert_eq!(rig.pod(&pod), None);
        refused
    }

    /// Acceptance 1: the keeper is on `NODE`, the probe ran on another node.
    #[tokio::test]
    async fn a_keeper_on_a_node_the_probe_did_not_observe_is_refused_before_any_pod() {
        let rig = rig().await;
        rig.driver.prove_on(OTHER_NODE);
        let refused = refused_before_any_pod(&rig, "exec_elsewhere").await;
        assert!(
            refused.message.contains(NODE) && refused.message.contains(OTHER_NODE),
            "the refusal names the keeper's node and the probe's: {}",
            refused.message
        );
        assert_eq!(
            refused.address.as_deref(),
            Some(substrate_wire::CONFINEMENT_NO_EGRESS_FACT)
        );
    }

    /// No probe node published (no probe ran, or its keeper node was unread): no node is
    /// observed, so every start is refused.
    #[tokio::test]
    async fn a_snapshot_published_with_no_probe_node_refuses_every_start_before_any_pod() {
        let rig = rig().await;
        rig.driver.forget_probe();
        let refused = refused_before_any_pod(&rig, "exec_unobserved").await;
        assert!(refused.message.contains(NODE), "{}", refused.message);
    }

    /// Acceptance 2: the keeper is on the probe's node; the start is dispatched as before and
    /// its Pod is pinned there.
    #[tokio::test]
    async fn a_keeper_on_the_probes_node_is_dispatched_and_pinned_there() {
        let rig = rig().await;
        let id = "exec_here";
        let observation = rig.started(id, &input(&["/bin/true"])).await;
        assert_eq!(observation.resource.state, ExecState::Running);
        assert_eq!(rig.pod_creates(), 1);
        let pod = rig
            .pod(&names::exec_pod(DEPLOYMENT, id))
            .expect("the Pod is stored");
        assert_eq!(
            pod["spec"]["affinity"]["nodeAffinity"]["requiredDuringSchedulingIgnoredDuringExecution"]
                ["nodeSelectorTerms"][0]["matchExpressions"][0]["values"],
            json!([NODE])
        );
    }

    /// Acceptance 4: after a later probe lands on another node, the next start on the workspace
    /// on the first node is refused, and the exec already running there is untouched.
    #[tokio::test]
    async fn a_later_probe_elsewhere_refuses_the_next_start_and_leaves_a_running_exec_alone() {
        let rig = rig().await;
        let first = "exec_before";
        rig.started(first, &input(&["/bin/sleep", "600"])).await;
        let name = names::exec_pod(DEPLOYMENT, first);
        rig.running(&name).await;
        let pod_uid = uid(&rig.pod(&name).expect("the first Pod runs"));

        // A later probe runs at a later instant, so its snapshot has a digest of its own.
        rig.clock.set(Duration::from_secs(1));
        rig.driver.prove_on(OTHER_NODE);
        refused_before_any_pod(&rig, "exec_after").await;
        assert_eq!(rig.pod_creates(), 1, "only the first start created a Pod");

        let observed = rig.driver.exec_observe(first).await.expect("observed");
        assert_eq!(observed.resource.state, ExecState::Running);
        assert_eq!(
            uid(&rig
                .pod(&name)
                .expect("the running exec's Pod is still there")),
            pod_uid
        );
        assert_eq!(
            deletes(&rig, &name),
            0,
            "the running exec's Pod is not deleted"
        );
    }
}

/// Adversary pass 1 on `story:namespace-no-egress-observed-on-every-node` (D354): the probe's
/// node against the keeper's, attacked where the start reads it and where it orders it.
mod d354_adv {
    use super::*;

    const OTHER_NODE: &str = "node-b";
    /// When the later probe runs, on the case's clock: its proof is valid until another instant
    /// than the first one's, so its snapshot is another one.
    const LATER: Duration = Duration::from_secs(1);
    const SANDBOX_UNAVAILABLE: &str = "exec.sandbox-unavailable";
    const POLICIES: &str = "/apis/networking.k8s.io/v1/namespaces/substrate/networkpolicies";

    /// Acceptance 1 and 4: the start reads the probe's node before it awaits the policy re-read
    /// (§ 6.3) and compares after it. A later probe that lands on another node, published while
    /// that read is in flight, is the latest probe by the time the comparison runs; the keeper is
    /// on the first node, so the start is refused before any Pod, not dispatched there.
    #[tokio::test]
    async fn a_probe_published_elsewhere_during_the_policy_reread_refuses_the_start() {
        let rig = rig().await;
        rig.fake.fault(Fault::Delay {
            method: Method::GET,
            path: POLICIES.to_owned(),
            by: Duration::from_millis(400),
        });
        let start = input(&["/bin/true"]);
        let (outcome, ()) = tokio::join!(rig.start("exec_raced", &start), async {
            tokio::time::sleep(Duration::from_millis(100)).await;
            rig.clock.set(LATER);
            rig.driver.prove_on(OTHER_NODE);
            rig.driver.machine();
        });
        assert_eq!(
            rig.driver.capability_snapshot().node.as_deref(),
            Some(OTHER_NODE),
            "the control: the later probe's node is the proof's while the start ran"
        );
        match outcome {
            DispatchOutcome::NotDispatched(refused) => assert!(
                refused.code == SANDBOX_UNAVAILABLE || refused.code == CAPABILITY_STALE,
                "{}: {}",
                refused.code,
                refused.message
            ),
            DispatchOutcome::Observed(_) => panic!(
                "story:namespace-no-egress-observed-on-every-node: the latest probe is on \
                 {OTHER_NODE} and the keeper on {NODE}, yet the start was dispatched to {NODE}"
            ),
            DispatchOutcome::ContainedAbsent(error) | DispatchOutcome::OutcomeUnknown(error) => {
                panic!("{}: {}", error.code, error.message)
            }
        }
        assert_eq!(rig.pod_creates(), 0, "no Pod create was sent");
    }

    /// Design amendment of 2026-11-01 and § 6.3: a start admitted under a proof on its keeper's
    /// node hears `exec.capability-stale` (422), not `exec.sandbox-unavailable`, once a later
    /// probe's node is another one.
    #[tokio::test]
    async fn a_stale_snapshot_is_capability_stale_before_the_node_is_compared() {
        let rig = rig().await;
        let mut earlier = input(&["/bin/true"]);
        earlier.sandbox.capability_snapshot = rig.driver.machine().snapshot;
        rig.clock.set(LATER);
        rig.driver.prove_on(OTHER_NODE);
        assert_ne!(
            rig.driver.machine().snapshot,
            earlier.sandbox.capability_snapshot,
            "the control: the later probe's snapshot is another one"
        );
        let DispatchOutcome::NotDispatched(refused) = rig.start("exec_stale", &earlier).await
        else {
            panic!("a start whose proof moved to another node was dispatched");
        };
        assert_eq!(refused.code, CAPABILITY_STALE, "{}", refused.message);
        assert_eq!(refused.class, DriverErrorClass::Refused);
        assert_eq!(rig.pod_creates(), 0);
    }
}

/// `story:namespace-driver-start-holds-its-proof-until-pod-create` (design 34 § 6.3): a start is
/// held to what it was admitted for at the last moment before the request that creates the Pod
/// is sent. After every wait the start can sit in, the driver computes the snapshot again and
/// creates the Pod only when it is a valid proof, on the node the workspace's keeper runs on and
/// under the binding, the policy set and the Lease of the admission, of every fact the start
/// requires. A renewed proof of the same facts serves the start. Otherwise the start is
/// `exec.capability-stale` (422) and no Pod is created.
mod proof_held_until_pod_create {
    use std::future::Future;
    use std::pin::{Pin, pin};
    use std::task::Poll;

    use chrono::DateTime;

    use super::*;
    use crate::lease::HELD_FOR;
    use crate::namespace::probe::Unproved;

    const OTHER_NODE: &str = "node-b";
    const POLICY_READ: &str = "GET /apis/networking.k8s.io/v1/namespaces/substrate/networkpolicies";
    /// When a later probe runs, on the case's clock: its proof is valid until another instant
    /// than the first one's, so its snapshot has another digest.
    const LATER: Duration = Duration::from_secs(1);
    /// How long another process's Lease must read unchanged before it is taken (§ 6.1 step 3).
    const TAKEOVER: Duration = Duration::from_secs(30);

    /// A clock whose two readings a case moves separately: a host's wall clock can be set while
    /// its monotonic clock runs on.
    struct TwoClocks {
        base: Instant,
        wall_base: DateTime<Utc>,
        readings: Mutex<(Duration, Duration)>,
    }

    impl TwoClocks {
        fn new() -> Arc<Self> {
            Arc::new(Self {
                base: Instant::now(),
                wall_base: Utc::now(),
                readings: Mutex::new((Duration::ZERO, Duration::ZERO)),
            })
        }

        /// The monotonic clock reads `elapsed` after its start, the wall clock `wall` after its
        /// own.
        fn set(&self, elapsed: Duration, wall: Duration) {
            *self.readings.lock().unwrap_or_else(PoisonError::into_inner) = (elapsed, wall);
        }

        fn readings(&self) -> (Duration, Duration) {
            *self.readings.lock().unwrap_or_else(PoisonError::into_inner)
        }
    }

    impl Clock for TwoClocks {
        fn now(&self) -> Instant {
            self.base + self.readings().0
        }

        fn wall(&self) -> DateTime<Utc> {
            self.wall_base
                + chrono::Duration::from_std(self.readings().1).expect("a case's offset is small")
        }
    }

    /// A start as the daemon admits it now: it names the snapshot the driver states.
    fn admitted(rig: &Rig) -> ExecStartInput {
        let mut start = input(&["/bin/true"]);
        start.sandbox.capability_snapshot = rig.driver.machine().snapshot;
        start
    }

    fn policy_reads(rig: &Rig) -> usize {
        rig.fake
            .requests()
            .iter()
            .filter(|request| request.starts_with(POLICY_READ))
            .count()
    }

    async fn poll_once<T>(mut future: Pin<&mut impl Future<Output = T>>) -> Poll<T> {
        std::future::poll_fn(|context| Poll::Ready(future.as_mut().poll(context))).await
    }

    /// Runs `start` up to its policy re-read (§ 6.3), the last wait before the Pod create, runs
    /// `change` while that read is unanswered, and answers the start's outcome.
    async fn changed_during_the_policy_reread(
        rig: &Rig,
        id: &str,
        start: &ExecStartInput,
        change: impl FnOnce(),
    ) -> DispatchOutcome<ExecObservation> {
        rig.fake.fault(Fault::Delay {
            method: Method::GET,
            path: POLICY_READ["GET ".len()..].to_owned(),
            by: Duration::from_millis(500),
        });
        let before = policy_reads(rig);
        let mut pending = pin!(rig.start(id, start));
        loop {
            // Looked for with no wait before the poll: the fake records a request before it
            // delays the answer, so a read not seen here is not answered in the poll below.
            if policy_reads(rig) > before {
                change();
                break;
            }
            assert!(
                poll_once(pending.as_mut()).await.is_pending(),
                "the start ended before its policy re-read was seen"
            );
            tokio::time::sleep(Duration::from_millis(2)).await;
        }
        pending.await
    }

    /// The start was refused `exec.capability-stale`, which the daemon answers 422 and records
    /// as refused, and nothing was created under its row.
    fn assert_stale_before_any_pod(
        rig: &Rig,
        id: &str,
        outcome: DispatchOutcome<ExecObservation>,
    ) -> DriverError {
        let refused = match outcome {
            DispatchOutcome::NotDispatched(refused) => refused,
            DispatchOutcome::Observed(observation) => panic!(
                "story:namespace-driver-start-holds-its-proof-until-pod-create: the start was \
                 dispatched, {:?}",
                observation.resource.state
            ),
            DispatchOutcome::ContainedAbsent(error) | DispatchOutcome::OutcomeUnknown(error) => {
                panic!("{}: {}", error.code, error.message)
            }
        };
        assert_eq!(refused.code, CAPABILITY_STALE, "{}", refused.message);
        assert_eq!(
            refused.class,
            DriverErrorClass::Refused,
            "the daemon answers 422"
        );
        assert_eq!(refused.address.as_deref(), Some("capability_snapshot"));
        assert!(!refused.retriable);
        assert_eq!(rig.pod_creates(), 0, "no Pod create was sent");
        let pod = names::exec_pod(DEPLOYMENT, id);
        assert_eq!(rig.ledger.row(&pod).uid, None, "no uid is bound to the row");
        assert_eq!(rig.pod(&pod), None);
        refused
    }

    /// The start was served: one Pod was created for it, pinned to the keeper's node.
    fn assert_served(rig: &Rig, id: &str, outcome: DispatchOutcome<ExecObservation>) {
        let observation = match outcome {
            DispatchOutcome::Observed(observation) => observation,
            DispatchOutcome::NotDispatched(error)
            | DispatchOutcome::ContainedAbsent(error)
            | DispatchOutcome::OutcomeUnknown(error) => panic!(
                "story:namespace-driver-start-holds-its-proof-until-pod-create: the start was \
                 not served: {}: {}",
                error.code, error.message
            ),
        };
        assert_eq!(observation.resource.state, ExecState::Running);
        assert_eq!(rig.pod_creates(), 1);
        let pod = rig
            .pod(&names::exec_pod(DEPLOYMENT, id))
            .expect("the Pod is stored");
        assert_eq!(
            pod["spec"]["affinity"]["nodeAffinity"]["requiredDuringSchedulingIgnoredDuringExecution"]
                ["nodeSelectorTerms"][0]["matchExpressions"][0]["values"],
            json!([NODE])
        );
    }

    /// The control: nothing changed between the admission and the Pod create, and the start is
    /// served on the keeper's node.
    #[tokio::test]
    async fn a_start_under_an_unchanged_proof_is_served() {
        let rig = rig().await;
        let start = admitted(&rig);
        let id = "exec_unchanged";
        let outcome = rig.start(id, &start).await;
        assert_served(&rig, id, outcome);
    }

    /// A proof the driver renewed since the admission serves the start when it proves the same
    /// facts on the keeper's node: the start is not held to the digest of the admission, whose
    /// validity instant moves with every probe.
    #[tokio::test]
    async fn a_proof_renewed_since_the_admission_serves_the_start_when_it_proves_the_same_facts() {
        let rig = rig().await;
        let start = admitted(&rig);
        rig.clock.set(LATER);
        rig.driver.prove_on(NODE);
        assert_ne!(
            rig.driver.machine().snapshot,
            start.sandbox.capability_snapshot,
            "the control: the renewed proof has another digest"
        );
        let id = "exec_renewed_before";
        let outcome = rig.start(id, &start).await;
        assert_served(&rig, id, outcome);
    }

    /// The same for a proof renewed while the start waits on its policy re-read.
    #[tokio::test]
    async fn a_proof_renewed_while_the_start_waited_serves_it_when_it_proves_the_same_facts() {
        let rig = rig().await;
        let start = admitted(&rig);
        let id = "exec_renewed_meanwhile";
        let outcome = changed_during_the_policy_reread(&rig, id, &start, || {
            rig.clock.set(LATER);
            rig.driver.prove_on(NODE);
            let renewed = rig.driver.machine();
            assert_eq!(
                renewed.facts.confinement_no_egress,
                Some(true),
                "the control"
            );
            assert_ne!(
                renewed.snapshot, start.sandbox.capability_snapshot,
                "the control: the renewed proof has another digest"
            );
        })
        .await;
        assert_served(&rig, id, outcome);
    }

    /// The node is the keeper's, whichever node the proof of the admission observed: a start
    /// admitted while the proof was on another node is served once a renewed proof holds on the
    /// node its workspace's keeper runs on.
    #[tokio::test]
    async fn a_proof_renewed_on_the_keepers_node_serves_a_start_admitted_under_one_elsewhere() {
        let rig = rig().await;
        rig.driver.prove_on(OTHER_NODE);
        let start = admitted(&rig);
        rig.clock.set(LATER);
        rig.driver.prove_on(NODE);
        let id = "exec_renewed_here";
        let outcome = rig.start(id, &start).await;
        assert_served(&rig, id, outcome);
    }

    /// The driver remembers a bounded number of the snapshots it stated. A start naming one
    /// stated before that many others is stale, as one the driver never stated is.
    #[tokio::test]
    async fn a_start_naming_a_snapshot_older_than_the_drivers_memory_is_stale() {
        let rig = rig().await;
        let start = admitted(&rig);
        for later in 1..=crate::exec::MAX_STATED_SNAPSHOTS {
            // One millisecond on: the proof is valid until another instant, so the snapshot
            // stated with it has another digest. The Lease stays held throughout.
            rig.clock.set(Duration::from_millis(
                u64::try_from(later).expect("a small count"),
            ));
            rig.driver.prove_on(NODE);
            assert_ne!(
                rig.driver.machine().snapshot,
                start.sandbox.capability_snapshot,
                "the control"
            );
        }
        assert!(rig.driver.lease_held(), "the control: the Lease is held");
        let id = "exec_forgotten";
        let outcome = rig.start(id, &start).await;
        assert_stale_before_any_pod(&rig, id, outcome);
    }

    /// The start is held to the snapshot computed when it runs: a proof that lost a fact every
    /// start requires (§ 6.4) after the admission refuses it.
    #[tokio::test]
    async fn a_proof_that_lost_a_required_fact_since_the_admission_is_stale() {
        let rig = rig().await;
        let start = admitted(&rig);
        rig.driver.prove_on_without(NODE, Unproved::NoEgress);
        let id = "exec_lost_before";
        let outcome = rig.start(id, &start).await;
        assert_stale_before_any_pod(&rig, id, outcome);
    }

    /// The same for a proof that lands while the start waits on its policy re-read, the last
    /// wait before the Pod create.
    #[tokio::test]
    async fn a_proof_that_lost_a_required_fact_while_the_start_waited_is_stale() {
        let rig = rig().await;
        let start = admitted(&rig);
        let id = "exec_lost_meanwhile";
        let outcome = changed_during_the_policy_reread(&rig, id, &start, || {
            rig.driver.prove_on_without(NODE, Unproved::NoEgress);
            assert_eq!(
                rig.driver.machine().facts.confinement_no_egress,
                None,
                "the control"
            );
        })
        .await;
        assert_stale_before_any_pod(&rig, id, outcome);
    }

    /// A proof past its `valid_until` proves nothing (§ 6.2): the start admitted before it is
    /// stale, with the Lease held and the binding unchanged.
    #[tokio::test]
    async fn a_proof_that_expired_since_the_admission_is_stale() {
        let rig = rig().await;
        let snapshot = rig.driver.machine();
        let mut start = input(&["/bin/true"]);
        start
            .sandbox
            .capability_snapshot
            .clone_from(&snapshot.snapshot);
        let valid_for = (snapshot.valid_until.expect("a proved snapshot is bounded")
            - snapshot.probed_at)
            .to_std()
            .expect("the proof is valid after the probe");
        rig.clock.set(valid_for);
        rig.driver.renew().await;
        assert!(
            rig.driver.lease_held(),
            "the control: the Lease is still held"
        );
        let id = "exec_expired";
        let outcome = rig.start(id, &start).await;
        assert_stale_before_any_pod(&rig, id, outcome);
    }

    /// The rig with a driver that reads `TwoClocks`: it took the namespace over from the rig's
    /// own driver at [`TAKEOVER`] on both clocks and proved every fact on `NODE` then.
    async fn rig_on_two_clocks() -> (Rig, Arc<TwoClocks>) {
        let mut rig = rig().await;
        let clock = TwoClocks::new();
        let driver = NamespaceDriver::parse_with_clock(
            &kubeconfig_with(&rig.fake, Some(extension())),
            DEPLOYMENT,
            Arc::clone(&rig.ledger) as Arc<dyn BackendLedger>,
            Arc::clone(&clock) as Arc<dyn Clock>,
        )
        .expect("the configuration loads");
        let held = driver
            .open()
            .await
            .expect_err("the rig's own driver holds the Lease");
        assert_eq!(held.code, crate::LEASE_HELD, "{}", held.message);
        clock.set(TAKEOVER, TAKEOVER);
        driver.open().await.expect("the Lease is taken over");
        driver.prove_on(NODE);
        drop(std::mem::replace(&mut rig.driver, driver));
        (rig, clock)
    }

    /// § 6.3: the wall clock does not decide when the next probe runs. It is due one probe
    /// interval after the last one on the monotonic clock, wherever the wall clock was set.
    #[tokio::test]
    async fn the_next_probe_is_due_on_the_monotonic_clock_whatever_the_wall_clock_reads() {
        let (rig, clock) = rig_on_two_clocks().await;
        let interval = Duration::from_secs(rig.driver.config().probe_interval_seconds);
        assert!(!rig.driver.probe_due(), "the control: a probe just ran");

        clock.set(TAKEOVER, TAKEOVER + interval + interval);
        assert!(rig.driver.lease_held(), "the control: the Lease is held");
        assert!(
            !rig.driver.probe_due(),
            "the wall clock set two intervals ahead makes no probe due"
        );

        clock.set(TAKEOVER + interval, TAKEOVER);
        rig.driver.renew().await;
        assert!(rig.driver.lease_held(), "the control: the Lease is held");
        assert!(
            rig.driver.probe_due(),
            "one interval on the monotonic clock makes the next probe due"
        );
    }

    /// § 6.3: a proof ends when either clock says so. The wall clock ends it at the
    /// `valid_until` the snapshot states, with the monotonic span not yet elapsed: the start
    /// admitted before is stale. The probe schedule is the monotonic clock's alone, so the
    /// facts stay absent until the next scheduled probe, which is not brought forward.
    #[tokio::test]
    async fn a_proof_whose_valid_until_passed_on_the_wall_clock_is_stale_until_the_next_scheduled_probe()
     {
        let (rig, clock) = rig_on_two_clocks().await;
        let proved = rig.driver.machine();
        let window = (proved.valid_until.expect("a proved snapshot is bounded") - proved.probed_at)
            .to_std()
            .expect("the proof is valid after the probe");
        let mut start = input(&["/bin/true"]);
        start
            .sandbox
            .capability_snapshot
            .clone_from(&proved.snapshot);

        // The wall clock reads `valid_until`. The monotonic clock has not moved since the probe.
        clock.set(TAKEOVER, TAKEOVER + window);
        assert!(rig.driver.lease_held(), "the control: the Lease is held");
        let id = "exec_valid_until_passed";
        let outcome = rig.start(id, &start).await;
        assert_stale_before_any_pod(&rig, id, outcome);
        assert!(
            !rig.driver.probe_due(),
            "the wall clock brings no probe forward"
        );

        let interval = Duration::from_secs(rig.driver.config().probe_interval_seconds);
        clock.set(TAKEOVER + interval, TAKEOVER + window);
        rig.driver.renew().await;
        assert!(rig.driver.lease_held(), "the control: the Lease is held");
        assert!(
            rig.driver.probe_due(),
            "the next probe is due one interval after the last on the monotonic clock"
        );
    }

    /// § 6.3: the wall clock never lengthens a proof. Set back to the probe's time, it leaves a
    /// proof whose span has elapsed on the monotonic clock as ended as before, as it leaves the
    /// Lease (§ 6.1 step 3).
    #[tokio::test]
    async fn a_proof_older_than_its_validity_window_is_stale_whatever_the_wall_clock_reads() {
        let (rig, clock) = rig_on_two_clocks().await;
        let proved = rig.driver.machine();
        let window = (proved.valid_until.expect("a proved snapshot is bounded") - proved.probed_at)
            .to_std()
            .expect("the proof is valid after the probe");
        let mut start = input(&["/bin/true"]);
        start
            .sandbox
            .capability_snapshot
            .clone_from(&proved.snapshot);

        // The window passes on both clocks, and one second more. The Lease is renewed, so only
        // the proof's age is in question.
        let later = TAKEOVER + window + Duration::from_secs(1);
        clock.set(later, later);
        rig.driver.renew().await;
        assert!(rig.driver.lease_held(), "the control: the Lease is held");
        assert_eq!(
            rig.driver.machine().facts.confinement_no_egress,
            None,
            "the control: past its window the proof states nothing"
        );

        // The wall clock reads the probe's time again. The monotonic clock does not: the probe
        // ran one window and a second ago, and no probe ran since.
        clock.set(later, TAKEOVER);
        assert!(rig.driver.lease_held(), "the control: the Lease is held");
        let id = "exec_window_passed";
        let outcome = rig.start(id, &start).await;
        assert_stale_before_any_pod(&rig, id, outcome);
    }

    /// § 6.2: a failed probe, or a Lease taken again, leaves no proof. A start admitted under
    /// the proof that is gone is stale.
    #[tokio::test]
    async fn a_proof_that_is_gone_since_the_admission_is_stale() {
        let rig = rig().await;
        let start = admitted(&rig);
        rig.driver.forget_probe();
        let id = "exec_proof_gone";
        let outcome = rig.start(id, &start).await;
        assert_stale_before_any_pod(&rig, id, outcome);
    }

    /// § 6.3: the Lease is held or the start is stale.
    #[tokio::test]
    async fn a_lease_not_renewed_since_the_admission_is_stale() {
        let rig = rig().await;
        let start = admitted(&rig);
        rig.clock.set(HELD_FOR);
        assert!(!rig.driver.lease_held(), "the control");
        let id = "exec_lease_lapsed";
        let outcome = rig.start(id, &start).await;
        assert_stale_before_any_pod(&rig, id, outcome);
    }

    /// The Lease is the admission's: one taken again while the start waited leaves the start
    /// stale, although the probe under the new Lease proved every fact on the keeper's node.
    #[tokio::test]
    async fn a_lease_taken_again_while_the_start_waited_is_stale_though_its_probe_proved_the_same()
    {
        let rig = rig().await;
        let start = admitted(&rig);
        let id = "exec_lease_retaken";
        let outcome = changed_during_the_policy_reread(&rig, id, &start, || {
            rig.driver.forget_probe();
            rig.driver.prove_on(NODE);
            assert_eq!(
                rig.driver.machine().facts.confinement_no_egress,
                Some(true),
                "the control: the new Lease's probe proved the fact"
            );
        })
        .await;
        assert_stale_before_any_pod(&rig, id, outcome);
    }

    /// The binding is the admission's: a driver opened again over another policy set binds
    /// another `config_generation`, and a start admitted under the first one is stale although
    /// the probe under the new binding proved the same facts on the keeper's node.
    #[tokio::test]
    async fn a_binding_that_moved_since_the_admission_is_stale_though_the_facts_are_unchanged() {
        let rig = rig().await;
        let admission = rig.driver.machine();
        let mut start = input(&["/bin/true"]);
        start
            .sandbox
            .capability_snapshot
            .clone_from(&admission.snapshot);
        rig.fake
            .seed(
                "networkpolicies",
                json!({"metadata": {"name": "deny-ingress"}, "spec": {"podSelector": {}, "policyTypes": ["Ingress"]}}),
            )
            .expect("a second policy that allows nothing is stored");
        rig.driver
            .open()
            .await
            .expect("a re-open binds the changed policy set");
        rig.driver.prove_on(NODE);
        let current = rig.driver.machine();
        assert_ne!(
            current.config_generation, admission.config_generation,
            "the control: the binding moved"
        );
        assert_eq!(
            current.facts, admission.facts,
            "the control: the facts are unchanged"
        );
        let id = "exec_binding_moved";
        let outcome = rig.start(id, &start).await;
        assert_stale_before_any_pod(&rig, id, outcome);
    }

    /// The proof holds on the node it observed (§ 6.4): one renewed on another node than the
    /// keeper's while the start waited leaves the start stale.
    #[tokio::test]
    async fn a_proof_that_moved_to_another_node_while_the_start_waited_is_stale() {
        let rig = rig().await;
        let start = admitted(&rig);
        let id = "exec_moved_node";
        let admission = rig.driver.machine();
        let outcome = changed_during_the_policy_reread(&rig, id, &start, || {
            rig.clock.set(LATER);
            rig.driver.prove_on(OTHER_NODE);
            let renewed = rig.driver.machine();
            assert_ne!(
                renewed.snapshot, admission.snapshot,
                "the control: the renewed proof has a digest of its own"
            );
            assert_eq!(
                renewed.facts, admission.facts,
                "the control: only the node differs"
            );
        })
        .await;
        assert_stale_before_any_pod(&rig, id, outcome);
    }

    /// One digest stated with two nodes names no one admission: a start that names it is stale,
    /// although the proof is on the keeper's node again when the start runs.
    #[tokio::test]
    async fn one_digest_stated_on_two_nodes_is_stale() {
        let rig = rig().await;
        let start = admitted(&rig);
        rig.driver.prove_on(OTHER_NODE);
        assert_eq!(
            rig.driver.machine().snapshot,
            start.sandbox.capability_snapshot,
            "the control: the proof on the other node has the same digest"
        );
        rig.driver.prove_on(NODE);
        assert_eq!(
            rig.driver.machine().snapshot,
            start.sandbox.capability_snapshot,
            "the control: and so has the proof on the keeper's node again"
        );
        let id = "exec_one_digest_two_nodes";
        let outcome = rig.start(id, &start).await;
        assert_stale_before_any_pod(&rig, id, outcome);
    }

    /// The driver's own check behind the daemon's admission (§ 6.4): a start naming a current
    /// snapshot that does not prove `unproved`, a part of the neutral set, creates no Pod, and
    /// the refusal names `fact`.
    async fn refused_under_a_proof_without(unproved: Unproved, id: &str, fact: &str) {
        let rig = rig().await;
        rig.driver.prove_on_without(NODE, unproved);
        let start = admitted(&rig);
        let outcome = rig.start(id, &start).await;
        let refused = assert_stale_before_any_pod(&rig, id, outcome);
        assert!(
            refused.message.contains(fact),
            "the refusal names the fact: {}",
            refused.message
        );
    }

    #[tokio::test]
    async fn a_start_under_a_snapshot_without_no_egress_creates_no_pod() {
        refused_under_a_proof_without(
            Unproved::NoEgress,
            "exec_no_egress_unproved",
            substrate_wire::CONFINEMENT_NO_EGRESS_FACT,
        )
        .await;
    }

    #[tokio::test]
    async fn a_start_under_a_snapshot_without_whole_tree_kill_creates_no_pod() {
        refused_under_a_proof_without(
            Unproved::WholeTreeKill,
            "exec_whole_tree_kill_unproved",
            substrate_wire::CONFINEMENT_WHOLE_TREE_KILL_FACT,
        )
        .await;
    }

    #[tokio::test]
    async fn a_start_under_a_snapshot_without_the_families_creates_no_pod() {
        refused_under_a_proof_without(
            Unproved::Families,
            "exec_families_unproved",
            substrate_wire::ConfinementFamily::ProcessRun.fact(),
        )
        .await;
    }

    /// The same check for `sandbox.requires` (design 30 § 4.4): a family the current snapshot
    /// does not serve creates no Pod.
    #[tokio::test]
    async fn a_start_requiring_a_family_the_snapshot_does_not_serve_creates_no_pod() {
        let rig = rig().await;
        let mut start = admitted(&rig);
        start.sandbox.requires = Some(substrate_wire::ConfinementRequires {
            families: Some(vec![substrate_wire::ConfinementFamily::NetworkIngress]),
            facts: None,
        });
        let id = "exec_requires_family";
        let outcome = rig.start(id, &start).await;
        let refused = assert_stale_before_any_pod(&rig, id, outcome);
        assert!(
            refused.message.contains("network-ingress"),
            "the refusal names the family: {}",
            refused.message
        );
    }

    /// And a property the start's `sandbox.requires` names and the current snapshot does not
    /// prove creates none.
    #[tokio::test]
    async fn a_start_requiring_a_property_the_snapshot_does_not_prove_creates_no_pod() {
        let rig = rig().await;
        let mut start = admitted(&rig);
        start.sandbox.requires = Some(substrate_wire::ConfinementRequires {
            families: None,
            facts: Some(vec![
                substrate_wire::ConfinementProperty::IpcSignalsContained,
            ]),
        });
        let id = "exec_requires_property";
        let outcome = rig.start(id, &start).await;
        let refused = assert_stale_before_any_pod(&rig, id, outcome);
        assert!(
            refused.message.contains("ipc-signals-contained"),
            "the refusal names the property: {}",
            refused.message
        );
    }
}
