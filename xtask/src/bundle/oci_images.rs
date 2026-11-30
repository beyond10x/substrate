//! The OCI images of ADR 0059, published by `substrate-wire/0.32.0` and held by every later
//! bundle.
//!
//! An OCI image is received as blobs by digest through the routes of `0.31.0`: a create names
//! `kind: "oci"` and the digest of the manifest, a chunk names its `blob`, and the complete
//! compares each descriptor with its staged blob before the layers are applied in order. The
//! bundle adds no route; it publishes the two optional members, the `image.oci` fact and one
//! vector for each of the four refusals of [`wire::OCI_IMAGE_REFUSALS`]. The renderer binds no
//! new `$wire` constant, so this module holds each published value to its `substrate_wire`
//! constant: the blob bound to [`wire::MAX_IMAGE_BLOBS`] and [`wire::MAX_IMAGE_LAYERS`], the kinds
//! to [`wire::ImageKind`], and each refusal to its row.

use serde_json::{Value, json};
use substrate_wire as wire;

use super::{Tree, json_at};

const VERSION: &str = "0.32.0";
const PREDECESSOR: &str = "0.31.0";
/// The routes of `0.31.0`, which `0.32.0` preserves and adds none to.
const ROUTES_OF_0_31_0: u64 = 51;

const BUNDLE: &str = "bundle.json";
const CAPABILITY: &str = "schemas/capability.json";
const COMPATIBILITY: &str = "compatibility.json";
const COVERAGE: &str = "coverage.json";
const OPERATIONS: &str = "operations.json";
const CREATE: &str = "schemas/inputs/images-create.json";
const CHUNK: &str = "schemas/inputs/images-chunk.json";
const COMPLETE: &str = "schemas/inputs/images-complete.json";

/// The coverage requirement every vector of this module is evidence of.
const REQUIREMENT: &str = "image.oci";

/// One vector per row of [`wire::OCI_IMAGE_REFUSALS`], in its order: its path, the address it
/// answers at, and the recorded state of its operation.
const REFUSAL_VECTORS: [(&str, &str, &str); 4] = [
    (
        "vectors/http/image-create-of-an-oci-image-without-its-fact-is-unserved.json",
        "kind",
        "refused",
    ),
    (
        "vectors/http/image-complete-of-an-oci-index-is-unserved.json",
        "image",
        "terminal",
    ),
    (
        "vectors/http/image-complete-of-a-zstd-layer-is-unserved.json",
        "image",
        "terminal",
    ),
    (
        "vectors/http/image-complete-of-129-layers-is-exceeded.json",
        "image",
        "terminal",
    ),
];

/// Which input states which refusal of [`wire::OCI_IMAGE_REFUSALS`].
const INPUT_REFUSALS: [(&str, &[&str]); 3] = [
    (CREATE, &[wire::IMAGE_OCI_UNSERVED]),
    (CHUNK, &[wire::IMAGE_LAYERS_EXCEEDED]),
    (
        COMPLETE,
        &[
            wire::IMAGE_INDEX_UNSERVED,
            wire::IMAGE_LAYERS_EXCEEDED,
            wire::IMAGE_LAYER_MEDIA_TYPE_UNSERVED,
        ],
    ),
];

/// Whether `version` is the bundle that introduced OCI images: `0.32.0` only.
pub(super) fn binds(version: &str) -> bool {
    version == VERSION
}

/// Whether OCI images bind `version`: `0.32.0` and every later bundle.
pub(super) fn applies_to(version: &str) -> bool {
    let mut parts = version.split('.').map(str::parse::<u64>);
    match (parts.next(), parts.next(), parts.next(), parts.next()) {
        (Some(Ok(major)), Some(Ok(minor)), Some(Ok(patch)), None) => {
            (major, minor, patch) >= (0, 32, 0)
        }
        _ => false,
    }
}

/// Every check of the additions, for `0.32.0` and every later bundle.
pub(super) fn check(released: &Tree, failures: &mut Vec<String>) {
    check_fact(released, failures);
    check_kind(released, failures);
    check_blob(released, failures);
    check_input_refusals(released, failures);
    check_refusal_vectors(released, failures);
    check_coverage(released, failures);
}

