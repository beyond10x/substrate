//! The workload family of ADR 0056 (bundles `0.33.0` to `0.35.0`): the wire half.

use serde_json::json;

use crate::{
    Event, EventCause, MAX_LEASE_TTL_MS, MAX_WORKLOAD_CONSECUTIVE_RESTARTS, MAX_WORKLOAD_ID_CHARS,
    MAX_WORKLOAD_LOG_BYTES, MAX_WORKLOAD_LOG_LINE_BYTES, MAX_WORKLOAD_LOG_READ_BYTES,
    MAX_WORKLOAD_STOP_GRACE_MS, MAX_WORKLOAD_USER_ID, MAX_WORKLOADS_PER_DEPLOYMENT,
    MAX_WORKLOADS_PER_SUBJECT, MIN_LEASE_TTL_MS, PROCESS_STOP_GRACE_MS, WORKLOAD_BACKOFF_BASE_MS,
    WORKLOAD_BACKOFF_MAX_MS, WORKLOAD_CPU_OVER_CEILING, WORKLOAD_EVENT_TRANSITIONS, WORKLOAD_LIMIT,
    WORKLOAD_NAME_TAKEN, WORKLOAD_NOT_FOUND, WORKLOAD_NOT_STOPPED, WORKLOAD_REFUSALS,
    WORKLOAD_STABLE_MS, WORKLOAD_STOP_GRACE_MS, WORKLOAD_SUPERVISED_FACT, WORKLOAD_UNSERVED,
    WorkloadDeployInput, WorkloadExitCause, WorkloadLastExit, WorkloadState, WorkloadStopSignal,
    WorkloadTransition, canonical_request_hash_v2, valid_workload_id, validate_workload_deploy,
    workload_backoff_ms, workload_refusal,
};

fn deploy() -> serde_json::Value {
    json!({
        "name": "web",
        "image": {"digest": format!("sha256:{}", "a".repeat(64))},
        "argv": ["/bin/probe", "say", "hello"],
        "env": {"GREETING": "hi"},
        "restart": "never",
        "limits": {"processes": 16, "memory_bytes": 67_108_864, "cpu_millicores": 500},
        "labels": {}
    })
}

fn parse(value: serde_json::Value) -> Result<WorkloadDeployInput, serde_json::Error> {
    serde_json::from_value(value)
}

#[test]
fn the_workload_stop_grace_is_the_host_process_grace() {
    assert_eq!(WORKLOAD_STOP_GRACE_MS, 10_000);
    assert_eq!(WORKLOAD_STOP_GRACE_MS, PROCESS_STOP_GRACE_MS);
}

#[test]
fn the_workload_bounds_are_the_figures_of_adr_0056() {
    assert_eq!(WORKLOAD_BACKOFF_BASE_MS, 1_000);
    assert_eq!(WORKLOAD_BACKOFF_MAX_MS, 60_000);
    assert_eq!(MAX_WORKLOAD_LOG_BYTES, 8 * 1024 * 1024);
    assert_eq!(MAX_WORKLOAD_LOG_LINE_BYTES, 16 * 1024);
    assert_eq!(MAX_WORKLOAD_LOG_READ_BYTES, 1024 * 1024);
    assert_eq!(MAX_WORKLOADS_PER_SUBJECT, 32);
    assert_eq!(MAX_WORKLOADS_PER_DEPLOYMENT, 128);
    assert_eq!(MAX_WORKLOAD_ID_CHARS, 32);
    assert_eq!(WORKLOAD_SUPERVISED_FACT, "workload.supervised");
}

#[test]
fn the_backoff_doubles_from_its_base_and_stops_at_its_max() {
    assert_eq!(workload_backoff_ms(0), 1_000);
    assert_eq!(workload_backoff_ms(1), 2_000);
    assert_eq!(workload_backoff_ms(5), 32_000);
    assert_eq!(workload_backoff_ms(6), 60_000);
    assert_eq!(workload_backoff_ms(u32::MAX), 60_000);
}

#[test]
fn the_story_spec_is_a_valid_deploy() {
    let input = parse(deploy()).expect("the story's spec deserializes");
    assert_eq!(validate_workload_deploy(&input), Ok(()));
    assert_eq!(input.env.get("GREETING").map(String::as_str), Some("hi"));
    assert_eq!(serde_json::to_value(&input).expect("serializes"), deploy());
}

