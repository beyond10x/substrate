//! The supervised workloads of ADR 0056, first slice, published by `substrate-wire/0.33.0` and
//! held by every later bundle.
//!
//! A workload is a long-lived run of one program from one image, confined as an exec on the host
//! driver and supervised by the daemon until it is stopped. The bundle adds seven routes under the
//! `exec` scope, the `workload.supervised` fact, and one vector for each of the six refusals of
//! [`wire::WORKLOAD_REFUSALS`]. The renderer binds no new `$wire` constant, so this module holds
//! each published value to its `substrate_wire` constant: the name and id bounds, the refusals to
//! their rows, and, for `0.33.0` alone, the restart enum (`never` only, `0.34.0` widens it), the
//! absence of `lease_ttl` and `secret_slots`, and the bounds its client-visible changes state.
//!
//! `substrate-wire/0.34.0` and every later bundle add restart by policy and the lease: the enum of
//! the three policies, `lease_ttl` within [`wire::MIN_LEASE_TTL_MS`]..=[`wire::MAX_LEASE_TTL_MS`],
//! the routes `workloads.restart` and `workloads.lease.renew` with a not-found vector each, and,
//! for `0.34.0` alone, its predecessor, its route counts and the restart bounds its changes state.

use serde_json::{Value, json};
use substrate_wire as wire;

use super::{Tree, json_at};

const VERSION: &str = "0.33.0";
const PREDECESSOR: &str = "0.32.0";
/// The routes of `0.32.0`, which `0.33.0` preserves.
const ROUTES_OF_0_32_0: u64 = 51;
/// The routes `0.33.0` adds.
const ADDED_ROUTES: u64 = 7;

const BUNDLE: &str = "bundle.json";
const CAPABILITY: &str = "schemas/capability.json";
const COMMON: &str = "schemas/common.json";
const COMPATIBILITY: &str = "compatibility.json";
const COVERAGE: &str = "coverage.json";
const OPERATIONS: &str = "operations.json";
const DEPLOY: &str = "schemas/inputs/workloads-deploy.json";
const RESTART: &str = "schemas/inputs/workloads-restart.json";
const LEASE_RENEW: &str = "schemas/inputs/workloads-lease-renew.json";

/// The bundle of restart by policy and the lease.
const POLICY_VERSION: &str = "0.34.0";
/// The routes of `0.33.0`, which `0.34.0` preserves.
const ROUTES_OF_0_33_0: u64 = ROUTES_OF_0_32_0 + ADDED_ROUTES;
/// The routes `0.34.0` adds.
const POLICY_ADDED_ROUTES: u64 = 2;

/// The two routes of `0.34.0`: id, method, path.
const POLICY_ROUTES: [(&str, &str, &str); 2] = [
    (
        "workloads.restart",
        "POST",
        "/v1/workloads/{workload_id}/restart",
    ),
    (
        "workloads.lease.renew",
        "POST",
        "/v1/workloads/{workload_id}/lease/renew",
    ),
];

/// The not-found vector of each route of `0.34.0`: its path, its address and its recorded state.
const POLICY_REFUSAL_VECTORS: [(&str, &str, Option<&str>); 2] = [
    (
        "vectors/http/workload-restart-of-no-workload-is-not-found.json",
        "workload",
        Some("refused"),
    ),
    (
        "vectors/http/workload-lease-renew-of-no-workload-is-not-found.json",
        "workload",
        Some("refused"),
    ),
];

/// The coverage requirements every route and refusal vector of this module is evidence of.
const ROUTES_REQUIREMENT: &str = "workload.routes";
const REFUSALS_REQUIREMENT: &str = "workload.refusals";

/// The seven routes: id, method, path.
const ROUTES: [(&str, &str, &str); 7] = [
    ("workloads.deploy", "POST", "/v1/workloads"),
    ("workloads.list", "GET", "/v1/workloads"),
    ("workloads.get", "GET", "/v1/workloads/{workload_id}"),
    ("workloads.stop", "POST", "/v1/workloads/{workload_id}/stop"),
    (
        "workloads.start",
        "POST",
        "/v1/workloads/{workload_id}/start",
    ),
    ("workloads.delete", "DELETE", "/v1/workloads/{workload_id}"),
    ("workloads.logs", "GET", "/v1/workloads/{workload_id}/logs"),
];

/// One vector per row of [`wire::WORKLOAD_REFUSALS`], in its order: its path, the address it
/// answers at, and the recorded state of its operation (none for a read).
const REFUSAL_VECTORS: [(&str, &str, Option<&str>); 6] = [
    (
        "vectors/http/workload-deploy-without-the-fact-is-unserved.json",
        "workload",
        Some("refused"),
    ),
    (
        "vectors/http/workload-deploy-beyond-32-workloads-is-a-limit.json",
        "workload",
        Some("refused"),
    ),
    (
        "vectors/http/workload-deploy-over-the-cpu-ceiling-is-refused.json",
        "limits.cpu_millicores",
        Some("refused"),
    ),
    (
        "vectors/http/workload-deploy-of-a-name-in-use-is-taken.json",
        "name",
        Some("refused"),
    ),
    (
        "vectors/http/workload-get-of-no-workload-is-not-found.json",
        "workload",
        None,
    ),
    (
        "vectors/http/workload-delete-of-a-running-workload-is-not-stopped.json",
        "workload",
        Some("refused"),
    ),
];

