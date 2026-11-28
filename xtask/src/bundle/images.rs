//! The images of ADR 0055, published by `substrate-wire/0.31.0` and held by every later bundle.
//!
//! An image is a root filesystem archive received in chunks, named by the sha256 of its bytes,
//! which an exec or a session start names to run on. The bundle publishes six routes, the
//! `image-digest` definition, the `image.archive` fact, the start's optional `image`, the applied
//! record's echo of it and one vector for each of the sixteen refusals. The renderer cannot be
//! edited (every bundle hashes it), so this module holds each published value to its
//! `substrate_wire` constant: the digest's form to [`wire::valid_image_digest`], every bound to
//! its `MAX_IMAGE_*` constant, and each refusal to its row of [`wire::IMAGE_REFUSALS`].

use serde_json::{Value, json};
use substrate_wire as wire;

use super::{Tree, json_at};

const VERSION: &str = "0.31.0";
const PREDECESSOR: &str = "0.30.0";
/// The routes of `0.30.0`, which `0.31.0` preserves.
const ROUTES_OF_0_30_0: u64 = 45;

const BUNDLE: &str = "bundle.json";
const CAPABILITY: &str = "schemas/capability.json";
const COMMON: &str = "schemas/common.json";
const COMPATIBILITY: &str = "compatibility.json";
const COVERAGE: &str = "coverage.json";
const HOSTED: &str = "hosted-admission.json";
const OPERATIONS: &str = "operations.json";
const RESOURCE: &str = "schemas/resource.json";

/// The definition of the digest in `common.json`, and of the start member.
const DIGEST_DEFINITION: &str = "image-digest";
const REF_DEFINITION: &str = "image-ref";

/// The coverage requirement every refusal vector is evidence of.
const REFUSALS_REQUIREMENT: &str = "image.refusals";

/// The six routes: id, method, path.
const ROUTES: [(&str, &str, &str); 6] = [
    ("images.create", "POST", "/v1/images"),
    ("images.chunk", "POST", "/v1/images/{digest}/chunks"),
    ("images.complete", "POST", "/v1/images/{digest}/complete"),
    ("images.delete", "DELETE", "/v1/images/{digest}"),
    ("images.get", "GET", "/v1/images/{digest}"),
    ("images.list", "GET", "/v1/images"),
];

/// One vector per row of [`wire::IMAGE_REFUSALS`], in its order: its path, the address it
/// answers at, and the recorded state of its operation (`None` for a read, which records none).
const REFUSAL_VECTORS: [(&str, &str, Option<&str>); 16] = [
    (
        "vectors/http/image-create-with-an-invalid-digest-is-refused.json",
        "digest",
        Some("refused"),
    ),
    (
        "vectors/http/image-create-without-the-fact-is-unserved.json",
        "digest",
        Some("refused"),
    ),
    (
        "vectors/http/image-chunk-at-another-offset-is-out-of-order.json",
        "offset",
        Some("refused"),
    ),
    (
        "vectors/http/image-complete-short-of-its-size-is-a-size-mismatch.json",
        "size_bytes",
        Some("refused"),
    ),
    (
        "vectors/http/image-complete-of-other-bytes-names-the-observed-digest.json",
        "digest",
        Some("terminal"),
    ),
    (
        "vectors/http/image-complete-of-bytes-after-the-gzip-stream-is-invalid.json",
        "image",
        Some("terminal"),
    ),
    (
        "vectors/http/image-complete-of-a-parent-component-is-refused.json",
        "image",
        Some("terminal"),
    ),
    (
        "vectors/http/image-create-over-the-archive-bound-is-exhausted.json",
        "size_bytes",
        Some("refused"),
    ),
    (
        "vectors/http/image-create-beyond-four-receiving-images-is-exhausted.json",
        "digest",
        Some("refused"),
    ),
    (
        "vectors/http/image-create-in-a-full-store-is-exhausted.json",
        "digest",
        Some("refused"),
    ),
    (
        "vectors/http/image-get-of-no-record-is-not-found.json",
        "digest",
        None,
    ),
    (
        "vectors/http/image-delete-of-a-held-image-is-in-use.json",
        "image",
        Some("terminal"),
    ),
    (
        "vectors/http/image-start-with-a-mount-beneath-an-absent-path-is-refused.json",
        "read_only_roots",
        Some("terminal"),
    ),
    (
        "vectors/http/image-start-setting-pwd-is-refused.json",
        "env.set",
        Some("refused"),
    ),
    (
        "vectors/http/image-start-with-an-executable-list-is-unserved.json",
        "image",
        Some("refused"),
    ),
    (
        "vectors/http/image-start-on-too-many-top-level-entries-is-refused.json",
        "image",
        Some("terminal"),
    ),
];