/// Bundle `0.34.0` widens the enum to the three policies of ADR 0056 decision 2; any other word
/// is still not a deploy.
#[test]
fn the_restart_policies_are_never_on_failure_and_always() {
    for restart in ["never", "on-failure", "always"] {
        let mut value = deploy();
        value["restart"] = json!(restart);
        let input = parse(value.clone()).unwrap_or_else(|error| panic!("{restart}: {error}"));
        assert_eq!(validate_workload_deploy(&input), Ok(()), "{restart}");
        assert_eq!(serde_json::to_value(&input).expect("serializes"), value);
    }
    let mut value = deploy();
    value["restart"] = json!("sometimes");
    assert!(parse(value).is_err());
}

#[test]
fn an_exec_limit_is_not_a_deploy() {
    for member in ["timeout_ms", "cpu_millis", "output_bytes"] {
        let mut value = deploy();
        value["limits"][member] = json!(1_000);
        assert!(parse(value).is_err(), "{member}");
    }
    let mut value = deploy();
    value["lease_ttl"] = json!("60s");
    assert!(
        parse(value).is_err(),
        "a lease_ttl is a number of milliseconds"
    );
    for member in [
        "name", "image", "argv", "env", "restart", "limits", "labels",
    ] {
        let mut value = deploy();
        value.as_object_mut().expect("object").remove(member);
        assert!(parse(value).is_err(), "{member} is required");
    }
}

#[test]
fn a_deploy_out_of_its_bounds_names_the_member() {
    let cases: [(&str, serde_json::Value, &str); 7] = [
        ("name", json!("Web"), "name"),
        ("name", json!(""), "name"),
        ("argv", json!([]), "argv"),
        ("cwd", json!("relative"), "cwd"),
        ("env", json!({"1BAD": "x"}), "env"),
        (
            "limits",
            json!({"processes": 0, "memory_bytes": 1, "cpu_millicores": 1}),
            "limits",
        ),
        ("apertures", json!(["a", "a"]), "apertures"),
    ];
    for (member, replacement, address) in cases {
        let mut value = deploy();
        value[member] = replacement;
        let input = parse(value).expect("the shape deserializes");
        assert_eq!(validate_workload_deploy(&input), Err(address), "{member}");
    }
}

#[test]
fn the_workload_refusals_are_the_six_of_the_slice() {
    let rows = WORKLOAD_REFUSALS
        .iter()
        .map(|row| (row.code, row.status))
        .collect::<Vec<_>>();
    assert_eq!(
        rows,
        [
            (WORKLOAD_UNSERVED, 501),
            (WORKLOAD_LIMIT, 429),
            (WORKLOAD_CPU_OVER_CEILING, 422),
            (WORKLOAD_NAME_TAKEN, 409),
            (WORKLOAD_NOT_FOUND, 404),
            (WORKLOAD_NOT_STOPPED, 409),
        ]
    );
    assert_eq!(
        workload_refusal("workload.unserved").map(|row| row.status),
        Some(501)
    );
    assert!(workload_refusal("image.not-found").is_none());
}

#[test]
fn a_workload_id_is_wl_and_at_most_32_characters() {
    assert!(valid_workload_id("wl_01ABCdef"));
    assert!(valid_workload_id(&format!("wl_{}", "A".repeat(29))));
    assert!(!valid_workload_id(&format!("wl_{}", "A".repeat(30))));
    assert!(!valid_workload_id("wl_"));
    assert!(!valid_workload_id("ex_01ABC"));
    assert!(!valid_workload_id("wl_a-b"));
}

fn event(transition: &str, kind: &str, resource: &str, observation: serde_json::Value) -> Event {
    Event {
        source_scope: String::new(),
        generation: 1,
        seq: 1,
        resource: resource.to_owned(),
        resource_kind: kind.to_owned(),
        transition: transition.to_owned(),
        observed_at: chrono::Utc::now(),
        actor: "local:1000".to_owned(),
        principal: None,
        cause: EventCause::Operation {
            operation: "op_1".to_owned(),
        },
        observation,
    }
}