/// Which input states which refusal, and the bundle from which on it does: the workload rows by
/// [`wire::workload_refusal`], the image rows a deploy earns by [`wire::image_refusal`].
const INPUT_REFUSALS: [(&str, &[&str], &str); 8] = [
    (
        DEPLOY,
        &[
            wire::WORKLOAD_UNSERVED,
            wire::WORKLOAD_LIMIT,
            wire::WORKLOAD_CPU_OVER_CEILING,
            wire::WORKLOAD_NAME_TAKEN,
            wire::IMAGE_NOT_FOUND,
            wire::IMAGE_ARCHIVE_UNSERVED,
        ],
        VERSION,
    ),
    (
        "schemas/inputs/workloads-get.json",
        &[wire::WORKLOAD_NOT_FOUND],
        VERSION,
    ),
    (
        "schemas/inputs/workloads-stop.json",
        &[wire::WORKLOAD_NOT_FOUND],
        VERSION,
    ),
    (
        "schemas/inputs/workloads-start.json",
        &[wire::WORKLOAD_NOT_FOUND],
        VERSION,
    ),
    (
        "schemas/inputs/workloads-logs.json",
        &[wire::WORKLOAD_NOT_FOUND],
        VERSION,
    ),
    (
        "schemas/inputs/workloads-delete.json",
        &[wire::WORKLOAD_NOT_FOUND, wire::WORKLOAD_NOT_STOPPED],
        VERSION,
    ),
    (RESTART, &[wire::WORKLOAD_NOT_FOUND], POLICY_VERSION),
    (LEASE_RENEW, &[wire::WORKLOAD_NOT_FOUND], POLICY_VERSION),
];

/// Whether `version` is the bundle that introduced workloads: `0.33.0` only.
pub(super) fn binds(version: &str) -> bool {
    version == VERSION
}

/// Whether workloads bind `version`: `0.33.0` and every later bundle.
pub(super) fn applies_to(version: &str) -> bool {
    at_least(version, (0, 33, 0))
}

/// Whether `version` is the bundle that introduced restart by policy and the lease: `0.34.0`
/// only.
pub(super) fn binds_policy(version: &str) -> bool {
    version == POLICY_VERSION
}

/// Whether restart by policy and the lease bind `version`: `0.34.0` and every later bundle.
pub(super) fn policy_applies_to(version: &str) -> bool {
    at_least(version, (0, 34, 0))
}

fn at_least(version: &str, floor: (u64, u64, u64)) -> bool {
    let mut parts = version.split('.').map(str::parse::<u64>);
    match (parts.next(), parts.next(), parts.next(), parts.next()) {
        (Some(Ok(major)), Some(Ok(minor)), Some(Ok(patch)), None) => (major, minor, patch) >= floor,
        _ => false,
    }
}

/// Every check of the additions of `version`, `0.33.0` or a later bundle; from `0.34.0` on, those
/// of restart by policy and the lease too.
pub(super) fn check(version: &str, released: &Tree, failures: &mut Vec<String>) {
    check_fact(released, failures);
    check_routes(released, failures);
    check_bounds(released, failures);
    check_input_refusals(version, released, failures);
    check_refusal_vectors(released, failures);
    check_coverage(released, failures);
    if policy_applies_to(version) {
        check_policy_routes(released, failures);
        check_policy_restart(released, failures);
        check_lease_ttl(released, failures);
        for (path, address, recorded) in POLICY_REFUSAL_VECTORS {
            let not_found = wire::workload_refusal(wire::WORKLOAD_NOT_FOUND)
                .expect("the wire crate publishes the row");
            check_refusal_vector(released, &not_found, path, address, recorded, failures);
            check_covers(released, path, failures);
        }
    }
}

/// What only `0.34.0` states: its predecessor, its route counts and the restart bounds and routes
/// its client-visible changes state.
pub(super) fn check_policy_introduction(released: &Tree, failures: &mut Vec<String>) {
    if let Some(bundle) = json_at(released, BUNDLE, failures) {
        for (member, expected) in [
            ("predecessor", json!(VERSION)),
            ("kind", json!("additive-v1")),
            ("adds_routes", json!(POLICY_ADDED_ROUTES)),
            ("preserves_routes", json!(ROUTES_OF_0_33_0)),
        ] {
            let stated = bundle.pointer(&format!("/compatibility/{member}"));
            if stated != Some(&expected) {
                failures.push(format!(
                    "{BUNDLE}: compatibility.{member} is {}, and {POLICY_VERSION} states {expected}",
                    stated.unwrap_or(&Value::Null)
                ));
            }
        }
    }
    let routes = operations(released, failures).len() as u64;
    if routes != ROUTES_OF_0_33_0 + POLICY_ADDED_ROUTES {
        failures.push(format!(
            "{OPERATIONS}: {routes} routes, and {POLICY_VERSION} serves the {ROUTES_OF_0_33_0} of \
             {VERSION} and {POLICY_ADDED_ROUTES} more"
        ));
    }
    check_policy_changes(released, failures);
}

