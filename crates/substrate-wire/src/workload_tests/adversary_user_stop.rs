//! Adversarial cases of bundle `0.35.0` (story `workload-spec-names-its-user-and-stop`): the
//! deploy schema the unit published against the wire crate the daemon decodes a deploy with.

use super::*;

/// The `0.35.0` deploy schema states `stop` as an object, `user` as `workload-user` (an object),
/// `stop.grace_ms` as an integer and `stop.signal` as an enum of six strings: `null` is none of
/// them, so the schema refuses each deploy below. The daemon decodes a deploy with
/// `WorkloadDeployInput` and `validate_workload_deploy` alone (`workload_deploy` in the daemon's
/// `app/workloads.rs`), so whatever both take is accepted, and its request hash holds the `null`
/// that the typed form drops.
#[test]
fn adversary_a_null_user_or_stop_member_is_refused_as_the_schema_refuses_it() {
    let stop = deploy_member_0_35_0("/properties/stop");
    assert_eq!(stop["type"], "object", "{stop}");
    let user = deploy_member_0_35_0("/properties/user");
    assert_eq!(user["type"], "object", "{user}");
    let grace = deploy_member_0_35_0("/properties/stop/properties/grace_ms");
    assert_eq!(grace["type"], "integer", "{grace}");
    let signal = deploy_member_0_35_0("/properties/stop/properties/signal");
    assert!(
        signal["enum"]
            .as_array()
            .is_some_and(|values| values.iter().all(serde_json::Value::is_string)),
        "{signal}"
    );
    let mut accepted = Vec::new();
    for (member, value) in [
        ("stop", json!(null)),
        ("user", json!(null)),
        ("stop", json!({ "grace_ms": null })),
        ("stop", json!({ "signal": null })),
    ] {
        let mut raw = deploy();
        raw[member] = value.clone();
        if parse(raw).is_ok_and(|input| validate_workload_deploy(&input).is_ok()) {
            accepted.push(format!("{member}: {value}"));
        }
    }
    assert!(
        accepted.is_empty(),
        "the 0.35.0 schema refuses these deploys and the wire crate takes them: {accepted:?}"
    );
}