/// The vector of a created record.
const CREATED: &str = "vectors/http/image-create-answers-a-receiving-record.json";

/// The two starts that carry `image`, and where each states its members.
const STARTS: [(&str, &str); 2] = [
    ("schemas/inputs/exec-start.json", "/properties"),
    (
        "schemas/inputs/pipe-session-start.json",
        "/properties/exec/properties",
    ),
];

/// The refusals a start that names an image can earn, in the order the wire publishes them.
const START_REFUSALS: [&str; 7] = [
    wire::IMAGE_DIGEST_INVALID,
    wire::IMAGE_ARCHIVE_UNSERVED,
    wire::IMAGE_EXEC_LISTS_UNSERVED,
    wire::IMAGE_ENV_PWD_UNSERVED,
    wire::IMAGE_NOT_FOUND,
    wire::IMAGE_MOUNT_TARGET_ABSENT,
    wire::IMAGE_VIEW_ENTRIES_EXCEEDED,
];

/// Digests the published pattern and the wire crate must judge alike.
const DIGEST_PROBES: [&str; 8] = [
    "sha256:",
    "sha256:0",
    "SHA256:0000000000000000000000000000000000000000000000000000000000000000",
    "sha256:000000000000000000000000000000000000000000000000000000000000000G",
    "sha256:ABCDEF0000000000000000000000000000000000000000000000000000000000",
    "sha512:0000000000000000000000000000000000000000000000000000000000000000",
    "sha256:0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef",
    "sha256:0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef0",
];

/// Whether `version` is the bundle that introduced images: `0.31.0` only.
pub(super) fn binds(version: &str) -> bool {
    version == VERSION
}

/// Whether images bind `version`: `0.31.0` and every later bundle.
pub(super) fn applies_to(version: &str) -> bool {
    let mut parts = version.split('.').map(str::parse::<u64>);
    match (parts.next(), parts.next(), parts.next(), parts.next()) {
        (Some(Ok(major)), Some(Ok(minor)), Some(Ok(patch)), None) => {
            (major, minor, patch) >= (0, 31, 0)
        }
        _ => false,
    }
}

/// Every check of the additions, for `0.31.0` and every later bundle.
pub(super) fn check(released: &Tree, failures: &mut Vec<String>) {
    check_digest_definition(released, failures);
    check_fact(released, failures);
    check_routes(released, failures);
    check_inputs(released, failures);
    check_starts(released, failures);
    check_record_schema(released, failures);
    check_created_vector(released, failures);
    check_refusal_vectors(released, failures);
    check_coverage(released, failures);
}