#[test]
fn every_workload_transition_is_a_closed_event_variant() {
    let transition = WorkloadTransition {
        workload: "wl_1".to_owned(),
        state: Some(WorkloadState::Exited),
        restarts: 0,
        last_exit: Some(WorkloadLastExit {
            code: Some(0),
            signal: None,
            at: chrono::Utc::now(),
            cause: WorkloadExitCause::Exit,
        }),
        refusal: None,
    };
    let observation = serde_json::to_value(&transition).expect("serializes");
    assert_eq!(
        WORKLOAD_EVENT_TRANSITIONS,
        [
            "workload.deployed",
            "workload.running",
            "workload.backoff",
            "workload.exited",
            "workload.failed",
            "workload.stopping",
            "workload.stopped",
            "workload.lease-expired",
            "workload.deleted",
        ]
    );
    for name in WORKLOAD_EVENT_TRANSITIONS {
        let valid = event(name, "workload", "wl_1", observation.clone());
        assert_eq!(valid.validate_closed_shape(), Ok(()), "{name}");
        let other_resource = event(name, "workload", "wl_2", observation.clone());
        assert!(other_resource.validate_closed_shape().is_err(), "{name}");
        let other_kind = event(name, "process", "wl_1", observation.clone());
        assert!(other_kind.validate_closed_shape().is_err(), "{name}");
    }
    let unserved = event("workload.replaced", "workload", "wl_1", observation);
    assert!(unserved.validate_closed_shape().is_err());
}

/// ADR 0056 decision 5: the run that resets the back-off and the bound of consecutive ends.
#[test]
fn the_restart_bounds_are_the_figures_of_adr_0056() {
    assert_eq!(WORKLOAD_STABLE_MS, 30_000);
    assert_eq!(MAX_WORKLOAD_CONSECUTIVE_RESTARTS, 100);
}

/// The backoff state and the lease-expired cause are words of the record (decision 4 and 5).
#[test]
fn backoff_is_a_state_and_lease_expired_a_cause() {
    assert_eq!(
        serde_json::to_value(WorkloadState::Backoff).expect("serializes"),
        json!("backoff")
    );
    assert_eq!(
        WorkloadState::parse("backoff"),
        Some(WorkloadState::Backoff)
    );
    assert!(!WorkloadState::Backoff.is_at_rest());
    assert_eq!(
        serde_json::to_value(WorkloadExitCause::LeaseExpired).expect("serializes"),
        json!("lease-expired")
    );
}

/// The deploy schema of bundle `0.35.0` and the wire crate's own check both hold `lease_ttl` to
/// `MIN_LEASE_TTL_MS..=MAX_LEASE_TTL_MS`.
fn lease_ttl_is_taken(lease_ttl: u64) -> bool {
    let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../contracts/substrate-wire/0.35.0/schemas/inputs/workloads-deploy.json");
    let schema: serde_json::Value = serde_json::from_slice(
        &std::fs::read(&path).unwrap_or_else(|error| panic!("{}: {error}", path.display())),
    )
    .expect("the deploy schema");
    let member = &schema["properties"]["lease_ttl"];
    assert_eq!(member["type"], "integer", "{schema}");
    let schema_takes = member["minimum"]
        .as_u64()
        .is_some_and(|min| lease_ttl >= min)
        && member["maximum"]
            .as_u64()
            .is_some_and(|max| lease_ttl <= max);
    let mut value = deploy();
    value["lease_ttl"] = json!(lease_ttl);
    let wire_takes = parse(value).is_ok_and(|input| {
        input.lease_ttl == Some(lease_ttl) && validate_workload_deploy(&input).is_ok()
    });
    assert_eq!(
        schema_takes, wire_takes,
        "{lease_ttl}: the schema and the wire crate disagree"
    );
    if !wire_takes {
        let mut value = deploy();
        value["lease_ttl"] = json!(lease_ttl);
        if let Ok(input) = parse(value) {
            assert_eq!(validate_workload_deploy(&input), Err("lease_ttl"));
        }
    }
    wire_takes
}

#[test]
fn lease_ttl_takes_1000_and_refuses_999() {
    assert_eq!(MIN_LEASE_TTL_MS, 1_000);
    assert!(lease_ttl_is_taken(1_000));
    assert!(!lease_ttl_is_taken(999));
}