/// What only `0.33.0` states: its predecessor, its route counts, the restart enum of the first
/// slice, the members it does not serve yet, and its client-visible changes.
pub(super) fn check_introduction(released: &Tree, failures: &mut Vec<String>) {
    if let Some(bundle) = json_at(released, BUNDLE, failures) {
        for (member, expected) in [
            ("predecessor", json!(PREDECESSOR)),
            ("kind", json!("additive-v1")),
            ("adds_routes", json!(ADDED_ROUTES)),
            ("preserves_routes", json!(ROUTES_OF_0_32_0)),
        ] {
            let stated = bundle.pointer(&format!("/compatibility/{member}"));
            if stated != Some(&expected) {
                failures.push(format!(
                    "{BUNDLE}: compatibility.{member} is {}, and {VERSION} states {expected}",
                    stated.unwrap_or(&Value::Null)
                ));
            }
        }
    }
    let routes = operations(released, failures).len() as u64;
    if routes != ROUTES_OF_0_32_0 + ADDED_ROUTES {
        failures.push(format!(
            "{OPERATIONS}: {routes} routes, and {VERSION} serves the {ROUTES_OF_0_32_0} of \
             {PREDECESSOR} and {ADDED_ROUTES} more"
        ));
    }
    check_restart(released, failures);
    check_unserved_members(released, failures);
    check_changes(released, failures);
}

fn operations(released: &Tree, failures: &mut Vec<String>) -> Vec<Value> {
    json_at(released, OPERATIONS, failures)
        .and_then(|operations| {
            operations
                .get("operations")
                .and_then(Value::as_array)
                .cloned()
        })
        .unwrap_or_default()
}

fn class_of(class: wire::ErrorClass) -> Value {
    serde_json::to_value(class).unwrap_or(Value::Null)
}

/// The row of `code`: a workload row, or an image row a deploy earns.
fn row_of(code: &str) -> Option<(u16, Value, Option<&'static str>)> {
    if let Some(refusal) = wire::workload_refusal(code) {
        return Some((
            refusal.status,
            class_of(refusal.class),
            Some(refusal.message),
        ));
    }
    wire::image_refusal(code)
        .map(|refusal| (refusal.status, class_of(refusal.class), refusal.message))
}

/// The fact is `true` only, never an object or `false`.
fn check_fact(released: &Tree, failures: &mut Vec<String>) {
    let Some(capability) = json_at(released, CAPABILITY, failures) else {
        return;
    };
    let fact = wire::WORKLOAD_SUPERVISED_FACT;
    match capability.pointer(&format!("/properties/facts/properties/{fact}")) {
        None => failures.push(format!("{CAPABILITY}: no {fact} fact")),
        Some(stated) if stated.get("const") != Some(&json!(true)) => {
            failures.push(format!("{CAPABILITY}: {fact} is not the constant true"));
        }
        Some(_) => {}
    }
}

/// Each route is served at its method and path under the `exec` scope.
fn check_routes(released: &Tree, failures: &mut Vec<String>) {
    let operations = operations(released, failures);
    for (id, method, path) in ROUTES {
        let Some(operation) = operations
            .iter()
            .find(|operation| operation.get("id") == Some(&json!(id)))
        else {
            failures.push(format!("{OPERATIONS}: no {id} route"));
            continue;
        };
        for (member, expected) in [
            ("method", json!(method)),
            ("path", json!(path)),
            ("required_scope", json!("exec")),
        ] {
            let stated = operation.get(member);
            if stated != Some(&expected) {
                failures.push(format!(
                    "{OPERATIONS}: {id}.{member} is {}, and the daemon serves {expected}",
                    stated.unwrap_or(&Value::Null)
                ));
            }
        }
    }
}

/// The name and the id are bounded by their wire constants.
fn check_bounds(released: &Tree, failures: &mut Vec<String>) {
    let Some(common) = json_at(released, COMMON, failures) else {
        return;
    };
    for (def, expected, constant) in [
        (
            "workload-name",
            wire::MAX_WORKLOAD_NAME_BYTES,
            "MAX_WORKLOAD_NAME_BYTES",
        ),
        (
            "workload-id",
            wire::MAX_WORKLOAD_ID_CHARS,
            "MAX_WORKLOAD_ID_CHARS",
        ),
    ] {
        let stated = common.pointer(&format!("/$defs/{def}/maxLength"));
        if stated != Some(&json!(expected)) {
            failures.push(format!(
                "{COMMON}: {def}.maxLength is {}, and {constant} is {expected}",
                stated.unwrap_or(&Value::Null)
            ));
        }
    }
    let pattern = common.pointer("/$defs/workload-id/pattern");
    let prefixed = pattern
        .and_then(Value::as_str)
        .is_some_and(|pattern| pattern.starts_with(&format!("^{}", wire::WORKLOAD_ID_PREFIX)));
    if !prefixed {
        failures.push(format!(
            "{COMMON}: workload-id.pattern is {}, and an id starts with {}",
            pattern.unwrap_or(&Value::Null),
            wire::WORKLOAD_ID_PREFIX
        ));
    }
}