/// What only `0.31.0` states: its predecessor, its route counts and its client-visible changes.
pub(super) fn check_introduction(released: &Tree, failures: &mut Vec<String>) {
    let added = ROUTES.len() as u64;
    if let Some(bundle) = json_at(released, BUNDLE, failures) {
        for (member, expected) in [
            ("predecessor", json!(PREDECESSOR)),
            ("kind", json!("additive-v1")),
            ("adds_routes", json!(added)),
            ("preserves_routes", json!(ROUTES_OF_0_30_0)),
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
    if routes != ROUTES_OF_0_30_0 + added {
        failures.push(format!(
            "{OPERATIONS}: {routes} routes, and {VERSION} serves the {ROUTES_OF_0_30_0} of \
             {PREDECESSOR} and {added} more"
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
        "ADR 0055".to_owned(),
        format!("the {ROUTES_OF_0_30_0} routes of {PREDECESSOR}"),
        format!("MAX_IMAGE_CHUNK_BYTES ({})", wire::MAX_IMAGE_CHUNK_BYTES),
        format!(
            "MAX_IMAGE_ARCHIVE_BYTES ({})",
            wire::MAX_IMAGE_ARCHIVE_BYTES
        ),
        format!(
            "MAX_IMAGE_UNPACKED_BYTES ({})",
            wire::MAX_IMAGE_UNPACKED_BYTES
        ),
        format!("MAX_IMAGE_ENTRIES ({})", wire::MAX_IMAGE_ENTRIES),
        format!(
            "MAX_RECEIVING_IMAGES_PER_SUBJECT ({})",
            wire::MAX_RECEIVING_IMAGES_PER_SUBJECT
        ),
        format!("IMAGE_RECEIVE_TTL_MS ({})", wire::IMAGE_RECEIVE_TTL_MS),
        format!("MAX_IMAGES ({})", wire::MAX_IMAGES),
        format!(
            "MAX_IMAGE_RECORDS_PER_SUBJECT ({})",
            wire::MAX_IMAGE_RECORDS_PER_SUBJECT
        ),
        format!("MAX_IMAGE_VIEW_ENTRIES ({})", wire::MAX_IMAGE_VIEW_ENTRIES),
        wire::IMAGE_ARCHIVE_FACT.to_owned(),
    ];
    named.extend(
        ROUTES
            .iter()
            .map(|(id, method, path)| format!("{id} ({method} {path})")),
    );
    named.extend(
        wire::IMAGE_REFUSALS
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

fn class_of(refusal: &wire::ImageRefusal) -> Value {
    serde_json::to_value(refusal.class).unwrap_or(Value::Null)
}

fn row(code: &str) -> Option<wire::ImageRefusal> {
    wire::image_refusal(code)
}

/// The `x-b10x-refusals` entries of `codes`, each as its row publishes it.
fn published(codes: &[&str]) -> Value {
    Value::Array(
        codes
            .iter()
            .filter_map(|code| row(code))
            .map(|refusal| {
                json!({"class": class_of(&refusal), "code": refusal.code, "status": refusal.status})
            })
            .collect(),
    )
}

/// The digest's definition states its length and pattern, and judges every probe as
/// [`wire::valid_image_digest`] does.
fn check_digest_definition(released: &Tree, failures: &mut Vec<String>) {
    let Some(common) = json_at(released, COMMON, failures) else {
        return;
    };
    let Some(definition) = common.pointer(&format!("/$defs/{DIGEST_DEFINITION}")) else {
        failures.push(format!("{COMMON}: no {DIGEST_DEFINITION} definition"));
        return;
    };
    let length = wire::IMAGE_DIGEST_PREFIX.len() + 64;
    for (member, expected) in [
        ("type", json!("string")),
        ("minLength", json!(length)),
        ("maxLength", json!(length)),
        ("pattern", json!("^sha256:[0-9a-f]{64}$")),
    ] {
        if definition.get(member) != Some(&expected) {
            failures.push(format!(
                "{COMMON}: {DIGEST_DEFINITION}.{member} is {}, and the wire crate states \
                 {expected}",
                definition.get(member).unwrap_or(&Value::Null)
            ));
        }
    }
    let validator = match jsonschema::validator_for(definition) {
        Ok(validator) => validator,
        Err(error) => {
            failures.push(format!(
                "{COMMON}: {DIGEST_DEFINITION} does not compile: {error}"
            ));
            return;
        }
    };
    for probe in DIGEST_PROBES {
        let published = validator.is_valid(&json!(probe));
        if published != wire::valid_image_digest(probe) {
            failures.push(format!(
                "{COMMON}: {DIGEST_DEFINITION} admits {probe:?} is {published}, and the wire \
                 crate says {}",
                !published
            ));
        }
    }
    let reference = common.pointer(&format!("/$defs/{REF_DEFINITION}"));
    let expected = json!({"digest": {"$ref": format!("#/$defs/{DIGEST_DEFINITION}")}});
    if reference.and_then(|reference| reference.get("properties")) != Some(&expected)
        || reference.and_then(|reference| reference.get("required")) != Some(&json!(["digest"]))
        || reference.and_then(|reference| reference.get("additionalProperties"))
            != Some(&json!(false))
    {
        failures.push(format!(
            "{COMMON}: {REF_DEFINITION} is not the closed {{digest}} the wire crate writes"
        ));
    }
}

/// The fact states the three bounds, each at most its wire constant.
fn check_fact(released: &Tree, failures: &mut Vec<String>) {
    let Some(capability) = json_at(released, CAPABILITY, failures) else {
        return;
    };
    let pointer = format!("/properties/facts/properties/{}", wire::IMAGE_ARCHIVE_FACT);
    let Some(fact) = capability.pointer(&pointer) else {
        failures.push(format!(
            "{CAPABILITY}: no {} fact",
            wire::IMAGE_ARCHIVE_FACT
        ));
        return;
    };
    let bounds = [
        ("max_archive_bytes", wire::MAX_IMAGE_ARCHIVE_BYTES),
        ("max_unpacked_bytes", wire::MAX_IMAGE_UNPACKED_BYTES),
        ("max_entries", wire::MAX_IMAGE_ENTRIES),
    ];
    for (member, constant) in bounds {
        let maximum = fact.pointer(&format!("/properties/{member}/maximum"));
        if maximum != Some(&json!(constant)) {
            failures.push(format!(
                "{CAPABILITY}: {}.{member} has maximum {}, and the wire constant is {constant}",
                wire::IMAGE_ARCHIVE_FACT,
                maximum.unwrap_or(&Value::Null)
            ));
        }
    }
    let required = json!(bounds.iter().map(|(member, _)| *member).collect::<Vec<_>>());
    if fact.get("required") != Some(&required)
        || fact.get("additionalProperties") != Some(&json!(false))
    {
        failures.push(format!(
            "{CAPABILITY}: {} is not the closed object of its three bounds",
            wire::IMAGE_ARCHIVE_FACT
        ));
    }
}

/// The six routes are served under the `exec` scope, and the hosted admission lists the family
/// under it.
fn check_routes(released: &Tree, failures: &mut Vec<String>) {
    let operations = operations(released, failures);
    for (id, method, path) in ROUTES {
        let Some(operation) = operations
            .iter()
            .find(|operation| operation.get("id") == Some(&json!(id)))
        else {
            failures.push(format!("{OPERATIONS}: no {id}"));
            continue;
        };
        for (member, expected) in [
            ("method", json!(method)),
            ("path", json!(path)),
            ("required_scope", json!("exec")),
        ] {
            if operation.get(member) != Some(&expected) {
                failures.push(format!(
                    "{OPERATIONS}: {id}.{member} is {}, and ADR 0055 states {expected}",
                    operation.get(member).unwrap_or(&Value::Null)
                ));
            }
        }
    }
    let Some(hosted) = json_at(released, HOSTED, failures) else {
        return;
    };
    let under_exec = hosted
        .get("scopes")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .find(|scope| scope.get("scope") == Some(&json!("exec")))
        .and_then(|scope| scope.get("route_families"))
        .and_then(Value::as_array)
        .is_some_and(|families| families.contains(&json!("images")));
    if !under_exec {
        failures.push(format!(
            "{HOSTED}: the exec scope does not list the images family"
        ));
    }
}

/// The inputs state the wire bounds: a create's size and a chunk's base64 length.
fn check_inputs(released: &Tree, failures: &mut Vec<String>) {
    let create = "schemas/inputs/images-create.json";
    if let Some(input) = json_at(released, create, failures) {
        let maximum = input.pointer("/properties/size_bytes/maximum");
        if maximum != Some(&json!(wire::MAX_IMAGE_ARCHIVE_BYTES)) {
            failures.push(format!(
                "{create}: size_bytes has maximum {}, and the wire constant is {}",
                maximum.unwrap_or(&Value::Null),
                wire::MAX_IMAGE_ARCHIVE_BYTES
            ));
        }
    }
    let chunk = "schemas/inputs/images-chunk.json";
    if let Some(input) = json_at(released, chunk, failures) {
        let longest = wire::MAX_IMAGE_CHUNK_BYTES.div_ceil(3) * 4;
        let maximum = input.pointer("/properties/content/maxLength");
        if maximum != Some(&json!(longest)) {
            failures.push(format!(
                "{chunk}: content has maxLength {}, and base64 of MAX_IMAGE_CHUNK_BYTES is \
                 {longest}",
                maximum.unwrap_or(&Value::Null)
            ));
        }
    }
}

/// Both starts carry the optional `image` with the refusals a start can earn.
fn check_starts(released: &Tree, failures: &mut Vec<String>) {
    let image = json!({
        "$ref": format!("../common.json#/$defs/{REF_DEFINITION}"),
        "x-b10x-refusals": published(&START_REFUSALS),
    });
    for (path, members) in STARTS {
        let Some(start) = json_at(released, path, failures) else {
            continue;
        };
        if start.pointer(&format!("{members}/image")) != Some(&image) {
            failures.push(format!("{path}: image is not {image}"));
        }
    }
}

/// Every applied record of an exec carries the optional `image`.
fn check_record_schema(released: &Tree, failures: &mut Vec<String>) {
    let Some(resource) = json_at(released, RESOURCE, failures) else {
        return;
    };
    let mut applied = Vec::new();
    applied_shapes(&resource, "", &mut applied);
    if applied.is_empty() {
        failures.push(format!("{RESOURCE}: no applied record"));
    }
    for (at, shape) in applied {
        let stated = shape.pointer("/properties/image/$ref");
        if stated != Some(&json!(format!("common.json#/$defs/{REF_DEFINITION}"))) {
            failures.push(format!(
                "{RESOURCE}: the applied record at {at} does not carry image"
            ));
        }
    }
    for definition in ["image", "image-absence"] {
        if resource.pointer(&format!("/$defs/{definition}")).is_none() {
            failures.push(format!("{RESOURCE}: no {definition} definition"));
        }
    }
}

/// Every object of `value` that states `secret_slots`, `workdir`, `capability_snapshot` and
/// `profile`: an applied record.
fn applied_shapes<'a>(value: &'a Value, at: &str, found: &mut Vec<(String, &'a Value)>) {
    match value {
        Value::Object(object) => {
            if let Some(properties) = object.get("properties").and_then(Value::as_object)
                && ["secret_slots", "workdir", "capability_snapshot", "profile"]
                    .iter()
                    .all(|member| properties.contains_key(*member))
            {
                found.push((at.to_owned(), value));
            }
            for (name, child) in object {
                applied_shapes(child, &format!("{at}/{name}"), found);
            }
        }
        Value::Array(items) => {
            for (index, child) in items.iter().enumerate() {
                applied_shapes(child, &format!("{at}/{index}"), found);
            }
        }
        _ => {}
    }
}

/// The created record is what the wire crate writes for the create's input.
fn check_created_vector(released: &Tree, failures: &mut Vec<String>) {
    let Some(vector) = json_at(released, CREATED, failures) else {
        return;
    };
    let input = vector
        .pointer("/action/request/body/input")
        .cloned()
        .and_then(|input| serde_json::from_value::<wire::ImageCreateInput>(input).ok());
    let result = vector
        .pointer("/expected/response/body/result")
        .cloned()
        .and_then(|result| serde_json::from_value::<wire::Image>(result).ok());
    match (input, result) {
        (Some(input), Some(image))
            if image.digest == input.digest
                && image.size_bytes == input.size_bytes
                && image.state == wire::ImageState::Receiving
                && image.received_bytes == 0 => {}
        _ => failures.push(format!(
            "{CREATED}: does not answer the receiving record of its create, as the wire crate \
             reads both"
        )),
    }
    if vector.pointer("/expected/response/status") != Some(&json!(201)) {
        failures.push(format!("{CREATED}: does not answer 201"));
    }
}

/// Each refusal vector answers its row's code, status, class and message at its address, and
/// states the recorded state of its operation.
fn check_refusal_vectors(released: &Tree, failures: &mut Vec<String>) {
    if REFUSAL_VECTORS.len() != wire::IMAGE_REFUSALS.len() {
        failures.push(format!(
            "{} refusal vectors for {} rows",
            REFUSAL_VECTORS.len(),
            wire::IMAGE_REFUSALS.len()
        ));
    }
    for (refusal, (path, address, recorded)) in wire::IMAGE_REFUSALS.iter().zip(REFUSAL_VECTORS) {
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
        let message = match refusal.message {
            Some(message) => Some(message.to_owned()),
            None if refusal.code == wire::IMAGE_DIGEST_MISMATCH => vector
                .get("setup")
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
                .find_map(|setup| setup.pointer("/state/received_digest"))
                .and_then(Value::as_str)
                .map(wire::image_digest_mismatch_message),
            None => None,
        };
        match message {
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
        if let Some(recorded) = recorded
            && !states(&vector, "/probes/operation_state", &json!(recorded))
        {
            failures.push(format!(
                "{path}: does not state /probes/operation_state \"{recorded}\""
            ));
        }
        let op = vector.pointer("/action/operation").and_then(Value::as_str);
        if op == Some("exec.start") {
            let start = vector
                .pointer("/action/request/body/input")
                .cloned()
                .and_then(|input| serde_json::from_value::<wire::ExecStartInput>(input).ok());
            if start.is_none_or(|start| start.image.is_none()) {
                failures.push(format!(
                    "{path}: its start is not one the wire admits with an image"
                ));
            }
            if !states(&vector, "/probes/program_started", &json!(false)) {
                failures.push(format!(
                    "{path}: does not state /probes/program_started false"
                ));
            }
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

/// The refusal requirement is declared, and every refusal vector is evidence of it.
fn check_coverage(released: &Tree, failures: &mut Vec<String>) {
    let Some(coverage) = json_at(released, COVERAGE, failures) else {
        return;
    };
    let declared = coverage
        .get("requirements")
        .and_then(Value::as_array)
        .is_some_and(|requirements| {
            requirements.iter().any(|entry| {
                entry == REFUSALS_REQUIREMENT
                    || entry.get("id").and_then(Value::as_str) == Some(REFUSALS_REQUIREMENT)
            })
        });
    if !declared {
        failures.push(format!(
            "{COVERAGE}: does not declare {REFUSALS_REQUIREMENT}"
        ));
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
    fn the_module_applies_from_0_31_0_on_and_binds_its_introduction_to_it() {
        assert!(super::binds("0.31.0"));
        assert!(super::applies_to("0.31.0"));
        assert!(super::applies_to("0.32.0"));
        assert!(super::applies_to("1.0.0"));
        for version in ["0.30.0", "0.5.0", "0.31", "x"] {
            assert!(!super::applies_to(version), "{version}");
        }
        assert!(!super::binds("0.32.0"));
    }

    #[test]
    fn the_successor_publishes_images() {
        let failures = failures_of(&released(VERSION));
        assert!(failures.is_empty(), "{failures:#?}");
    }

    /// The whole additions check of the version passes.
    #[test]
    fn the_additions_of_0_31_0_pass() {
        let tree = released(VERSION);
        let mut failures = Vec::new();
        super::super::check_additions(VERSION, &tree, &mut failures);
        assert!(failures.is_empty(), "{failures:#?}");
    }

    /// `0.30.0` declares none of it, so every check reports.
    #[test]
    fn the_predecessor_declares_none_of_it() {
        let mut failures = Vec::new();
        super::check(&released(super::PREDECESSOR), &mut failures);
        for named in [
            "no image-digest definition",
            "no image.archive fact",
            "operations.json: no images.create",
            "the exec scope does not list the images family",
            "schemas/inputs/exec-start.json: image is not",
            "does not carry image",
            "image-create-answers-a-receiving-record.json: absent from the bundle",
            "image-delete-of-a-held-image-is-in-use.json: absent from the bundle",
            "does not declare image.refusals",
        ] {
            assert_reported(&failures, named);
        }
    }

    #[test]
    fn a_bound_other_than_the_wire_constant_is_reported() {
        let tree = edited(super::CAPABILITY, |capability| {
            capability["properties"]["facts"]["properties"]["image.archive"]["properties"]["max_entries"]
                ["maximum"] = json!(65_537);
        });
        assert_reported(&failures_of(&tree), "max_entries has maximum 65537");
    }

    #[test]
    fn a_digest_pattern_that_admits_upper_case_is_reported() {
        let tree = edited(super::COMMON, |common| {
            common["$defs"]["image-digest"]["pattern"] = json!("^sha256:[0-9a-fA-F]{64}$");
        });
        let failures = failures_of(&tree);
        assert_reported(&failures, "image-digest.pattern");
        assert_reported(&failures, "admits \"sha256:ABCDEF");
    }

    #[test]
    fn a_refusal_off_its_row_is_reported() {
        let path = super::REFUSAL_VECTORS[11].0;
        let tree = edited(path, |vector| {
            vector["expected"]["response"]["status"] = json!(423);
        });
        assert_reported(&failures_of(&tree), "answers status 423");
    }

    #[test]
    fn a_digest_mismatch_that_names_another_digest_is_reported() {
        let path = super::REFUSAL_VECTORS[4].0;
        let tree = edited(path, |vector| {
            vector["expected"]["response"]["body"]["error"]["message"] =
                json!("The archive's digest differs.");
        });
        assert_reported(&failures_of(&tree), "error.message is");
    }

    #[test]
    fn a_driver_refusal_recorded_as_refused_is_reported() {
        let path = super::REFUSAL_VECTORS[12].0;
        let tree = edited(path, |vector| {
            for condition in vector["postconditions"].as_array_mut().expect("a list") {
                if condition["actual"] == "/probes/operation_state" {
                    condition["expected"] = json!("refused");
                }
            }
        });
        assert_reported(
            &failures_of(&tree),
            "does not state /probes/operation_state \"terminal\"",
        );
    }

    #[test]
    fn a_chunk_longer_than_the_wire_bound_is_reported() {
        let tree = edited("schemas/inputs/images-chunk.json", |input| {
            input["properties"]["content"]["maxLength"] = json!(1_398_108);
        });
        assert_reported(&failures_of(&tree), "content has maxLength 1398108");
    }
}