/// What only `0.32.0` states: its predecessor, its route counts and its client-visible changes.
pub(super) fn check_introduction(released: &Tree, failures: &mut Vec<String>) {
    if let Some(bundle) = json_at(released, BUNDLE, failures) {
        for (member, expected) in [
            ("predecessor", json!(PREDECESSOR)),
            ("kind", json!("additive-v1")),
            ("adds_routes", json!(0)),
            ("preserves_routes", json!(ROUTES_OF_0_31_0)),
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
    let routes = json_at(released, OPERATIONS, failures)
        .and_then(|operations| {
            operations
                .get("operations")
                .and_then(Value::as_array)
                .cloned()
        })
        .unwrap_or_default()
        .len() as u64;
    if routes != ROUTES_OF_0_31_0 {
        failures.push(format!(
            "{OPERATIONS}: {routes} routes, and {VERSION} serves the {ROUTES_OF_0_31_0} of \
             {PREDECESSOR} and no more"
        ));
    }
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
    let mut named = vec![
        "ADR 0059".to_owned(),
        format!("the {ROUTES_OF_0_31_0} routes of {PREDECESSOR}"),
        format!("MAX_IMAGE_BLOBS ({})", wire::MAX_IMAGE_BLOBS),
        format!("MAX_IMAGE_LAYERS ({})", wire::MAX_IMAGE_LAYERS),
        wire::IMAGE_OCI_FACT.to_owned(),
    ];
    named.extend(
        wire::OCI_IMAGE_REFUSALS
            .iter()
            .map(|refusal| format!("{} ({}", refusal.code, refusal.status)),
    );
    for named in named {
        if !changes.iter().any(|change| change.contains(&named)) {
            failures.push(format!(
                "{COMPATIBILITY}: client_visible_changes must state {named}"
            ));
        }
    }
}

fn class_of(refusal: &wire::ImageRefusal) -> Value {
    serde_json::to_value(refusal.class).unwrap_or(Value::Null)
}

/// The fact is `true` only, never an object or `false`.
fn check_fact(released: &Tree, failures: &mut Vec<String>) {
    let Some(capability) = json_at(released, CAPABILITY, failures) else {
        return;
    };
    let pointer = format!("/properties/facts/properties/{}", wire::IMAGE_OCI_FACT);
    match capability.pointer(&pointer) {
        None => failures.push(format!("{CAPABILITY}: no {} fact", wire::IMAGE_OCI_FACT)),
        Some(fact) if fact.get("const") != Some(&json!(true)) => failures.push(format!(
            "{CAPABILITY}: {} is not the constant true",
            wire::IMAGE_OCI_FACT
        )),
        Some(_) => {}
    }
}

/// The create's `kind` is the closed list of [`wire::ImageKind`], and is not required.
fn check_kind(released: &Tree, failures: &mut Vec<String>) {
    let Some(input) = json_at(released, CREATE, failures) else {
        return;
    };
    let kinds = json!(
        [wire::ImageKind::Archive, wire::ImageKind::Oci]
            .iter()
            .map(|kind| kind.as_str())
            .collect::<Vec<_>>()
    );
    let stated = input.pointer("/properties/kind/enum");
    if stated != Some(&kinds) {
        failures.push(format!(
            "{CREATE}: kind is {}, and the wire crate admits {kinds}",
            stated.unwrap_or(&Value::Null)
        ));
    }
    let required = input
        .get("required")
        .and_then(Value::as_array)
        .is_some_and(|required| required.contains(&json!("kind")));
    if required {
        failures.push(format!(
            "{CREATE}: kind is required, and a create without it is an archive"
        ));
    }
}

/// The chunk's `blob` is an image digest, not required, and the chunk states the blob bound.
fn check_blob(released: &Tree, failures: &mut Vec<String>) {
    let Some(input) = json_at(released, CHUNK, failures) else {
        return;
    };
    let stated = input.pointer("/properties/blob/$ref");
    if stated != Some(&json!("../common.json#/$defs/image-digest")) {
        failures.push(format!(
            "{CHUNK}: blob is {}, and the wire crate reads an image digest",
            stated.unwrap_or(&Value::Null)
        ));
    }
    let required = input
        .get("required")
        .and_then(Value::as_array)
        .is_some_and(|required| required.contains(&json!("blob")));
    if required {
        failures.push(format!(
            "{CHUNK}: blob is required, and a chunk without it is of the record's own bytes"
        ));
    }
    let bound = format!("MAX_IMAGE_BLOBS ({})", wire::MAX_IMAGE_BLOBS);
    let states_bound = input
        .get("description")
        .and_then(Value::as_str)
        .is_some_and(|description| description.contains(&bound));
    if !states_bound {
        failures.push(format!("{CHUNK}: the description does not state {bound}"));
    }
}

/// Each input lists the refusals of this module it can earn, each as its row publishes it.
fn check_input_refusals(released: &Tree, failures: &mut Vec<String>) {
    for (path, codes) in INPUT_REFUSALS {
        let Some(input) = json_at(released, path, failures) else {
            continue;
        };
        let listed = input
            .get("x-b10x-refusals")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default();
        for code in codes {
            let Some(refusal) = wire::image_refusal(code) else {
                failures.push(format!("{path}: {code} has no row of the wire crate"));
                continue;
            };
            let expected = json!({"class": class_of(&refusal), "code": refusal.code, "status": refusal.status});
            if !listed.contains(&expected) {
                failures.push(format!("{path}: x-b10x-refusals does not list {expected}"));
            }
        }
    }
}

/// Each refusal vector answers its row's code, status, class and message at its address, and
/// states the recorded state of its operation.
fn check_refusal_vectors(released: &Tree, failures: &mut Vec<String>) {
    for (refusal, (path, address, recorded)) in wire::OCI_IMAGE_REFUSALS.iter().zip(REFUSAL_VECTORS)
    {
        let Some(vector) = json_at(released, path, failures) else {
            continue;
        };
        let error = vector.pointer("/expected/response/body/error");
        let stated = |member: &str| error.and_then(|error| error.get(member));
        for (member, expected) in [
            ("code", json!(refusal.code)),
            ("class", class_of(refusal)),
            ("address", json!(address)),
            ("retriable", json!(false)),
        ] {
            if stated(member) != Some(&expected) {
                failures.push(format!(
                    "{path}: error.{member} is {}, and its row answers {expected}",
                    stated(member).unwrap_or(&Value::Null)
                ));
            }
        }
        match refusal.message {
            Some(message) if stated("message") != Some(&json!(message)) => {
                failures.push(format!(
                    "{path}: error.message is {}, and its row answers {message:?}",
                    stated("message").unwrap_or(&Value::Null)
                ));
            }
            None if stated("message")
                .and_then(Value::as_str)
                .is_none_or(str::is_empty) =>
            {
                failures.push(format!("{path}: states no message"));
            }
            _ => {}
        }
        let status = vector.pointer("/expected/response/status");
        if status != Some(&json!(refusal.status)) {
            failures.push(format!(
                "{path}: answers status {}, and its row answers {}",
                status.unwrap_or(&Value::Null),
                refusal.status
            ));
        }
        if !states(&vector, "/probes/operation_state", &json!(recorded)) {
            failures.push(format!(
                "{path}: does not state /probes/operation_state \"{recorded}\""
            ));
        }
        let oci = vector
            .pointer("/action/request/body/input/kind")
            .is_some_and(|kind| kind == "oci")
            || vector
                .get("setup")
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
                .any(|setup| setup.pointer("/state/kind") == Some(&json!("oci")));
        if !oci {
            failures.push(format!("{path}: names no record of kind oci"));
        }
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

/// The requirement is declared, and every refusal vector is evidence of it.
fn check_coverage(released: &Tree, failures: &mut Vec<String>) {
    let Some(coverage) = json_at(released, COVERAGE, failures) else {
        return;
    };
    let declared = coverage
        .get("requirements")
        .and_then(Value::as_array)
        .is_some_and(|requirements| {
            requirements.iter().any(|entry| {
                entry == REQUIREMENT || entry.get("id").and_then(Value::as_str) == Some(REQUIREMENT)
            })
        });
    if !declared {
        failures.push(format!("{COVERAGE}: does not declare {REQUIREMENT}"));
    }
    for (path, _, _) in REFUSAL_VECTORS {
        let covers = released
            .get(path)
            .and_then(|bytes| serde_json::from_slice::<Value>(bytes).ok())
            .and_then(|vector| vector.get("covers").cloned())
            .and_then(|covers| covers.as_array().cloned())
            .is_some_and(|covers| covers.contains(&json!(REQUIREMENT)));
        if !covers {
            failures.push(format!("{path}: does not cover {REQUIREMENT}"));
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
        super::check(tree, &mut failures);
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
    fn the_module_applies_from_0_32_0_on_and_binds_its_introduction_to_it() {
        assert!(super::binds("0.32.0"));
        assert!(super::applies_to("0.32.0"));
        assert!(super::applies_to("0.33.0"));
        assert!(super::applies_to("1.0.0"));
        for version in ["0.31.0", "0.5.0", "0.32", "x"] {
            assert!(!super::applies_to(version), "{version}");
        }
        assert!(!super::binds("0.33.0"));
    }

    #[test]
    fn the_successor_publishes_oci_images() {
        let failures = failures_of(&released(VERSION));
        assert!(failures.is_empty(), "{failures:#?}");
    }

    /// The whole additions check of the version passes, the images of `0.31.0` included.
    #[test]
    fn the_additions_of_0_32_0_pass() {
        let tree = released(VERSION);
        let mut failures = Vec::new();
        super::super::check_additions(VERSION, &tree, &mut failures);
        assert!(failures.is_empty(), "{failures:#?}");
    }

    /// `0.31.0` declares none of it, so every check reports.
    #[test]
    fn the_predecessor_declares_none_of_it() {
        let mut failures = Vec::new();
        super::check(&released(super::PREDECESSOR), &mut failures);
        for named in [
            "no image.oci fact",
            "images-create.json: kind is null",
            "images-chunk.json: blob is null",
            "does not list {\"class\":\"unserved\",\"code\":\"image.oci-unserved\"",
            "image-complete-of-an-oci-index-is-unserved.json: absent from the bundle",
            "does not declare image.oci",
        ] {
            assert_reported(&failures, named);
        }
    }

    #[test]
    fn a_kind_the_wire_crate_does_not_admit_is_reported() {
        let tree = edited(super::CREATE, |input| {
            input["properties"]["kind"]["enum"] = json!(["archive", "oci", "docker"]);
        });
        assert_reported(
            &failures_of(&tree),
            "kind is [\"archive\",\"oci\",\"docker\"]",
        );
    }

    #[test]
    fn a_blob_bound_other_than_the_wire_constant_is_reported() {
        let tree = edited(super::CHUNK, |input| {
            input["description"] = json!("An OCI image is at most MAX_IMAGE_BLOBS (129) blobs.");
        });
        assert_reported(
            &failures_of(&tree),
            "the description does not state MAX_IMAGE_BLOBS (130)",
        );
    }

    #[test]
    fn a_refusal_off_its_row_is_reported() {
        let path = super::REFUSAL_VECTORS[1].0;
        let tree = edited(path, |vector| {
            vector["expected"]["response"]["status"] = json!(400);
        });
        assert_reported(&failures_of(&tree), "answers status 400");
    }

    #[test]
    fn an_unserved_create_recorded_as_terminal_is_reported() {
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
    fn a_fact_that_may_be_false_is_reported() {
        let tree = edited(super::CAPABILITY, |capability| {
            capability["properties"]["facts"]["properties"]["image.oci"] =
                json!({"type": "boolean"});
        });
        assert_reported(&failures_of(&tree), "image.oci is not the constant true");
    }
}