/// The restart enum of `0.33.0` is `never` alone, the variants of [`wire::WorkloadRestart`].
fn check_restart(released: &Tree, failures: &mut Vec<String>) {
    let Some(common) = json_at(released, COMMON, failures) else {
        return;
    };
    let admitted = json!([wire::WorkloadRestart::Never]);
    let stated = common.pointer("/$defs/workload-restart/enum");
    if stated != Some(&admitted) {
        failures.push(format!(
            "{COMMON}: workload-restart is {}, and {VERSION} admits {admitted}",
            stated.unwrap_or(&Value::Null)
        ));
    }
}

/// The deploy of `0.33.0` has no lease, no secret slots, no timeout and no CPU budget.
fn check_unserved_members(released: &Tree, failures: &mut Vec<String>) {
    let Some(input) = json_at(released, DEPLOY, failures) else {
        return;
    };
    if input.get("additionalProperties") != Some(&json!(false)) {
        failures.push(format!("{DEPLOY}: admits members it does not name"));
    }
    for member in ["lease_ttl", "secret_slots", "timeout_ms", "cpu_millis"] {
        if input.pointer(&format!("/properties/{member}")).is_some() {
            failures.push(format!(
                "{DEPLOY}: names {member}, and {VERSION} serves none"
            ));
        }
    }
    if let Some(common) = json_at(released, COMMON, failures) {
        let limits = common.pointer("/$defs/workload-limits");
        if limits.and_then(|limits| limits.get("additionalProperties")) != Some(&json!(false)) {
            failures.push(format!(
                "{COMMON}: workload-limits admits members it does not name"
            ));
        }
        for member in ["timeout_ms", "cpu_millis"] {
            if limits
                .and_then(|limits| limits.pointer(&format!("/properties/{member}")))
                .is_some()
            {
                failures.push(format!(
                    "{COMMON}: workload-limits names {member}, and a workload has none"
                ));
            }
        }
    }
}

/// The client-visible changes state the ADR, the preserved routes, the fact, every bound and every
/// refusal with its status.
fn check_changes(released: &Tree, failures: &mut Vec<String>) {
    let Some(compatibility) = json_at(released, COMPATIBILITY, failures) else {
        return;
    };
    let changes: Vec<&str> = compatibility
        .get("client_visible_changes")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .collect();
    let states = |named: &str| changes.iter().any(|change| change.contains(named));
    let mut named = vec![
        "ADR 0056".to_owned(),
        format!("the {ROUTES_OF_0_32_0} routes of {PREDECESSOR}"),
        wire::WORKLOAD_SUPERVISED_FACT.to_owned(),
    ];
    named.extend(ROUTES.iter().map(|(id, _, _)| (*id).to_owned()));
    named.extend(
        wire::WORKLOAD_REFUSALS
            .iter()
            .map(|refusal| format!("{} ({}", refusal.code, refusal.status)),
    );
    for named in named {
        if !states(&named) {
            failures.push(format!(
                "{COMPATIBILITY}: client_visible_changes must state {named}"
            ));
        }
    }
    for (constant, value) in [
        ("WORKLOAD_STOP_GRACE_MS", wire::WORKLOAD_STOP_GRACE_MS),
        ("WORKLOAD_BACKOFF_BASE_MS", wire::WORKLOAD_BACKOFF_BASE_MS),
        ("WORKLOAD_BACKOFF_MAX_MS", wire::WORKLOAD_BACKOFF_MAX_MS),
        ("MAX_WORKLOAD_LOG_BYTES", wire::MAX_WORKLOAD_LOG_BYTES),
        (
            "MAX_WORKLOAD_LOG_READ_BYTES",
            wire::MAX_WORKLOAD_LOG_READ_BYTES,
        ),
        ("MAX_WORKLOADS_PER_SUBJECT", wire::MAX_WORKLOADS_PER_SUBJECT),
        (
            "MAX_WORKLOADS_PER_DEPLOYMENT",
            wire::MAX_WORKLOADS_PER_DEPLOYMENT,
        ),
    ] {
        if !states(&format!("{constant} ({value}")) && !states(&format!("{constant} {value}")) {
            failures.push(format!(
                "{COMPATIBILITY}: client_visible_changes must state {constant} ({value})"
            ));
        }
    }
}

/// Each input lists the refusals of this module it can earn, each as its row publishes it.
fn check_input_refusals(version: &str, released: &Tree, failures: &mut Vec<String>) {
    for (path, codes, since) in INPUT_REFUSALS {
        if !at_least(version, triple(since)) {
            continue;
        }
        let Some(input) = json_at(released, path, failures) else {
            continue;
        };
        let listed = input
            .get("x-b10x-refusals")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default();
        for code in codes {
            let Some((status, class, _)) = row_of(code) else {
                failures.push(format!("{path}: {code} has no row of the wire crate"));
                continue;
            };
            let expected = json!({"class": class, "code": code, "status": status});
            if !listed.contains(&expected) {
                failures.push(format!("{path}: x-b10x-refusals does not list {expected}"));
            }
        }
    }
}

