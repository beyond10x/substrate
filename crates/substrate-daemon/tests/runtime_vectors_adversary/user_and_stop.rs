//! Adversarial delegated cases of bundle `0.35.0` (story `workload-spec-names-its-user-and-stop`):
//! the user a workload's spec names, at the edges of the range the bundle publishes, against the
//! shipped daemon in a delegated cgroup. On the portable lane each case prints `ABSENT` and
//! returns, as the delegated cases of the workload functions do.

use super::*;

/// A daemon with an image store and the image of [`IMAGE_PROGRAM`](image_archive::IMAGE_PROGRAM)
/// uploaded, or `None` on the portable lane.
struct UserDaemon {
    daemon: Daemon,
    digest: String,
    delegated: DelegatedCgroup,
    _rooms: [TempDir; 2],
}

async fn user_daemon(case: &str) -> Option<UserDaemon> {
    let Some(delegated) = DelegatedCgroup::acquire() else {
        println!("{case}: ABSENT (no delegated cgroup root)");
        return None;
    };
    let temporary = clean_room("substrate-adv-user-");
    let stores = clean_room("substrate-adv-user-store-");
    let store = stores.path().join("images");
    std::fs::create_dir(&store).expect("the store directory");
    std::fs::set_permissions(&store, std::fs::Permissions::from_mode(0o700))
        .expect("an owner-private store");
    let program = match image_program(stores.path()) {
        Ok(program) => program,
        Err(reason) => {
            println!("{case}: ABSENT ({reason})");
            return None;
        }
    };
    let extra = vec!["--image-store".to_owned(), store.display().to_string()];
    let root = delegated.path().to_owned();
    let daemon = Daemon::start_with_arguments(
        temporary.path(),
        Some(&root),
        &[],
        &[],
        &[],
        false,
        &[],
        &extra,
    )
    .await;
    let (status, machine) = daemon
        .call("GET", "/v1/machine", "req_adv_user_machine", None)
        .await;
    assert_eq!(status, 200, "{machine}");
    assert_eq!(
        machine["result"]["facts"]["workload.supervised"], true,
        "{machine}"
    );
    let archive = ImageTar::default()
        .directory("bin")
        .file("bin/probe", 0o755, &program)
        .directory("etc")
        .file("etc/os-release", 0o644, IMAGE_OS_RELEASE.as_bytes())
        .file("etc/hosts", 0o644, b"127.0.0.1 localhost\n")
        .gzip();
    let digest = image_digest(&archive);
    let (status, completed) = upload_image(&daemon, &digest, &archive, "U").await;
    assert_eq!(status, 200, "{completed}");
    Some(UserDaemon {
        daemon,
        digest,
        delegated,
        _rooms: [temporary, stores],
    })
}

/// Deploys `ids` under `user`, and answers the record once it is running and its log holds the
/// `Uid:`, `Gid:` and `uid_map` lines.
async fn running_ids(context: &UserDaemon, tag: &str, user: Value) -> (Value, Vec<String>) {
    let mut spec = workload_spec(
        &format!("ids-{}", tag.to_lowercase()),
        &context.digest,
        &["/bin/probe", "ids"],
    );
    spec["user"] = user;
    let (status, deployed) = workload_mutation(
        &context.daemon,
        "POST",
        "/v1/workloads",
        &format!("01JADVUSER-DEPLOY-{tag}"),
        &spec,
    )
    .await;
    assert_eq!(
        status, 201,
        "the 0.35.0 deploy schema takes this user, so the deploy is accepted: {deployed}"
    );
    let id = text(&deployed["result"]["id"]);
    let running = await_workload(&context.daemon, &id, "running", WORKLOAD_DEADLINE).await;
    let lines = await_log(&context.daemon, &id, |lines| stdout_texts(lines).len() >= 3).await;
    (running, stdout_texts(&lines))
}

/// The compatibility document of `0.35.0`: "A deploy's optional user is {uid, gid}, each an
/// integer of 0 to `MAX_WORKLOAD_USER_ID` (2147483647, ...). The run then sees that one uid and one
/// gid". The highest id the schema takes must run as that id.
#[tokio::test(flavor = "multi_thread")]
async fn adversary_runtime_workload_runs_as_the_highest_id_the_schema_takes() {
    let Some(context) = user_daemon("adversary user at the published maximum").await else {
        return;
    };
    let id = substrate_wire_max_user_id();
    let (running, texts) = running_ids(&context, "MAX", json!({ "uid": id, "gid": id })).await;
    let four = Some(vec![id.to_string(); 4]);
    let owned = |prefix: &str| {
        fields_of(&texts, prefix).map(|fields| {
            fields
                .into_iter()
                .map(str::to_owned)
                .collect::<Vec<String>>()
        })
    };
    assert_eq!(owned("Uid:"), four, "{texts:?}");
    assert_eq!(owned("Gid:"), four, "{texts:?}");
    // A workload outlives the daemon: stop it, so the delegated root is empty at teardown.
    let workload = text(&running["id"]);
    workload_verb(&context.daemon, &workload, "stop", "01JADVUSER-STOP-MAX").await;
    await_workload(&context.daemon, &workload, "stopped", WORKLOAD_DEADLINE).await;
    context.daemon.close().await;
}

/// The first id above `i32::MAX`: bubblewrap refuses it as `--uid`, so the `0.35.0` schema
/// refuses it too. The deploy answers 422 `request.schema-invalid` at `user.uid`, and nothing is
/// dispatched: no workload of that name is listed and no cgroup of a workload run exists under
/// the delegated root.
#[tokio::test(flavor = "multi_thread")]
async fn adversary_runtime_workload_of_an_id_above_i32_max_is_refused() {
    let Some(context) = user_daemon("adversary user 2147483648").await else {
        return;
    };
    let id: u64 = 2_147_483_648;
    let mut spec = workload_spec("ids-high", &context.digest, &["/bin/probe", "ids"]);
    spec["user"] = json!({ "uid": id, "gid": id });
    let answered = workload_mutation(
        &context.daemon,
        "POST",
        "/v1/workloads",
        "01JADVUSER-DEPLOY-HIGH",
        &spec,
    )
    .await;
    expect_error_at(&answered, 422, "request.schema-invalid", "user.uid");
    let (status, listed) = context
        .daemon
        .call("GET", "/v1/workloads", "req_adv_user_list", None)
        .await;
    assert_eq!(status, 200, "{listed}");
    let named = listed["result"]["items"]
        .as_array()
        .expect("the listed workloads")
        .iter()
        .filter(|workload| workload["name"] == "ids-high")
        .count();
    assert_eq!(named, 0, "a refused deploy was recorded: {listed}");
    let runs: Vec<String> = std::fs::read_dir(context.delegated.path())
        .expect("the delegated root")
        .filter_map(Result::ok)
        .map(|entry| entry.file_name().to_string_lossy().into_owned())
        .filter(|name| name.starts_with("substrate-wl_"))
        .collect();
    assert!(
        runs.is_empty(),
        "a refused deploy reached the driver: {runs:?}"
    );
    context.daemon.close().await;
}

/// `MAX_WORKLOAD_USER_ID` as the bundle publishes it in `common.json`, read from the released
/// bytes rather than the wire crate.
fn substrate_wire_max_user_id() -> u64 {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../contracts/substrate-wire/0.35.0/schemas/common.json");
    let common: Value =
        serde_json::from_slice(&std::fs::read(&path).expect("common.json of 0.35.0"))
            .expect("common.json parses");
    common
        .pointer("/$defs/workload-user/properties/uid/maximum")
        .and_then(Value::as_u64)
        .expect("the published maximum of a uid")
}