#[test]
fn lease_ttl_takes_86400000_and_refuses_86400001() {
    assert_eq!(MAX_LEASE_TTL_MS, 86_400_000);
    assert!(lease_ttl_is_taken(86_400_000));
    assert!(!lease_ttl_is_taken(86_400_001));
}

/// A regression guard: a `never` deploy without `lease_ttl` hashes as it did on bundle
/// `0.33.0`. The literal was computed on main at `10b5607e5`, before bundle `0.34.0`.
#[test]
fn a_never_deploy_hashes_as_on_0_33_0() {
    const ON_0_33_0: &str = "59f2cd668b9c67a9cf5dbef9bd056cb4817ea8380f55a47619a48e0cae8da3f7";
    let raw = deploy();
    let typed = serde_json::to_value(parse(raw.clone()).expect("parses")).expect("serializes");
    for value in [&raw, &typed] {
        assert_eq!(
            canonical_request_hash_v2("POST", "/v1/workloads", value, None).expect("hashes"),
            ON_0_33_0
        );
    }
}

// ---------------------------------------------------------------------------------------------
// Bundle 0.35.0: the user a run is mapped to and the signal and grace that stop it (ADR 0059
// decisions 5 and 6, ADR 0056 decision 5).
// ---------------------------------------------------------------------------------------------

/// A document of bundle `0.35.0`, read from its released bytes.
fn bundle_0_35_0(path: &str) -> serde_json::Value {
    let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../contracts/substrate-wire/0.35.0")
        .join(path);
    serde_json::from_slice(
        &std::fs::read(&path).unwrap_or_else(|error| panic!("{}: {error}", path.display())),
    )
    .unwrap_or_else(|error| panic!("{}: {error}", path.display()))
}

/// The schema of the deploy member at `pointer` in bundle `0.35.0`, a reference into
/// `common.json` followed.
fn deploy_member_0_35_0(pointer: &str) -> serde_json::Value {
    let common = bundle_0_35_0("schemas/common.json");
    let resolved = |schema: serde_json::Value| {
        let mut schema = schema;
        while let Some(reference) = schema.get("$ref").and_then(serde_json::Value::as_str) {
            let target = reference
                .strip_prefix("../common.json#")
                .or_else(|| reference.strip_prefix('#'))
                .unwrap_or_else(|| panic!("a reference outside common.json: {reference}"));
            schema = common
                .pointer(target)
                .unwrap_or_else(|| panic!("{reference} names no definition"))
                .clone();
        }
        schema
    };
    let mut schema = resolved(bundle_0_35_0("schemas/inputs/workloads-deploy.json"));
    for segment in pointer.split('/').skip(1) {
        let next = schema
            .get(segment)
            .unwrap_or_else(|| panic!("the deploy schema has no {segment} at {pointer}: {schema}"))
            .clone();
        schema = resolved(next);
    }
    schema
}

/// Whether the integer schema `member` takes `value`.
fn integer_schema_takes(member: &serde_json::Value, value: u64) -> bool {
    assert_eq!(member["type"], "integer", "{member}");
    member["minimum"].as_u64().is_some_and(|min| value >= min)
        && member["maximum"].as_u64().is_some_and(|max| value <= max)
}

/// Whether the deploy of bundle `0.35.0` and the wire crate both take `deploy()` with `member`
/// set to `value`; they must agree, and a refusal of a deploy that parses names `address`.
fn deploy_is_taken(
    member: &str,
    value: serde_json::Value,
    schema_takes: bool,
    address: &str,
) -> bool {
    let mut raw = deploy();
    raw[member] = value;
    let value = raw[member].clone();
    let wire_takes = parse(raw.clone()).is_ok_and(|input| {
        validate_workload_deploy(&input).is_ok()
            && serde_json::to_value(&input).expect("serializes") == raw
    });
    assert_eq!(
        schema_takes, wire_takes,
        "{member} {value}: the 0.35.0 schema and the wire crate disagree"
    );
    if !wire_takes && let Ok(input) = parse(raw) {
        assert_eq!(
            validate_workload_deploy(&input),
            Err(address),
            "{member} {value}"
        );
    }
    wire_takes
}