/// Each refusal vector answers its row's code, status, class and message at its address, and
/// states the recorded state of its operation.
fn check_refusal_vectors(released: &Tree, failures: &mut Vec<String>) {
    for (refusal, (path, address, recorded)) in wire::WORKLOAD_REFUSALS.iter().zip(REFUSAL_VECTORS)
    {
        check_refusal_vector(released, refusal, path, address, recorded, failures);
    }
}

/// One refusal vector answers `refusal` at `address`, and states `recorded` where given.
fn check_refusal_vector(
    released: &Tree,
    refusal: &wire::WorkloadRefusal,
    path: &str,
    address: &str,
    recorded: Option<&str>,
    failures: &mut Vec<String>,
) {
    let Some(vector) = json_at(released, path, failures) else {
        return;
    };
    let error = vector.pointer("/expected/response/body/error");
    let stated = |member: &str| error.and_then(|error| error.get(member));
    for (member, expected) in [
        ("code", json!(refusal.code)),
        ("class", class_of(refusal.class)),
        ("address", json!(address)),
        ("retriable", json!(false)),
        ("message", json!(refusal.message)),
    ] {
        if stated(member) != Some(&expected) {
            failures.push(format!(
                "{path}: error.{member} is {}, and its row answers {expected}",
                stated(member).unwrap_or(&Value::Null)
            ));
        }
    }
    let status = vector.pointer("/expected/response/status");
    if status != Some(&json!(refusal.status)) {
        failures.push(format!(
            "{path}: answers status {}, and its row answers {}",
            status.unwrap_or(&Value::Null),
            refusal.status
        ));
    }
    if let Some(recorded) = recorded
        && !states(&vector, "/probes/operation_state", &json!(recorded))
    {
        failures.push(format!(
            "{path}: does not state /probes/operation_state \"{recorded}\""
        ));
    }
}

/// `version` as its three numbers; one that is not is no floor of any.
fn triple(version: &str) -> (u64, u64, u64) {
    let mut parts = version
        .split('.')
        .map(|part| part.parse::<u64>().unwrap_or(u64::MAX));
    (
        parts.next().unwrap_or(u64::MAX),
        parts.next().unwrap_or(u64::MAX),
        parts.next().unwrap_or(u64::MAX),
    )
}

/// Each route of `0.34.0` is served at its method and path under the `exec` scope.
fn check_policy_routes(released: &Tree, failures: &mut Vec<String>) {
    let operations = operations(released, failures);
    for (id, method, path) in POLICY_ROUTES {
        let Some(operation) = operations
            .iter()
            .find(|operation| operation.get("id") == Some(&json!(id)))
        else {
            failures.push(format!("{OPERATIONS}: no {id} route"));
            continue;
        };
        for (member, expected) in [
            ("method", json!(method)),
            ("path", json!(path)),
            ("required_scope", json!("exec")),
        ] {
            let stated = operation.get(member);
            if stated != Some(&expected) {
                failures.push(format!(
                    "{OPERATIONS}: {id}.{member} is {}, and the daemon serves {expected}",
                    stated.unwrap_or(&Value::Null)
                ));
            }
        }
    }
}

/// The restart enum is the three policies of [`wire::WorkloadRestart`], in its order.
fn check_policy_restart(released: &Tree, failures: &mut Vec<String>) {
    let Some(common) = json_at(released, COMMON, failures) else {
        return;
    };
    let admitted = json!([
        wire::WorkloadRestart::Never,
        wire::WorkloadRestart::OnFailure,
        wire::WorkloadRestart::Always
    ]);
    let stated = common.pointer("/$defs/workload-restart/enum");
    if stated != Some(&admitted) {
        failures.push(format!(
            "{COMMON}: workload-restart is {}, and the wire crate admits {admitted}",
            stated.unwrap_or(&Value::Null)
        ));
    }
}

/// The deploy's `lease_ttl` is an integer within the wire crate's lease bounds.
fn check_lease_ttl(released: &Tree, failures: &mut Vec<String>) {
    let Some(input) = json_at(released, DEPLOY, failures) else {
        return;
    };
    let Some(lease_ttl) = input.pointer("/properties/lease_ttl") else {
        failures.push(format!("{DEPLOY}: names no lease_ttl"));
        return;
    };
    for (member, expected, constant) in [
        ("type", json!("integer"), "the wire type"),
        ("minimum", json!(wire::MIN_LEASE_TTL_MS), "MIN_LEASE_TTL_MS"),
        ("maximum", json!(wire::MAX_LEASE_TTL_MS), "MAX_LEASE_TTL_MS"),
    ] {
        let stated = lease_ttl.get(member);
        if stated != Some(&expected) {
            failures.push(format!(
                "{DEPLOY}: lease_ttl.{member} is {}, and {constant} is {expected}",
                stated.unwrap_or(&Value::Null)
            ));
        }
    }
}

