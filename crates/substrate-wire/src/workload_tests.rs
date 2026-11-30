//! The workload family of ADR 0056, first slice (bundle `0.33.0`): the wire half.

use serde_json::json;

use crate::{
    Event, EventCause, MAX_WORKLOAD_ID_CHARS, MAX_WORKLOAD_LOG_BYTES, MAX_WORKLOAD_LOG_LINE_BYTES,
    MAX_WORKLOAD_LOG_READ_BYTES, MAX_WORKLOADS_PER_DEPLOYMENT, MAX_WORKLOADS_PER_SUBJECT,
    PROCESS_STOP_GRACE_MS, WORKLOAD_BACKOFF_BASE_MS, WORKLOAD_BACKOFF_MAX_MS,
    WORKLOAD_CPU_OVER_CEILING, WORKLOAD_EVENT_TRANSITIONS, WORKLOAD_LIMIT, WORKLOAD_NAME_TAKEN,
    WORKLOAD_NOT_FOUND, WORKLOAD_NOT_STOPPED, WORKLOAD_REFUSALS, WORKLOAD_STOP_GRACE_MS,
    WORKLOAD_SUPERVISED_FACT, WORKLOAD_UNSERVED, WorkloadDeployInput, WorkloadExitCause,
    WorkloadLastExit, WorkloadState, WorkloadTransition, valid_workload_id,
    validate_workload_deploy, workload_backoff_ms, workload_refusal,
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

#[test]
fn a_restart_other_than_never_is_not_a_deploy_of_this_slice() {
    for restart in ["on-failure", "always", "sometimes"] {
        let mut value = deploy();
        value["restart"] = json!(restart);
        assert!(parse(value).is_err(), "{restart}");
    }
}

#[test]
fn an_exec_limit_or_a_lease_is_not_a_deploy_of_this_slice() {
    for member in ["timeout_ms", "cpu_millis", "output_bytes"] {
        let mut value = deploy();
        value["limits"][member] = json!(1_000);
        assert!(parse(value).is_err(), "{member}");
    }
    let mut value = deploy();
    value["lease_ttl"] = json!(60_000);
    assert!(parse(value).is_err());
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
    assert_eq!(WORKLOAD_EVENT_TRANSITIONS.len(), 7);
    for name in WORKLOAD_EVENT_TRANSITIONS {
        let valid = event(name, "workload", "wl_1", observation.clone());
        assert_eq!(valid.validate_closed_shape(), Ok(()), "{name}");
        let other_resource = event(name, "workload", "wl_2", observation.clone());
        assert!(other_resource.validate_closed_shape().is_err(), "{name}");
        let other_kind = event(name, "process", "wl_1", observation.clone());
        assert!(other_kind.validate_closed_shape().is_err(), "{name}");
    }
    let next_slice = event("workload.backoff", "workload", "wl_1", observation);
    assert!(next_slice.validate_closed_shape().is_err());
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