/// `stop.grace_ms` is taken from 0 to [`MAX_WORKLOAD_STOP_GRACE_MS`] (300,000) and refused above,
/// by the `0.35.0` deploy schema and by the wire crate alike.
#[test]
fn a_deploy_takes_grace_300000_and_refuses_300001() {
    assert_eq!(MAX_WORKLOAD_STOP_GRACE_MS, 300_000);
    let member = deploy_member_0_35_0("/properties/stop/properties/grace_ms");
    for grace in [0, 300_000, 300_001] {
        let taken = deploy_is_taken(
            "stop",
            json!({ "grace_ms": grace }),
            integer_schema_takes(&member, grace),
            "stop.grace_ms",
        );
        assert_eq!(taken, grace <= 300_000, "{grace}");
    }
}

/// `user.uid` and `user.gid` are each taken from 0 to 2,147,483,647 and refused from
/// 2,147,483,648, which bubblewrap refuses as `--uid` or `--gid`, up to the largest `u32`.
#[test]
fn a_deploy_takes_uid_2147483647_and_refuses_2147483648() {
    assert_eq!(MAX_WORKLOAD_USER_ID, 2_147_483_647);
    for id in ["uid", "gid"] {
        let member = deploy_member_0_35_0(&format!("/properties/user/properties/{id}"));
        for value in [0_u64, 2_147_483_647, 2_147_483_648, 4_294_967_295] {
            let mut user = json!({ "uid": 4321, "gid": 4321 });
            user[id] = json!(value);
            let taken = deploy_is_taken(
                "user",
                user,
                integer_schema_takes(&member, value),
                if id == "uid" { "user.uid" } else { "user.gid" },
            );
            assert_eq!(taken, value <= 2_147_483_647, "{id} {value}");
        }
    }
}

/// `stop.signal` is one of the six signals of the slice: `SIGUSR2` is taken, `SIGKILL` refused.
#[test]
fn a_deploy_takes_sigusr2_and_refuses_sigkill() {
    let member = deploy_member_0_35_0("/properties/stop/properties/signal");
    let six = json!([
        "SIGTERM", "SIGINT", "SIGQUIT", "SIGHUP", "SIGUSR1", "SIGUSR2"
    ]);
    assert_eq!(member["enum"], six, "{member}");
    assert_eq!(
        serde_json::to_value(WorkloadStopSignal::ALL).expect("serializes"),
        six
    );
    for (signal, taken) in [("SIGUSR2", true), ("SIGKILL", false)] {
        let schema_takes = member["enum"]
            .as_array()
            .is_some_and(|signals| signals.contains(&json!(signal)));
        assert_eq!(
            deploy_is_taken(
                "stop",
                json!({ "signal": signal }),
                schema_takes,
                "stop.signal"
            ),
            taken,
            "{signal}"
        );
    }
}

/// A regression guard: a deploy without `user` and `stop` hashes as it did on bundle `0.34.0`.
/// The literal was computed on main at `331992d9d`, before bundle `0.35.0`, by
/// `canonical_request_hash_v2` of the raw deploy and of its typed form.
#[test]
fn a_deploy_without_user_or_stop_hashes_as_on_0_34_0() {
    const ON_0_34_0: &str = "1fa29dafb28eb4200c459a5d230b8e3720aaf58a99af3ca2d89de7e6abe1dcbd";
    let mut raw = deploy();
    raw["cwd"] = json!("/srv");
    raw["restart"] = json!("on-failure");
    raw["lease_ttl"] = json!(60_000);
    let typed = serde_json::to_value(parse(raw.clone()).expect("parses")).expect("serializes");
    assert_eq!(typed, raw, "the typed form adds no member");
    for value in [&raw, &typed] {
        assert_eq!(
            canonical_request_hash_v2("POST", "/v1/workloads", value, None).expect("hashes"),
            ON_0_34_0
        );
    }
}

#[test]
fn a_workload_transition_carries_no_environment() {
    let observation = serde_json::to_value(WorkloadTransition {
        workload: "wl_1".to_owned(),
        state: None,
        restarts: 0,
        last_exit: None,
        refusal: Some("image.archive-unserved".to_owned()),
    })
    .expect("serializes");
    let members = observation
        .as_object()
        .expect("object")
        .keys()
        .cloned()
        .collect::<Vec<_>>();
    assert_eq!(
        members,
        ["last_exit", "refusal", "restarts", "state", "workload"]
    );
}

mod adversary_user_stop;