/// The client-visible changes of `0.34.0` state the ADR, the preserved routes, both new routes,
/// the two policies, the new state and cause, and the restart bounds.
fn check_policy_changes(released: &Tree, failures: &mut Vec<String>) {
    let Some(compatibility) = json_at(released, COMPATIBILITY, failures) else {
        return;
    };
    let changes: Vec<&str> = compatibility
        .get("client_visible_changes")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .collect();
    let states = |named: &str| changes.iter().any(|change| change.contains(named));
    let mut named = vec![
        "ADR 0056".to_owned(),
        format!("the {ROUTES_OF_0_33_0} routes of {VERSION}"),
        "on-failure".to_owned(),
        "always".to_owned(),
        "backoff".to_owned(),
        "lease_ttl".to_owned(),
        "lease-expired".to_owned(),
    ];
    named.extend(POLICY_ROUTES.iter().map(|(id, _, _)| (*id).to_owned()));
    for named in named {
        if !states(&named) {
            failures.push(format!(
                "{COMPATIBILITY}: client_visible_changes must state {named}"
            ));
        }
    }
    for (constant, value) in [
        ("WORKLOAD_STABLE_MS", wire::WORKLOAD_STABLE_MS),
        (
            "MAX_WORKLOAD_CONSECUTIVE_RESTARTS",
            u64::from(wire::MAX_WORKLOAD_CONSECUTIVE_RESTARTS),
        ),
    ] {
        if !states(&format!("{constant} ({value}")) && !states(&format!("{constant} {value}")) {
            failures.push(format!(
                "{COMPATIBILITY}: client_visible_changes must state {constant} ({value})"
            ));
        }
    }
}

/// The vector at `path` is evidence of the refusals requirement.
fn check_covers(released: &Tree, path: &str, failures: &mut Vec<String>) {
    let covers = released
        .get(path)
        .and_then(|bytes| serde_json::from_slice::<Value>(bytes).ok())
        .and_then(|vector| vector.get("covers").cloned())
        .and_then(|covers| covers.as_array().cloned())
        .is_some_and(|covers| covers.contains(&json!(REFUSALS_REQUIREMENT)));
    if !covers {
        failures.push(format!("{path}: does not cover {REFUSALS_REQUIREMENT}"));
    }
}

fn states(vector: &Value, actual: &str, expected: &Value) -> bool {
    vector
        .get("postconditions")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .any(|condition| {
            condition.get("actual") == Some(&json!(actual))
                && condition.get("operator") == Some(&json!("equals"))
                && condition.get("expected") == Some(expected)
        })
}

/// Both requirements are declared, and every refusal vector is evidence of the refusals.
fn check_coverage(released: &Tree, failures: &mut Vec<String>) {
    let Some(coverage) = json_at(released, COVERAGE, failures) else {
        return;
    };
    for requirement in [ROUTES_REQUIREMENT, REFUSALS_REQUIREMENT] {
        let declared = coverage
            .get("requirements")
            .and_then(Value::as_array)
            .is_some_and(|requirements| {
                requirements.iter().any(|entry| {
                    entry == requirement
                        || entry.get("id").and_then(Value::as_str) == Some(requirement)
                })
            });
        if !declared {
            failures.push(format!("{COVERAGE}: does not declare {requirement}"));
        }
    }
    for (path, _, _) in REFUSAL_VECTORS {
        let covers = released
            .get(path)
            .and_then(|bytes| serde_json::from_slice::<Value>(bytes).ok())
            .and_then(|vector| vector.get("covers").cloned())
            .and_then(|covers| covers.as_array().cloned())
            .is_some_and(|covers| covers.contains(&json!(REFUSALS_REQUIREMENT)));
        if !covers {
            failures.push(format!("{path}: does not cover {REFUSALS_REQUIREMENT}"));
        }
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use crate::repo;

    const VERSION: &str = super::VERSION;

    fn released(version: &str) -> super::Tree {
        super::super::tree_of(
            &repo::root()
                .expect("root")
                .join("contracts/substrate-wire")
                .join(version),
        )
        .expect("the bundle reads")
    }

    fn failures_of(tree: &super::Tree) -> Vec<String> {
        let mut failures = Vec::new();
        super::check(VERSION, tree, &mut failures);
        super::check_introduction(tree, &mut failures);
        failures
    }

    fn edited(path: &str, edit: impl FnOnce(&mut serde_json::Value)) -> super::Tree {
        let mut tree = released(VERSION);
        let bytes = tree.get(path).expect("the document is in the bundle");
        let mut document: serde_json::Value = serde_json::from_slice(bytes).expect("parses");
        edit(&mut document);
        tree.insert(
            path.to_owned(),
            serde_json::to_vec(&document).expect("serializes"),
        );
        tree
    }

    fn assert_reported(failures: &[String], named: &str) {
        assert!(
            failures.iter().any(|failure| failure.contains(named)),
            "expected a failure naming {named:?}, got {failures:#?}"
        );
    }

    #[test]
    fn the_module_applies_from_0_33_0_on_and_binds_its_introduction_to_it() {
        assert!(super::binds("0.33.0"));
        assert!(super::applies_to("0.33.0"));
        assert!(super::applies_to("0.34.0"));
        assert!(super::applies_to("1.0.0"));
        for version in ["0.32.0", "0.5.0", "0.33", "x"] {
            assert!(!super::applies_to(version), "{version}");
        }
        assert!(!super::binds("0.34.0"));
    }

    #[test]
    fn the_successor_publishes_workloads() {
        let failures = failures_of(&released(VERSION));
        assert!(failures.is_empty(), "{failures:#?}");
    }

    /// The whole additions check of the version passes, the images of `0.31.0` and `0.32.0`
    /// included.
    #[test]
    fn the_additions_of_0_33_0_pass() {
        let tree = released(VERSION);
        let mut failures = Vec::new();
        super::super::check_additions(VERSION, &tree, &mut failures);
        assert!(failures.is_empty(), "{failures:#?}");
    }

    /// `0.32.0` declares none of it, so every check reports.
    #[test]
    fn the_predecessor_declares_none_of_it() {
        let mut failures = Vec::new();
        super::check(VERSION, &released(super::PREDECESSOR), &mut failures);
        for named in [
            "no workload.supervised fact",
            "no workloads.deploy route",
            "workload-name.maxLength is null",
            "workloads-deploy.json: absent from the bundle",
            "workload-deploy-without-the-fact-is-unserved.json: absent from the bundle",
            "does not declare workload.routes",
        ] {
            assert_reported(&failures, named);
        }
    }

    #[test]
    fn a_restart_policy_the_slice_does_not_serve_is_reported() {
        let tree = edited(super::COMMON, |common| {
            common["$defs"]["workload-restart"]["enum"] = json!(["never", "always"]);
        });
        assert_reported(
            &failures_of(&tree),
            "workload-restart is [\"never\",\"always\"]",
        );
    }

    #[test]
    fn a_lease_ttl_on_the_deploy_is_reported() {
        let tree = edited(super::DEPLOY, |input| {
            input["properties"]["lease_ttl"] = json!({"type": "string"});
        });
        assert_reported(&failures_of(&tree), "names lease_ttl");
    }

    #[test]
    fn a_name_bound_other_than_the_wire_constant_is_reported() {
        let tree = edited(super::COMMON, |common| {
            common["$defs"]["workload-name"]["maxLength"] = json!(64);
        });
        assert_reported(
            &failures_of(&tree),
            "workload-name.maxLength is 64, and MAX_WORKLOAD_NAME_BYTES is 63",
        );
    }

    #[test]
    fn a_route_outside_the_exec_scope_is_reported() {
        let tree = edited(super::OPERATIONS, |operations| {
            for operation in operations["operations"].as_array_mut().expect("a list") {
                if operation["id"] == "workloads.logs" {
                    operation["required_scope"] = json!("read");
                }
            }
        });
        assert_reported(
            &failures_of(&tree),
            "workloads.logs.required_scope is \"read\"",
        );
    }

    #[test]
    fn a_refusal_off_its_row_is_reported() {
        let path = super::REFUSAL_VECTORS[2].0;
        let tree = edited(path, |vector| {
            vector["expected"]["response"]["status"] = json!(400);
        });
        assert_reported(&failures_of(&tree), "answers status 400");
    }

    #[test]
    fn a_refused_deploy_recorded_as_terminal_is_reported() {
        let path = super::REFUSAL_VECTORS[0].0;
        let tree = edited(path, |vector| {
            for condition in vector["postconditions"].as_array_mut().expect("a list") {
                if condition["actual"] == "/probes/operation_state" {
                    condition["expected"] = json!("terminal");
                }
            }
        });
        assert_reported(
            &failures_of(&tree),
            "does not state /probes/operation_state \"refused\"",
        );
    }

    #[test]
    fn a_change_list_off_a_bound_is_reported() {
        let tree = edited(super::COMPATIBILITY, |compatibility| {
            for change in compatibility["client_visible_changes"]
                .as_array_mut()
                .expect("a list")
            {
                let text = change.as_str().expect("text").replace("(10000", "(5000");
                *change = json!(text);
            }
        });
        assert_reported(
            &failures_of(&tree),
            "must state WORKLOAD_STOP_GRACE_MS (10000)",
        );
    }

    // -----------------------------------------------------------------------------------------
    // Bundle 0.34.0: restart by policy, the restart route and the lease.
    // -----------------------------------------------------------------------------------------

    const POLICY: &str = super::POLICY_VERSION;

    fn policy_failures(tree: &super::Tree) -> Vec<String> {
        let mut failures = Vec::new();
        super::check(POLICY, tree, &mut failures);
        super::check_policy_introduction(tree, &mut failures);
        failures
    }

    fn policy_edited(path: &str, edit: impl FnOnce(&mut serde_json::Value)) -> super::Tree {
        let mut tree = released(POLICY);
        let bytes = tree.get(path).expect("the document is in the bundle");
        let mut document: serde_json::Value = serde_json::from_slice(bytes).expect("parses");
        edit(&mut document);
        tree.insert(
            path.to_owned(),
            serde_json::to_vec(&document).expect("serializes"),
        );
        tree
    }

    #[test]
    fn the_policy_bundle_is_0_34_0_and_binds_every_later_one() {
        assert_eq!(POLICY, "0.34.0");
        assert!(super::binds_policy("0.34.0"));
        assert!(!super::binds_policy("0.33.0"));
        assert!(!super::binds_policy("0.35.0"));
        assert!(super::policy_applies_to("0.34.0"));
        assert!(super::policy_applies_to("0.35.0"));
        assert!(!super::policy_applies_to("0.33.0"));
    }

    #[test]
    fn the_policy_bundle_publishes_restarts_and_leases() {
        let failures = policy_failures(&released(POLICY));
        assert!(failures.is_empty(), "{failures:#?}");
        let mut failures = Vec::new();
        super::super::check_additions(POLICY, &released(POLICY), &mut failures);
        assert!(failures.is_empty(), "{failures:#?}");
    }

    #[test]
    fn a_policy_bundle_after_another_predecessor_is_reported() {
        let tree = policy_edited(super::BUNDLE, |bundle| {
            bundle["compatibility"]["predecessor"] = json!("0.32.0");
        });
        assert_reported(
            &policy_failures(&tree),
            "compatibility.predecessor is \"0.32.0\", and 0.34.0 states \"0.33.0\"",
        );
    }

    #[test]
    fn a_policy_bundle_that_adds_another_route_count_is_reported() {
        let tree = policy_edited(super::BUNDLE, |bundle| {
            bundle["compatibility"]["adds_routes"] = json!(3);
        });
        assert_reported(
            &policy_failures(&tree),
            "compatibility.adds_routes is 3, and 0.34.0 states 2",
        );
    }

    #[test]
    fn a_restart_enum_other_than_the_three_policies_is_reported() {
        let tree = policy_edited(super::COMMON, |common| {
            common["$defs"]["workload-restart"]["enum"] = json!(["never", "on-failure"]);
        });
        assert_reported(
            &policy_failures(&tree),
            "workload-restart is [\"never\",\"on-failure\"]",
        );
    }

    #[test]
    fn a_change_list_off_the_restart_bounds_is_reported() {
        let tree = policy_edited(super::COMPATIBILITY, |compatibility| {
            for change in compatibility["client_visible_changes"]
                .as_array_mut()
                .expect("a list")
            {
                let text = change
                    .as_str()
                    .expect("text")
                    .replace("(30000", "(20000")
                    .replace("(100", "(50");
                *change = json!(text);
            }
        });
        let failures = policy_failures(&tree);
        assert_reported(&failures, "must state WORKLOAD_STABLE_MS (30000)");
        assert_reported(
            &failures,
            "must state MAX_WORKLOAD_CONSECUTIVE_RESTARTS (100)",
        );
    }

    #[test]
    fn a_lease_ttl_off_its_wire_bounds_is_reported() {
        let tree = policy_edited(super::DEPLOY, |input| {
            input["properties"]["lease_ttl"]["minimum"] = json!(999);
        });
        assert_reported(
            &policy_failures(&tree),
            "lease_ttl.minimum is 999, and MIN_LEASE_TTL_MS is 1000",
        );
    }

    #[test]
    fn input_refusals_hold_the_restart_and_the_renewal_as_not_found() {
        for path in [super::RESTART, super::LEASE_RENEW] {
            let (_, codes, since) = super::INPUT_REFUSALS
                .iter()
                .find(|(input, _, _)| *input == path)
                .unwrap_or_else(|| panic!("{path} has no row"));
            assert!(
                codes.contains(&substrate_wire::WORKLOAD_NOT_FOUND),
                "{path}"
            );
            assert_eq!(*since, POLICY, "{path}");
        }
    }

    #[test]
    fn a_route_input_without_its_not_found_row_is_reported() {
        for path in [super::RESTART, super::LEASE_RENEW] {
            let tree = policy_edited(path, |input| {
                input["x-b10x-refusals"] = json!([]);
            });
            assert_reported(
                &policy_failures(&tree),
                &format!("{path}: x-b10x-refusals does not list"),
            );
        }
    }

    #[test]
    fn a_policy_bundle_without_a_not_found_vector_is_reported() {
        for (path, _, _) in super::POLICY_REFUSAL_VECTORS {
            let mut tree = released(POLICY);
            assert!(tree.remove(path).is_some(), "{path} is in the bundle");
            assert_reported(
                &policy_failures(&tree),
                &format!("{path}: absent from the bundle"),
            );
        }
    }

    #[test]
    fn the_first_slice_needs_neither_route() {
        let failures = failures_of(&released(VERSION));
        assert!(failures.is_empty(), "{failures:#?}");
    }

    #[test]
    fn a_fact_that_may_be_false_is_reported() {
        let tree = edited(super::CAPABILITY, |capability| {
            capability["properties"]["facts"]["properties"]["workload.supervised"] =
                json!({"type": "boolean"});
        });
        assert_reported(
            &failures_of(&tree),
            "workload.supervised is not the constant true",
        );
    }
}
