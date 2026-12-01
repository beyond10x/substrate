use std::collections::BTreeSet;

use axum::body::{Body, to_bytes};
use axum::http::StatusCode;
use axum::response::Response;
use base64::Engine as _;
use chrono::Utc;
use serde::Serialize;
use serde::de::DeserializeOwned;
use serde_json::Value;
use substrate_host::{DriverError, DriverErrorClass, ExecObservation};
use substrate_store::{
    ExecWrite, LeaseClock, NewLease, NewOperation, Reservation, Scope, StoreError, StoredAnswer,
    StoredExec,
};
use substrate_wire::{
    Base64Content, Base64Encoding, ErrorClass, ErrorDetail, ExecOutputQuery, ExecStartInput,
    MAX_LEASE_TTL_MS, MIN_LEASE_TTL_MS, OperationOutcome, OutputSlice, PipeSession,
    PipeSessionStartInput, SessionAttachmentState, SessionState, Success, WorkspaceCreateInput,
    WorkspaceSource, canonical_request_hash_v2, validate_operation_id,
};

use crate::delegation::{ContextRefusal, VerifiedContext};

use super::private_paths::ResolvedPrivatePaths;
use super::responses::{
    completed, conflict, delegated_context_refusal, failure, failure_detail,
    operation_ledger_capacity, outcome_unknown, query_is_empty, schema_invalid, store_failure,
    success, workspace_frozen_refusal,
};
use super::{
    App, BODY_LIMIT, Identity, PIPE_MAX_FRAME_BYTES, PIPE_MAX_INPUT_BYTES, PIPE_MAX_QUEUED_FRAMES,
    REQUEST_BODY_READ_TIMEOUT,
};

#[derive(Debug)]
pub(super) struct BoundMutation<T> {
    pub(super) op: String,
    pub(super) input: T,
    pub(super) request_hash: String,
    /// What a verified delegated context contributed, or `None` when none was presented.
    ///
    /// Carried on the bound mutation rather than re-derived per route, so every ledger row this
    /// request writes — accepted, refused before dispatch, or terminal — records the same
    /// attribution (ADR 0011).
    pub(super) attribution: Option<VerifiedContext>,
}

pub(super) async fn read_bounded_body(
    body: Body,
    request_id: &str,
) -> Result<axum::body::Bytes, Response> {
    match tokio::time::timeout(REQUEST_BODY_READ_TIMEOUT, to_bytes(body, BODY_LIMIT)).await {
        Ok(Ok(bytes)) => Ok(bytes),
        Ok(Err(_)) => Err(failure(
            StatusCode::TOO_MANY_REQUESTS,
            request_id,
            None,
            ErrorClass::Exhausted,
            "request.body-limit",
            "Request body exceeds the configured byte limit.",
            Some("body"),
            false,
        )),
        Err(_) => Err(failure(
            StatusCode::REQUEST_TIMEOUT,
            request_id,
            None,
            ErrorClass::Refused,
            "request.body-timeout",
            "Request body did not complete within the configured deadline.",
            Some("body"),
            true,
        )),
    }
}

#[allow(clippy::too_many_arguments)]
pub(super) async fn decode_mutation<T: DeserializeOwned>(
    app: &App,
    identity: &Identity,
    operation_kind: &str,
    method: &str,
    address: &str,
    raw_query: Option<&str>,
    body: Body,
    request_id: &str,
) -> Result<BoundMutation<T>, Response> {
    let bytes = read_bounded_body(body, request_id).await?;
    let raw: Value = match serde_json::from_slice(&bytes) {
        Ok(value) => value,
        Err(_) => return Err(schema_invalid(request_id, None, "input")),
    };
    let Some(object) = raw.as_object() else {
        return Err(schema_invalid(request_id, None, "input"));
    };
    let Some(operation) = object.get("op").and_then(Value::as_str) else {
        return Err(schema_invalid(request_id, None, "input"));
    };
    if validate_operation_id(operation).is_err() {
        return Err(schema_invalid(request_id, Some(operation), "input"));
    }
    let Some(raw_input) = object.get("input") else {
        return Err(schema_invalid(request_id, Some(operation), "input"));
    };
    let presented = presented_context(object, request_id, operation)?;
    let request_hash = canonical_request_hash_v2(method, address, raw_input, raw_query)
        .map_err(|_| schema_invalid(request_id, Some(operation), "input"))?;
    let operation = operation.to_owned();
    let scope = app.scope(identity);
    // Pure computation, before any store read and before any driver authority exists (design 09
    // § 3). The refusal is held rather than returned, because it is owed a durable ledger row under
    // this operation id and `new` does not exist yet.
    let (attribution, refusal) = match app.delegated_context.verify(
        presented.as_deref(),
        &identity.subject,
        &app.deployment,
        app.authority.now(),
    ) {
        Ok(verified) => (verified, None),
        Err(refusal) => (None, Some(refusal)),
    };
    let own_refusal = request_refusal(object, raw_query, refusal, request_id, &operation);
    match app
        .store_io(|| {
            app.store.inspect_reservation(
                &scope,
                &operation,
                &request_hash,
                attribution.as_ref().map(|value| value.grant_ref.as_str()),
            )
        })
        .await
    {
        Ok(None) => {}
        Ok(Some(reservation)) => {
            // Replay is still a request in the current trust posture. An existing ledger row is
            // immutable, so the request's own refusal is returned without trying to replace its
            // outcome. Otherwise the row answers, and the store compared its grant with this
            // request's in the read that found it: a row under another grant arrives here as
            // `GrantConflict` (ADR 0017).
            return Err(own_refusal.unwrap_or_else(|| {
                reservation_response(Ok(reservation), request_id, &operation)
                    .unwrap_or_else(|| outcome_unknown(request_id, &operation))
            }));
        }
        Err(error) => return Err(store_failure(request_id, Some(&operation), &error)),
    }
    let new = bound_new_operation(
        app,
        identity,
        scope,
        &operation,
        operation_kind,
        &request_hash,
        attribution.as_ref(),
    );
    // No row existed at the lookup. Another request may write one before a refusal is recorded,
    // so each refusal keeps the rank the lookup gives it against a row: the request's own
    // stands, and the one for an input that does not deserialize yields to the row.
    if let Some(response) = own_refusal {
        return Err(
            record_bound_refusal(app, request_id, &new, response, AgainstARow::Stands).await,
        );
    }
    let Ok(input) = serde_json::from_value(raw_input.clone()) else {
        let response = schema_invalid(request_id, Some(&operation), "input");
        return Err(
            record_bound_refusal(app, request_id, &new, response, AgainstARow::Yields).await,
        );
    };
    Ok(BoundMutation {
        op: operation,
        input,
        request_hash,
        attribution,
    })
}

/// The refusal a request earns from its own closed envelope and delegated context, if any, in
/// the order they are checked: the query, the envelope's members, the context.
///
/// It is decided from the request alone, before the ledger is read, and it ranks above any row
/// the ledger holds: the request is answered with it, never with a stored outcome (ADR 0017).
fn request_refusal(
    object: &serde_json::Map<String, Value>,
    raw_query: Option<&str>,
    context: Option<ContextRefusal>,
    request_id: &str,
    operation: &str,
) -> Option<Response> {
    if !query_is_empty(raw_query) {
        return Some(schema_invalid(request_id, Some(operation), "query"));
    }
    // Still closed: `op`, `input`, and the one optional sibling. Anything else is the same
    // strict-request refusal `0.6.0` gave, at the same address.
    if object
        .keys()
        .any(|member| !matches!(member.as_str(), "op" | "input" | "delegated_context"))
    {
        return Some(schema_invalid(request_id, Some(operation), "input"));
    }
    context.map(|refusal| delegated_context_refusal(request_id, Some(operation), refusal))
}

fn bound_new_operation(
    app: &App,
    identity: &Identity,
    scope: Scope,
    operation: &str,
    operation_kind: &str,
    request_hash: &str,
    attribution: Option<&VerifiedContext>,
) -> NewOperation {
    NewOperation {
        scope,
        operation: operation.to_owned(),
        operation_kind: operation_kind.to_owned(),
        request_hash: request_hash.to_owned(),
        accepted_at: app.authority.now().to_rfc3339(),
        capability_snapshot: None,
        actor: identity.actor.clone(),
        principal: identity.principal.clone(),
        grant_ref: attribution.map(|value| value.grant_ref.clone()),
        platform_principal: attribution.map(|value| value.platform_principal.clone()),
        resource: None,
    }
}

/// The one new envelope member (ADR 0011), read as a raw string before anything interprets it.
///
/// A structure shaped like something else is refused here rather than coerced: the member is a
/// compact JWS or it is not present, and there is no third reading.
fn presented_context(
    object: &serde_json::Map<String, Value>,
    request_id: &str,
    operation: &str,
) -> Result<Option<String>, Response> {
    match object.get("delegated_context") {
        None => Ok(None),
        Some(Value::String(token)) => Ok(Some(token.clone())),
        Some(_) => Err(schema_invalid(
            request_id,
            Some(operation),
            "delegated_context",
        )),
    }
}

/// The one conflict a verified context can raise, on an operation id that already exists.
///
/// `delegated_context` is outside the canonical request hash, so replaying an `op` with a *fresh*
/// context is the same operation and returns the original outcome. Replaying it under a *different*
/// grant is not: first write wins on the recorded one (design 09 § 4). The store decides it, as
/// [`Reservation::GrantConflict`], in whichever transaction finds the row (ADR 0017).
fn grant_conflict(request_id: &str, operation: &str) -> Response {
    delegated_context_refusal(request_id, Some(operation), ContextRefusal::GRANT_CONFLICT)
}

/// How a refusal that is about to be recorded ranks against a row another request wrote first.
///
/// The lookup at the head of [`decode_mutation`] ranks the refusals it knows above an existing
/// row and the rest below it. A row that appears after that lookup is found by the recording
/// transaction, and the refusal keeps its rank there.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum AgainstARow {
    /// Decided from the request alone: its closed envelope and its delegated context. The
    /// request is owed this refusal whatever the ledger holds, and never another request's
    /// stored outcome in its place (ADR 0017).
    Stands,
    /// Decided for a request whose envelope and context passed. An existing row answers first,
    /// after the store compared its grant with this request's.
    Yields,
}

async fn record_bound_refusal(
    app: &App,
    request_id: &str,
    new: &NewOperation,
    response: Response,
    against_a_row: AgainstARow,
) -> Response {
    let Some(detail) = response.extensions().get::<ErrorDetail>().cloned() else {
        return store_failure(
            request_id,
            Some(&new.operation),
            &StoreError::NotAccepted(new.operation.clone()),
        );
    };
    let status = response.status().as_u16();
    #[cfg(test)]
    if let Some(hook) = app.refusal_before_record.lock().take() {
        hook(new);
    }
    let recorded = app
        .store_io(|| {
            app.store
                .record_refusal(new, &app.authority.now().to_rfc3339(), status, &detail)
        })
        .await;
    match (recorded, against_a_row) {
        // The refusal is not durable, so it is not answered as if it were.
        (Ok(Reservation::Capacity(_)), _) => operation_ledger_capacity(request_id),
        (Err(error), _) => store_failure(request_id, Some(&new.operation), &error),
        // Recorded just now, or found beside a row another request wrote first, which the
        // store left as it was written: the answer is this request's own refusal either way.
        (Ok(_), AgainstARow::Stands) => response,
        (Ok(Reservation::Replay(answer)), AgainstARow::Yields) => {
            replay(request_id, &new.operation, answer)
        }
        (Ok(Reservation::GrantConflict), AgainstARow::Yields) => {
            grant_conflict(request_id, &new.operation)
        }
        (Ok(Reservation::Conflict), AgainstARow::Yields) => conflict(
            request_id,
            &new.operation,
            "operation.request-conflict",
            "Operation id is already bound to different input.",
            "operation",
        ),
        (Ok(Reservation::Pending(_) | Reservation::Accepted), AgainstARow::Yields) => {
            outcome_unknown(request_id, &new.operation)
        }
    }
}

pub(super) fn validate_workspace_input(
    app: &App,
    mutation: &BoundMutation<WorkspaceCreateInput>,
    request_id: &str,
) -> Result<(), Response> {
    if !labels_within_bounds(mutation.input.labels()) {
        return Err(schema_invalid(request_id, Some(&mutation.op), "input"));
    }
    if mutation
        .input
        .lease_ttl_ms
        .is_some_and(|ttl| !(MIN_LEASE_TTL_MS..=MAX_LEASE_TTL_MS).contains(&ttl))
    {
        return Err(schema_invalid(request_id, Some(&mutation.op), "input"));
    }
    if let Some(storage) = mutation.input.storage {
        if !storage.within_contract_bounds() {
            return Err(schema_invalid(
                request_id,
                Some(&mutation.op),
                "input.storage",
            ));
        }
        let Some(fact) = app.driver.machine().facts.workspace_storage_quota else {
            return Err(failure(
                StatusCode::NOT_IMPLEMENTED,
                request_id,
                Some(&mutation.op),
                ErrorClass::Unserved,
                "workspace.storage-quota-unserved",
                "The active host has not proved hard workspace storage quotas.",
                Some("storage"),
                false,
            ));
        };
        if storage.max_bytes % fact.allocation_unit_bytes != 0
            || storage.max_bytes > fact.max_bytes
            || storage.max_inodes > fact.max_inodes
        {
            return Err(failure(
                StatusCode::INSUFFICIENT_STORAGE,
                request_id,
                Some(&mutation.op),
                ErrorClass::Exhausted,
                "workspace.storage-quota-limit",
                "The requested storage quota exceeds or misaligns with the proved host limit.",
                Some("storage"),
                false,
            ));
        }
    }
    if let WorkspaceSource::Git(source) = &mutation.input.source {
        let git = &source.git;
        if git.source.is_empty()
            || git.source.len() > 64
            || !git
                .source
                .bytes()
                .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'_')
            || git.locator.is_empty()
            || git.locator.len() > 2_048
            || !git.locator.starts_with("https://")
            || git.reference.is_empty()
            || git.reference.len() > 512
            || git.commit.len() != 40
            || !git.commit.bytes().all(|byte| byte.is_ascii_hexdigit())
            || !(1..=50).contains(&git.depth)
        {
            return Err(schema_invalid(request_id, Some(&mutation.op), "input"));
        }
    }
    Ok(())
}

trait WorkspaceInput {
    fn labels(&self) -> &substrate_wire::Labels;
}

impl WorkspaceInput for WorkspaceCreateInput {
    fn labels(&self) -> &substrate_wire::Labels {
        &self.labels
    }
}

#[allow(clippy::too_many_lines)] // Validation order is the public refusal precedence.
pub(super) fn validate_exec_input(
    app: &App,
    private: &ResolvedPrivatePaths,
    mutation: &BoundMutation<ExecStartInput>,
    request_id: &str,
) -> Result<(), Response> {
    let input = &mutation.input;
    let allow = input.env.allow.iter().copied().collect::<BTreeSet<_>>();
    let shape_valid = input.workspace.starts_with("ws_")
        && input.workspace[3..]
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric())
        && input.argv.len() <= 256
        && !input.argv.is_empty()
        && input.argv.iter().all(|argument| {
            !argument.is_empty() && argument.len() <= 4096 && !argument.contains('\0')
        })
        && allow.len() == input.env.allow.len()
        && input.env.set.len() <= 64
        && input.env.set.iter().all(|(name, value)| {
            valid_environment_name(name)
                && value.len() <= 4096
                && !value.contains('\0')
                && !secretish_name(name)
        })
        && input.limits.timeout_ms > 0
        && input.limits.timeout_ms <= 86_400_000
        && input.limits.output_bytes > 0
        && input.limits.output_bytes <= 1_048_576
        && (1..=4096).contains(&input.limits.processes)
        && (1_048_576..=1_099_511_627_776).contains(&input.limits.memory_bytes)
        && (1..=86_400_000).contains(&input.limits.cpu_millis)
        && input
            .lease_ttl_ms
            .is_none_or(|ttl| (MIN_LEASE_TTL_MS..=MAX_LEASE_TTL_MS).contains(&ttl))
        && input
            .scratch
            .is_none_or(substrate_wire::StorageLimit::within_contract_bounds)
        && input.sandbox.required
        && input.sandbox.capability_snapshot.starts_with("sha256:")
        && input.sandbox.capability_snapshot.len() == 71
        && input.sandbox.capability_snapshot[7..]
            .bytes()
            .all(|byte| byte.is_ascii_hexdigit() && !byte.is_ascii_uppercase())
        && requires_shape_valid(&input.sandbox);
    if !shape_valid {
        return Err(schema_invalid(request_id, Some(&mutation.op), "input"));
    }
    // ADR 0054 decision 3: the key's shape, a schema rule, at its own address as the driver says.
    if input
        .sandbox
        .local_endpoint_key
        .as_deref()
        .is_some_and(|key| !substrate_wire::valid_local_endpoint_key(key))
    {
        return Err(schema_invalid(
            request_id,
            Some(&mutation.op),
            "sandbox.local_endpoint_key",
        ));
    }
    // One snapshot: the digest the start names is compared with, and every check below reads the
    // facts of, the same reading of the driver (design 34 § 6.3).
    let machine = app.driver.machine();
    let facts = machine.facts;
    if input.sandbox.capability_snapshot != machine.snapshot {
        return Err(failure(
            StatusCode::UNPROCESSABLE_ENTITY,
            request_id,
            Some(&mutation.op),
            ErrorClass::Refused,
            "exec.capability-stale",
            "The admitted capability snapshot is stale.",
            Some("capability_snapshot"),
            false,
        ));
    }
    check_image(&facts, input, mutation, request_id)?;
    check_exec_lists(&facts, &input.sandbox, mutation, request_id)?;
    check_confinement_requires(&facts, &input.sandbox, mutation, request_id)?;
    check_egress_aperture(
        &facts,
        &app.local_endpoints,
        &input.sandbox,
        &mutation.op,
        request_id,
    )?;
    check_secret_slots(&facts, mutation, request_id)?;
    check_read_only_files(private, &facts, mutation, request_id)?;
    check_writable_roots(app, &facts, mutation, request_id)?;
    check_workdir(&facts, mutation, request_id)?;
    check_read_only_roots(private, &facts, mutation, request_id)?;
    if !input.measurements.is_empty() && facts.exec_resource_usage.is_none() {
        return Err(failure(
            StatusCode::NOT_IMPLEMENTED,
            request_id,
            Some(&mutation.op),
            ErrorClass::Unserved,
            substrate_wire::EXEC_METRICS_UNSERVED,
            "The active host has not proved the requested execution resource counters.",
            Some("measurements"),
            false,
        ));
    }
    if let Some(scratch) = input.scratch {
        let Some(fact) = facts.exec_scratch_quota.as_ref() else {
            return Err(failure(
                StatusCode::NOT_IMPLEMENTED,
                request_id,
                Some(&mutation.op),
                ErrorClass::Unserved,
                substrate_wire::EXEC_SCRATCH_QUOTA_UNSERVED,
                "The active host has not proved hard per-exec scratch quotas.",
                Some("scratch"),
                false,
            ));
        };
        if scratch.max_bytes % fact.allocation_unit_bytes != 0
            || scratch.max_bytes > fact.max_bytes
            || scratch.max_inodes > fact.max_inodes
        {
            return Err(failure(
                StatusCode::INSUFFICIENT_STORAGE,
                request_id,
                Some(&mutation.op),
                ErrorClass::Exhausted,
                substrate_wire::EXEC_SCRATCH_QUOTA_LIMIT,
                "The requested scratch quota exceeds or misaligns with the proved host limit.",
                Some("scratch"),
                false,
            ));
        }
    }
    if !confinement_proved(&facts) {
        return Err(failure(
            StatusCode::NOT_IMPLEMENTED,
            request_id,
            Some(&mutation.op),
            ErrorClass::Unserved,
            "exec.sandbox-unavailable",
            "Required host confinement is not available.",
            Some("exec.namespaces"),
            false,
        ));
    }
    // Design 34 § 6.4: after the confinement check, so a start no driver may run still hears
    // `exec.sandbox-unavailable` first. The host publishes `exec.inline-capsule` whenever it
    // publishes the four Linux facts, so this answers no start the host admits.
    if mutation.input.capsule.is_some() && facts.exec_inline_capsule.is_none() {
        let refusal = capsule_unserved();
        return Err(failure(
            StatusCode::NOT_IMPLEMENTED,
            request_id,
            Some(&mutation.op),
            ErrorClass::Unserved,
            refusal.code,
            refusal.message,
            refusal.address,
            false,
        ));
    }
    Ok(())
}

/// The lexical half of `sandbox.requires` (design 30 § 4.4, ADR 0048 D4): it names at least one
/// family or property, carries no empty list and repeats no name. The closed schema states each
/// rule, so a start that breaks one is request shape, `request.schema-invalid` (422), answered
/// with the other shape checks and before the stale check, on the exec and the session routes.
fn requires_shape_valid(sandbox: &substrate_wire::ConfinementRequest) -> bool {
    sandbox
        .requires
        .as_ref()
        .is_none_or(|requires| substrate_wire::validate_confinement_requires(requires).is_ok())
}

/// The serving half of `sandbox.requires` (design 30 § 4.4, ADR 0048 D4), read against the
/// snapshot the start just proved current: the first family the snapshot does not serve is
/// `confinement.family-unserved` (501), then the first property it does not prove is
/// `confinement.fact-unserved` (501). Its lexical half (an empty object or list, a repeated
/// name) is request shape, answered `request.schema-invalid` (422) before the stale check. The
/// caller records each as refused before any dispatch. A start that names no requirement is
/// admitted as before.
fn check_confinement_requires(
    facts: &substrate_wire::CapabilityFacts,
    sandbox: &substrate_wire::ConfinementRequest,
    mutation: &BoundMutation<ExecStartInput>,
    request_id: &str,
) -> Result<(), Response> {
    let Some(requires) = sandbox.requires.as_ref() else {
        return Ok(());
    };
    if let Some((refusal, message)) = substrate_wire::confinement_requires_refusal(requires, facts)
    {
        return Err(failure(
            StatusCode::NOT_IMPLEMENTED,
            request_id,
            Some(&mutation.op),
            ErrorClass::Unserved,
            refusal.code,
            &message,
            refusal.address,
            false,
        ));
    }
    Ok(())
}

/// Rows 1 to 4 of design 37 § 6, in that order, for every driver: the lexical rules of the two
/// executable lists (`request.schema-invalid` at the member), a present and empty allow-list, a
/// deny-list without an allow-list, then a list whose fact the snapshot the start was admitted
/// against does not prove, the allow-list's first. Answered after `exec.capability-stale` and
/// before every other field's check; the caller records each as refused before any dispatch.
/// Code, status, address and message come from the wire crate's table and function. A session
/// start reaches this through the exec it embeds, so it has the exec start's addresses.
fn check_exec_lists(
    facts: &substrate_wire::CapabilityFacts,
    sandbox: &substrate_wire::ConfinementRequest,
    mutation: &BoundMutation<ExecStartInput>,
    request_id: &str,
) -> Result<(), Response> {
    use substrate_wire::WireValidationError::{
        ExecListEntryDuplicate, ExecListEntryInvalid, ExecListExceeded,
    };

    match substrate_wire::validate_exec_lists(sandbox) {
        Ok(()) => {}
        Err(
            ExecListExceeded { address }
            | ExecListEntryInvalid { address }
            | ExecListEntryDuplicate { address },
        ) => return Err(schema_invalid(request_id, Some(&mutation.op), address)),
        Err(_) => return Err(schema_invalid(request_id, Some(&mutation.op), "input")),
    }
    let refusal = if sandbox.exec_subpaths.as_ref().is_some_and(Vec::is_empty) {
        Some(fixed_exec_list_refusal(
            substrate_wire::EXEC_SANDBOX_EXEC_SUBPATHS_EMPTY,
        ))
    } else if sandbox.exec_subpaths.is_none() && !sandbox.exec_denied_paths.is_empty() {
        Some(fixed_exec_list_refusal(
            substrate_wire::CONFINEMENT_EXEC_DENIED_PATHS_WITHOUT_SUBPATHS,
        ))
    } else {
        substrate_wire::exec_lists_fact_refusal(sandbox, facts)
    };
    let Some((row, address, message)) = refusal else {
        return Ok(());
    };
    let status = StatusCode::from_u16(row.status).unwrap_or(StatusCode::INTERNAL_SERVER_ERROR);
    let class = if status == StatusCode::NOT_IMPLEMENTED {
        ErrorClass::Unserved
    } else {
        ErrorClass::Refused
    };
    Err(failure(
        status,
        request_id,
        Some(&mutation.op),
        class,
        row.code,
        &message,
        Some(address),
        false,
    ))
}

/// The refusals of a start that names an image (ADR 0055 decisions 7 and 8), in the host
/// driver's order: the digest's form (the lexical rule, before the fact), the `image.archive`
/// fact, an executable list, and `PWD` in `env.set`. Answered after `exec.capability-stale` and
/// before the executable lists' own checks, for every driver; the caller records each as refused
/// before any dispatch. A session start reaches this through the exec it embeds.
fn check_image(
    facts: &substrate_wire::CapabilityFacts,
    input: &ExecStartInput,
    mutation: &BoundMutation<ExecStartInput>,
    request_id: &str,
) -> Result<(), Response> {
    let Some(image) = input.image.as_ref() else {
        return Ok(());
    };
    let sandbox = &input.sandbox;
    let refusal = if !substrate_wire::valid_image_digest(&image.digest) {
        Some((substrate_wire::IMAGE_DIGEST_INVALID, "image"))
    } else if facts.image_archive.is_none() {
        Some((substrate_wire::IMAGE_ARCHIVE_UNSERVED, "image"))
    } else if sandbox.exec_subpaths.is_some() || !sandbox.exec_denied_paths.is_empty() {
        Some((substrate_wire::IMAGE_EXEC_LISTS_UNSERVED, "image"))
    } else if input.env.set.contains_key("PWD") {
        Some((substrate_wire::IMAGE_ENV_PWD_UNSERVED, "env.set"))
    } else {
        None
    };
    match refusal {
        None => Ok(()),
        Some((code, address)) => Err(image_failure(
            request_id,
            Some(&mutation.op),
            code,
            None,
            address,
        )),
    }
}

/// An image refusal as the wire crate's table states it: its status, class and fixed message,
/// or `message` where the row has none.
pub(super) fn image_failure(
    request_id: &str,
    operation: Option<&str>,
    code: &str,
    message: Option<&str>,
    address: &str,
) -> Response {
    let row = substrate_wire::image_refusal(code).expect("the wire crate publishes the row");
    failure(
        StatusCode::from_u16(row.status).unwrap_or(StatusCode::INTERNAL_SERVER_ERROR),
        request_id,
        operation,
        row.class,
        row.code,
        message.or(row.message).unwrap_or(row.code),
        Some(address),
        false,
    )
}

/// A row of design 37 § 6 the daemon answers with its fixed message at its one address (rows 2
/// and 3), read from the wire crate's table.
fn fixed_exec_list_refusal(code: &str) -> (substrate_wire::ExecListRefusal, &'static str, String) {
    let row = substrate_wire::EXEC_LIST_REFUSALS
        .into_iter()
        .find(|row| row.code == code)
        .expect("the wire crate publishes the row");
    let [address] = row.addresses else {
        unreachable!("row {code} is answered at one address");
    };
    let message = row.message.expect("the row has a fixed message");
    (row, address, message.to_owned())
}

/// Exec admission (ADR 0047 N6, design 34 § 6.4): the four Linux facts, or design 30's neutral
/// set — `confinement.family.process-run`, `.wait`, `.output-read` and `.limits`,
/// `confinement.whole-tree-kill` and `confinement.no-egress`, each present and `true`.
///
/// The host driver states the Linux arm and the namespace driver the neutral one. A snapshot that
/// carries part of either is not admission: a missing guarantee is a refusal, never an optimistic
/// reading of a partial set (invariant 3).
fn confinement_proved(facts: &substrate_wire::CapabilityFacts) -> bool {
    use substrate_wire::{ConfinementFamily, ConfinementProperty};

    let linux = facts.exec_namespaces.is_some()
        && facts.exec_cgroup_limits.is_some()
        && facts.exec_cgroup_kill == Some(true)
        && facts.exec_no_egress == Some(true);
    let neutral = [
        ConfinementFamily::ProcessRun,
        ConfinementFamily::Wait,
        ConfinementFamily::OutputRead,
        ConfinementFamily::Limits,
    ]
    .into_iter()
    .all(|family| facts.serves_family(family))
        && facts.proves(ConfinementProperty::WholeTreeKill)
        && facts.confinement_no_egress == Some(true);
    linux || neutral
}

/// The published row for an inline capsule a driver does not serve, read from the wire crate's
/// one table so the code, address and message cannot drift from the bundle's vector.
fn capsule_unserved() -> substrate_wire::UnservedRefusal {
    substrate_wire::DRIVER_UNSERVED_REFUSALS
        .into_iter()
        .find(|refusal| refusal.code == substrate_wire::EXEC_INLINE_CAPSULE_UNSERVED)
        .expect("the wire crate publishes the inline-capsule refusal")
}

/// Daemon-side admission for the apertures a start selects, by name (ADR 0013, design 26 § 2).
///
/// Shape, then capability, then declaration — the same order the driver uses independently, so a
/// caller hears the same answer whichever layer sees the request first. The published fact is the
/// declared names and their pinned destinations, so this needs no access to daemon configuration
/// and gets none. A list is held to the same per-name rules as one `aperture`, answered at the
/// list's address, and every name in it must be declared.
///
/// A name may select a local endpoint (ADR 0054). One this daemon declared whose mechanism the
/// fact leaves out is `exec.local-endpoints-unserved`, named from `local_endpoints`, the
/// declared names, before the fact is read; a key beside no selected local endpoint is
/// `exec.local-endpoint-key-without-endpoint`. A published element is a local endpoint when its
/// destination is `local:<port>`.
#[allow(clippy::too_many_lines)] // One admission sequence, in the driver's order.
/// Shared with a workload deploy (ADR 0056 decision 10 step 7), which answers the code an exec
/// start naming the same aperture answers.
pub(super) fn check_egress_aperture(
    facts: &substrate_wire::CapabilityFacts,
    local_endpoints: &[String],
    sandbox: &substrate_wire::ConfinementRequest,
    operation: &str,
    request_id: &str,
) -> Result<(), Response> {
    let local_refusal = |code: &str, address: &str| {
        let refusal = substrate_wire::exec_start_refusal(code)
            .unwrap_or(substrate_wire::LOCAL_ENDPOINT_REFUSALS[1]);
        failure(
            StatusCode::from_u16(refusal.status).unwrap_or(StatusCode::UNPROCESSABLE_ENTITY),
            request_id,
            Some(operation),
            refusal.class,
            refusal.code,
            refusal.message,
            Some(address),
            false,
        )
    };
    let without_endpoint = || {
        local_refusal(
            substrate_wire::EXEC_LOCAL_ENDPOINT_KEY_WITHOUT_ENDPOINT,
            "sandbox.local_endpoint_key",
        )
    };
    let listed = !sandbox.apertures.is_empty();
    if let Err(error) = substrate_wire::validate_aperture_selection(sandbox) {
        let name_address = if listed {
            "sandbox.apertures"
        } else {
            "sandbox.network.aperture"
        };
        let (code, message, address) = match error {
            // Design 26 § 2: the list's own length and uniqueness rules.
            substrate_wire::WireValidationError::AperturesTooFew
            | substrate_wire::WireValidationError::AperturesTooMany
            | substrate_wire::WireValidationError::ApertureListedTwice => {
                let refusal = substrate_wire::exec_start_refusal_for(&error)
                    .unwrap_or(substrate_wire::APERTURE_LIST_REFUSALS[0]);
                (refusal.code, refusal.message, "sandbox.apertures")
            }
            substrate_wire::WireValidationError::ApertureDestinationInRequest => (
                "exec.aperture-destination-in-request",
                "An egress aperture is selected by name; a destination may not appear in a request.",
                name_address,
            ),
            // Named apart from the destination refusal for the same reason that one exists: an
            // escalation an operator can read is worth more than a schema complaint (ADR 0014).
            substrate_wire::WireValidationError::ApertureCeilingInRequest => (
                "exec.aperture-ceiling-in-request",
                "An egress aperture byte ceiling is declared by the operator; it may not appear in a request.",
                name_address,
            ),
            substrate_wire::WireValidationError::InvalidApertureName => (
                "exec.aperture-name-invalid",
                "An egress aperture name must match [a-z][a-z0-9_]{0,63}.",
                name_address,
            ),
            _ if listed => (
                "exec.aperture-mode-mismatch",
                "A sandbox with an aperture list asks for network \"aperture\" and names no single aperture beside it.",
                "sandbox.apertures",
            ),
            _ => (
                "exec.aperture-mode-mismatch",
                "A sandbox asks for network \"aperture\" with a name, or \"none\" without one.",
                "sandbox.network",
            ),
        };
        return Err(failure(
            StatusCode::UNPROCESSABLE_ENTITY,
            request_id,
            Some(operation),
            ErrorClass::Refused,
            code,
            message,
            Some(address),
            false,
        ));
    }
    let names: Vec<&str> = if listed {
        sandbox.apertures.iter().map(String::as_str).collect()
    } else {
        sandbox.aperture.as_deref().into_iter().collect()
    };
    if names.is_empty() {
        if sandbox.local_endpoint_key.is_some() {
            return Err(without_endpoint());
        }
        return Ok(());
    }
    let is_published = |name: &str| {
        facts
            .exec_egress_apertures
            .as_ref()
            .is_some_and(|published| published.iter().any(|fact| fact.name == name))
    };
    if names
        .iter()
        .any(|name| local_endpoints.iter().any(|declared| declared == name) && !is_published(name))
    {
        let name_address = if listed {
            "sandbox.apertures"
        } else {
            "sandbox.network.aperture"
        };
        return Err(local_refusal(
            substrate_wire::EXEC_LOCAL_ENDPOINTS_UNSERVED,
            name_address,
        ));
    }
    let Some(published) = facts.exec_egress_apertures.as_ref() else {
        return Err(failure(
            StatusCode::NOT_IMPLEMENTED,
            request_id,
            Some(operation),
            ErrorClass::Unserved,
            "exec.egress-apertures-unserved",
            "Egress apertures are not served by this host.",
            Some("exec.network-aperture"),
            false,
        ));
    };
    if let Some(name) = names
        .iter()
        .find(|name| !published.iter().any(|fact| fact.name == **name))
    {
        return Err(failure(
            StatusCode::NOT_IMPLEMENTED,
            request_id,
            Some(operation),
            ErrorClass::Unserved,
            "exec.aperture-undeclared",
            // The name, never a destination: an operator debugging a harness needs to know which
            // aperture was asked for, and a name is deployment vocabulary.
            &format!("Egress aperture {name} is not declared on this host."),
            Some("exec.network-aperture"),
            false,
        ));
    }
    if sandbox.local_endpoint_key.is_some()
        && !names.iter().any(|name| {
            published.iter().any(|fact| {
                fact.name == *name
                    && fact
                        .destination
                        .starts_with(substrate_wire::LOCAL_ENDPOINT_DESTINATION_PREFIX)
            })
        })
    {
        return Err(without_endpoint());
    }
    Ok(())
}

/// Daemon-side admission for the working directory a start names (design 26 § 1).
///
/// Shape, then capability — the driver's order. Whether the directory exists is the driver's
/// question, answered against the mounts it places.
/// Daemon-side admission for the writable roots a start names (ADR 0038).
///
/// Every lexical rule first, then the fact of each kind: a host root whose name
/// `exec.writable-roots.host` does not list, or a Git root while `exec.writable-roots.git` is not
/// published, is unserved with that name. Refused before dispatch, so the ledger records it.
fn check_writable_roots(
    app: &App,
    facts: &substrate_wire::CapabilityFacts,
    mutation: &BoundMutation<ExecStartInput>,
    request_id: &str,
) -> Result<(), Response> {
    let Err(error) = substrate_wire::admit_writable_roots(&mutation.input, facts) else {
        // ADR 0038 kind 2: what the request alone shows about its Git roots, before any of the
        // named workspaces is looked up.
        return app
            .driver
            .check_git_roots_request(&mutation.input)
            .map_err(|error| driver_failure(request_id, Some(&mutation.op), &error));
    };
    let (refusal, message) = substrate_wire::writable_root_refusal(&error).unwrap_or_else(|| {
        let refusal = substrate_wire::WRITABLE_ROOT_REFUSALS[1];
        (refusal, refusal.message.to_owned())
    });
    Err(failure(
        StatusCode::from_u16(refusal.status).unwrap_or(StatusCode::UNPROCESSABLE_ENTITY),
        request_id,
        Some(&mutation.op),
        refusal.class,
        refusal.code,
        &message,
        Some("writable_roots"),
        false,
    ))
}

fn check_workdir(
    facts: &substrate_wire::CapabilityFacts,
    mutation: &BoundMutation<ExecStartInput>,
    request_id: &str,
) -> Result<(), Response> {
    let input = &mutation.input;
    if input.workdir.is_none() {
        return Ok(());
    }
    let refusal = match substrate_wire::validate_workdir(input) {
        Err(error) => substrate_wire::exec_start_refusal_for(&error)
            .unwrap_or(substrate_wire::WORKDIR_REFUSALS[0]),
        // The unserved refusal, last in the design's order.
        Ok(()) if facts.exec_workdir != Some(true) => substrate_wire::WORKDIR_REFUSALS[3],
        Ok(()) => return Ok(()),
    };
    Err(failure(
        StatusCode::from_u16(refusal.status).unwrap_or(StatusCode::UNPROCESSABLE_ENTITY),
        request_id,
        Some(&mutation.op),
        refusal.class,
        refusal.code,
        refusal.message,
        Some("workdir"),
        false,
    ))
}

/// Daemon-side admission for the slots a start names (ADR 0012).
///
/// Shape, then capability, then declaration — the same order the driver uses, so a caller hears the
/// same answer whichever layer sees the request first. The published fact is the sorted list of
/// declared **names**, so this needs no access to any path and gets none.
fn check_secret_slots(
    facts: &substrate_wire::CapabilityFacts,
    mutation: &BoundMutation<ExecStartInput>,
    request_id: &str,
) -> Result<(), Response> {
    let requested = &mutation.input.secret_slots;
    if requested.is_empty() {
        return Ok(());
    }
    if substrate_wire::validate_secret_slots(requested).is_err() {
        return Err(failure(
            StatusCode::UNPROCESSABLE_ENTITY,
            request_id,
            Some(&mutation.op),
            ErrorClass::Refused,
            "exec.secret-slot-descriptor-invalid",
            "A named secret slot is outside the closed descriptor bounds.",
            Some("secret_slots"),
            false,
        ));
    }
    let Some(published) = facts.secrets_slots.as_ref() else {
        return Err(failure(
            StatusCode::NOT_IMPLEMENTED,
            request_id,
            Some(&mutation.op),
            ErrorClass::Unserved,
            "exec.secret-slots-unserved",
            "Sealed secret slots are not served by this host.",
            Some("secret_slots"),
            false,
        ));
    };
    for slot in requested {
        if !published.contains(&slot.slot) {
            return Err(failure(
                StatusCode::UNPROCESSABLE_ENTITY,
                request_id,
                Some(&mutation.op),
                ErrorClass::Refused,
                "exec.secret-slot-unknown",
                // The slot name, never its material: an error may say which slot and nothing about
                // what is in it (`docs/design/04-security-and-isolation.md`).
                &format!("Secret slot {} is not declared on this host.", slot.slot),
                Some("secret_slots"),
                false,
            ));
        }
    }
    Ok(())
}

/// Daemon-side admission for declared read-only roots (ADR 0010, bundle `0.23.0`).
///
/// Shape, then capability, as for read-only files, and after every other confinement-input check, so
/// a start those already refused keeps the answer it had before this check existed. The published
/// list requires `exec.read-only-roots`; a host whose snapshot omits it never receives a start
/// naming a root, and the caller hears `exec.sandbox-unavailable`, the answer that fact's absence
/// is published to mean. Whether each host path is present and a directory reached without a
/// symlink is the driver's question, answered against the descriptor it pins.
///
/// Last, with the fact published: a root whose host path equals, lies under or contains a path
/// this daemon keeps private ([`PrivateHostPaths`](crate::PrivateHostPaths)) is
/// `exec.read-only-root-absent` (ADR 0010, amendment of 2026-11-22). The caller records it as
/// refused before any dispatch.
fn check_read_only_roots(
    private: &ResolvedPrivatePaths,
    facts: &substrate_wire::CapabilityFacts,
    mutation: &BoundMutation<ExecStartInput>,
    request_id: &str,
) -> Result<(), Response> {
    let input = &mutation.input;
    if input.read_only_roots.is_empty() {
        return Ok(());
    }
    if let Err(error) = substrate_wire::validate_read_only_roots(&input.read_only_roots) {
        return Err(failure(
            StatusCode::UNPROCESSABLE_ENTITY,
            request_id,
            Some(&mutation.op),
            ErrorClass::Refused,
            substrate_wire::READ_ONLY_ROOT_INVALID,
            &substrate_wire::read_only_root_invalid_message(&error),
            Some("read_only_roots"),
            false,
        ));
    }
    if facts.exec_read_only_roots.is_none() {
        return Err(failure(
            StatusCode::NOT_IMPLEMENTED,
            request_id,
            Some(&mutation.op),
            ErrorClass::Unserved,
            "exec.sandbox-unavailable",
            "This host does not publish exec.read-only-roots, so no declared read-only root can \
             be bound.",
            Some("read_only_roots"),
            false,
        ));
    }
    let host_paths = input
        .read_only_roots
        .iter()
        .map(|root| root.host_path.as_str());
    if private.meets_a_root(host_paths) {
        return Err(failure(
            StatusCode::UNPROCESSABLE_ENTITY,
            request_id,
            Some(&mutation.op),
            ErrorClass::Refused,
            substrate_wire::READ_ONLY_ROOT_ABSENT,
            READ_ONLY_ROOT_PRIVATE_MESSAGE,
            Some("read_only_roots"),
            false,
        ));
    }
    Ok(())
}

/// The message of `exec.read-only-root-absent` for a root whose host path meets a path this
/// daemon keeps private (ADR 0010, amendment of 2026-11-22). It names no entry of that set. What
/// a caller learns from it is whether the path it named meets the set, which the amendment
/// accepts.
const READ_ONLY_ROOT_PRIVATE_MESSAGE: &str = "A declared read-only root is not admitted: its \
                                              host path meets a path this host keeps private.";
/// The same for `exec.read-only-file-absent` (ADR 0033, amendment of 2026-11-22).
const READ_ONLY_FILE_PRIVATE_MESSAGE: &str = "A declared read-only file is not admitted: its \
                                              host path meets a path this host keeps private.";

/// Daemon-side admission for declared read-only host files (ADR 0033).
///
/// Shape, then capability — the order the driver uses independently, so a caller hears the same
/// answer whichever layer sees the request first. Whether each host path exists, is a regular file
/// and is reached without a symlink is the driver's question, answered against the object it pins.
///
/// Last, with the fact published, and the daemon's alone: a file whose host path equals or lies
/// under a path this daemon keeps private
/// ([`PrivateHostPaths`](crate::PrivateHostPaths)) is `exec.read-only-file-absent`
/// (ADR 0033, amendment of 2026-11-22). The caller records it as refused before any dispatch.
fn check_read_only_files(
    private: &ResolvedPrivatePaths,
    facts: &substrate_wire::CapabilityFacts,
    mutation: &BoundMutation<ExecStartInput>,
    request_id: &str,
) -> Result<(), Response> {
    let input = &mutation.input;
    if input.read_only_files.is_empty() {
        return Ok(());
    }
    if let Err(error) =
        substrate_wire::validate_read_only_files(&input.read_only_files, &input.read_only_roots)
    {
        let code = substrate_wire::read_only_file_refusal(&error)
            .unwrap_or(substrate_wire::READ_ONLY_FILE_PATH_INVALID);
        return Err(failure(
            StatusCode::UNPROCESSABLE_ENTITY,
            request_id,
            Some(&mutation.op),
            ErrorClass::Refused,
            code,
            &format!("A declared read-only file is invalid: {error}."),
            Some("read_only_files"),
            false,
        ));
    }
    if facts.exec_read_only_files.is_none() {
        return Err(failure(
            StatusCode::NOT_IMPLEMENTED,
            request_id,
            Some(&mutation.op),
            ErrorClass::Unserved,
            substrate_wire::READ_ONLY_FILES_UNSERVED,
            "Declared read-only files are not served by this host.",
            Some("read_only_files"),
            false,
        ));
    }
    let host_paths = input
        .read_only_files
        .iter()
        .map(|file| file.host_path.as_str());
    if private.meets_a_file(host_paths) {
        return Err(failure(
            StatusCode::UNPROCESSABLE_ENTITY,
            request_id,
            Some(&mutation.op),
            ErrorClass::Refused,
            substrate_wire::READ_ONLY_FILE_ABSENT,
            READ_ONLY_FILE_PRIVATE_MESSAGE,
            Some("read_only_files"),
            false,
        ));
    }
    Ok(())
}

pub(super) fn validate_pipe_session_input(
    app: &App,
    private: &ResolvedPrivatePaths,
    mutation: &BoundMutation<PipeSessionStartInput>,
    request_id: &str,
) -> Result<(), Response> {
    let exec_mutation = BoundMutation {
        op: mutation.op.clone(),
        input: mutation.input.exec.clone(),
        request_hash: mutation.request_hash.clone(),
        attribution: mutation.attribution.clone(),
    };
    // The mode gate is outermost, because the mode decides which contract the rest of the request
    // is read under. A terminal this deployment never proved it can give is refused by name — not
    // as the confinement refusal a pipe session would also get, and never served as pipes instead
    // (design 13, invariant 3).
    //
    // **The fact outranks the window shape**, and the order is asserted rather than incidental
    // (`vectors/http/pty-session-unserved-outranks-a-missing-window.json`). Both refusals can apply
    // to one request; only one of them is worth acting on. `session.window-invalid` invites the
    // client to add a window and try again, which on a deployment with no terminals is a retry that
    // can never succeed. `session.pty-unserved` says *stop*, which is the true answer.
    let input = &mutation.input;
    if input.capture == substrate_wire::CaptureMode::Unrecorded {
        let (status, class, code, message) =
            if app.driver.machine().facts.sessions_unrecorded != Some(true) {
                (
                    StatusCode::NOT_IMPLEMENTED,
                    ErrorClass::Unserved,
                    substrate_wire::SESSION_CAPTURE_UNSERVED,
                    "This driver does not support unrecorded sessions.",
                )
            } else if !app.allow_unrecorded_sessions {
                (
                    StatusCode::FORBIDDEN,
                    ErrorClass::Refused,
                    substrate_wire::SESSION_CAPTURE_DISALLOWED,
                    "Deployment policy does not permit unrecorded sessions.",
                )
            } else {
                (StatusCode::OK, ErrorClass::Refused, "", "")
            };
        if status != StatusCode::OK {
            return Err(failure(
                status,
                request_id,
                Some(&mutation.op),
                class,
                code,
                message,
                Some("capture"),
                false,
            ));
        }
    }
    if input.mode == substrate_wire::SessionMode::Pty
        && app.driver.machine().facts.sessions_pty != Some(true)
    {
        return Err(failure(
            StatusCode::NOT_IMPLEMENTED,
            request_id,
            Some(&mutation.op),
            ErrorClass::Unserved,
            substrate_wire::SESSION_PTY_UNSERVED,
            "This deployment did not prove it can give a confined process a controlling terminal.",
            Some("mode"),
            false,
        ));
    }
    if substrate_wire::validate_session_window(input.mode, input.window.as_ref()).is_err() {
        return Err(failure(
            StatusCode::UNPROCESSABLE_ENTITY,
            request_id,
            Some(&mutation.op),
            ErrorClass::Refused,
            substrate_wire::SESSION_WINDOW_INVALID,
            "A pty session declares an initial window within the closed cell bounds, and a raw-pipe session declares none.",
            Some("window"),
            false,
        ));
    }
    if !pipe_confinement_available(&app.driver.machine().facts) {
        return Err(failure(
            StatusCode::NOT_IMPLEMENTED,
            request_id,
            Some(&mutation.op),
            ErrorClass::Unserved,
            substrate_wire::SESSION_CONFINEMENT_UNAVAILABLE,
            "Raw-pipe sessions require complete namespaces and cgroup limits, whole-tree kill, explicit leases, no egress, and bounded output.",
            Some("session"),
            false,
        ));
    }
    let input = &mutation.input;
    if input.exec.wait
        || input.exec.lease_ttl_ms.is_none()
        || input.input_limit_bytes == 0
        || input.input_limit_bytes > PIPE_MAX_INPUT_BYTES
        || input.frame_limit_bytes == 0
        || input.frame_limit_bytes > PIPE_MAX_FRAME_BYTES
        || input.queued_frames == 0
        || input.queued_frames > PIPE_MAX_QUEUED_FRAMES
    {
        return Err(schema_invalid(request_id, Some(&mutation.op), "input"));
    }
    // **Last, so the two ports rank it the same.** The exec shape is checked here *and* by
    // `ProcessRuntime::admit`, which the driver reaches only after its own `wait` and session-bound
    // checks — so with this call where it used to be (before them) the two implementations of one
    // contract ranked the same pair of refusals in opposite orders. It was invisible only because
    // this port answers `request.schema-invalid` for both, differing in `address`, which is
    // precisely why a pin that read the code could not see it.
    validate_exec_input(app, private, &exec_mutation, request_id)?;
    Ok(())
}

pub(super) fn pipe_confinement_available(facts: &substrate_wire::CapabilityFacts) -> bool {
    let namespaces = facts.exec_namespaces.as_ref();
    let cgroups = facts.exec_cgroup_limits.as_ref();
    namespaces.is_some_and(|value| {
        value.user && value.mount && value.pid && value.ipc && value.uts && value.network
    }) && cgroups.is_some_and(|value| value.processes && value.memory && value.cpu)
        && facts.exec_cgroup_kill == Some(true)
        && facts.exec_no_egress == Some(true)
        && facts.leases_explicit == Some(true)
        && facts.exec_output_limit_bytes.is_some_and(|value| value > 0)
}

fn valid_environment_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 128
        && name.bytes().enumerate().all(|(index, byte)| {
            if index == 0 {
                byte.is_ascii_uppercase()
            } else {
                byte.is_ascii_uppercase() || byte.is_ascii_digit() || byte == b'_'
            }
        })
}

fn secretish_name(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    [
        "authorization",
        "bearer",
        "credential",
        "password",
        "proxy",
        "secret",
        "token",
    ]
    .iter()
    .any(|fragment| lower.contains(fragment))
}

#[allow(clippy::too_many_arguments)] // These fields are the exact durable admission tuple.
pub(super) async fn begin<T>(
    app: &App,
    identity: &Identity,
    request_id: &str,
    operation_kind: &str,
    method: &str,
    address: &str,
    mutation: &BoundMutation<T>,
    capability_snapshot: Option<String>,
    resource: Option<String>,
) -> Option<Response> {
    let new = new_operation(
        app,
        identity,
        operation_kind,
        method,
        address,
        mutation,
        capability_snapshot,
        resource,
    );
    reservation_response(
        app.store_io(|| app.store.reserve(&new)).await,
        request_id,
        &mutation.op,
    )
}

#[allow(clippy::too_many_arguments)]
pub(super) fn new_operation<T>(
    app: &App,
    identity: &Identity,
    operation_kind: &str,
    _method: &str,
    _address: &str,
    mutation: &BoundMutation<T>,
    capability_snapshot: Option<String>,
    resource: Option<String>,
) -> NewOperation {
    NewOperation {
        scope: app.scope(identity),
        operation: mutation.op.clone(),
        operation_kind: operation_kind.to_owned(),
        request_hash: mutation.request_hash.clone(),
        accepted_at: app.authority.now().to_rfc3339(),
        capability_snapshot: capability_snapshot.or_else(|| Some(app.driver.machine().snapshot)),
        actor: identity.actor.clone(),
        principal: identity.principal.clone(),
        grant_ref: mutation
            .attribution
            .as_ref()
            .map(|value| value.grant_ref.clone()),
        platform_principal: mutation
            .attribution
            .as_ref()
            .map(|value| value.platform_principal.clone()),
        resource,
    }
}

pub(super) fn reservation_response(
    reservation: Result<Reservation, StoreError>,
    request_id: &str,
    operation: &str,
) -> Option<Response> {
    match reservation {
        Ok(Reservation::Accepted) => {
            super::health::dispatch_admitted();
            None
        }
        Ok(Reservation::Replay(answer)) => Some(replay(request_id, operation, answer)),
        Ok(Reservation::Conflict) => Some(conflict(
            request_id,
            operation,
            "operation.request-conflict",
            "Operation id is already bound to different input.",
            "operation",
        )),
        // A row under another grant, found by the transaction that would have accepted: the store
        // compared the grant before it answered from the row (ADR 0017).
        Ok(Reservation::GrantConflict) => Some(grant_conflict(request_id, operation)),
        Ok(Reservation::Pending(_)) => Some(outcome_unknown(request_id, operation)),
        Ok(Reservation::Capacity(_)) => Some(operation_ledger_capacity(request_id)),
        // The accepting transaction found a workspace frozen, its own or a bound Git root whose
        // lease fell due after admission: the same refusal admission gives, never a retriable
        // store failure.
        Err(StoreError::WorkspaceFrozen) => Some(workspace_frozen_refusal(request_id, operation)),
        Err(error) => Some(store_failure(request_id, Some(operation), &error)),
    }
}

#[allow(clippy::too_many_arguments)]
pub(super) async fn refuse_before_dispatch<T>(
    app: &App,
    identity: &Identity,
    request_id: &str,
    operation_kind: &str,
    method: &str,
    address: &str,
    mutation: &BoundMutation<T>,
    error: &DriverError,
) -> Response {
    let response = driver_failure(request_id, Some(&mutation.op), error);
    refuse_before_dispatch_response(
        app,
        identity,
        request_id,
        operation_kind,
        method,
        address,
        mutation,
        response,
    )
    .await
}

#[allow(clippy::too_many_arguments)]
pub(super) async fn refuse_workspace_mutation<T>(
    app: &App,
    identity: &Identity,
    request_id: &str,
    operation_kind: &str,
    method: &str,
    address: &str,
    mutation: &BoundMutation<T>,
    response: Response,
) -> Response {
    refuse_before_dispatch_response(
        app,
        identity,
        request_id,
        operation_kind,
        method,
        address,
        mutation,
        response,
    )
    .await
}

#[allow(clippy::too_many_arguments)]
pub(super) async fn refuse_before_dispatch_response<T>(
    app: &App,
    identity: &Identity,
    request_id: &str,
    operation_kind: &str,
    method: &str,
    address: &str,
    mutation: &BoundMutation<T>,
    response: Response,
) -> Response {
    let new = NewOperation {
        scope: app.scope(identity),
        operation: mutation.op.clone(),
        operation_kind: operation_kind.to_owned(),
        request_hash: mutation.request_hash.clone(),
        accepted_at: app.authority.now().to_rfc3339(),
        capability_snapshot: None,
        actor: identity.actor.clone(),
        principal: identity.principal.clone(),
        grant_ref: mutation
            .attribution
            .as_ref()
            .map(|value| value.grant_ref.clone()),
        platform_principal: mutation
            .attribution
            .as_ref()
            .map(|value| value.platform_principal.clone()),
        resource: None,
    };
    let _ = (method, address);
    // The request passed its envelope and its context, so a row another request wrote first
    // answers before this refusal does.
    record_bound_refusal(app, request_id, &new, response, AgainstARow::Yields).await
}

pub(super) async fn finish_success<T: Serialize + Sync>(
    app: &App,
    scope: &Scope,
    request_id: &str,
    operation: &str,
    status: StatusCode,
    resource_id: Option<&str>,
    result: T,
) -> Response {
    if let Err(error) = app
        .store_io(|| {
            app.store.complete_success(
                scope,
                operation,
                &app.authority.now().to_rfc3339(),
                status.as_u16(),
                resource_id,
                &result,
            )
        })
        .await
    {
        return store_failure(request_id, Some(operation), &error);
    }
    completed(&app.store, status, request_id, operation, result)
}

pub(super) async fn finish_exec(
    app: &App,
    scope: &Scope,
    request_id: &str,
    operation: &str,
    status: StatusCode,
    observation: ExecObservation,
) -> Response {
    finish_exec_leased(app, scope, request_id, operation, status, observation, None).await
}

#[allow(clippy::too_many_arguments)]
pub(super) async fn finish_exec_leased(
    app: &App,
    scope: &Scope,
    request_id: &str,
    operation: &str,
    status: StatusCode,
    observation: ExecObservation,
    lease: Option<&NewLease>,
) -> Response {
    let write = app
        .store_io(|| {
            app.store.complete_exec_leased(
                scope,
                operation,
                &app.authority.now().to_rfc3339(),
                status.as_u16(),
                &observation.resource,
                &observation.stdout,
                &observation.stderr,
                observation.stdout_truncated,
                observation.stderr_truncated,
                observation.output_complete,
                observation.cgroup.as_deref(),
                observation.leader_pid,
                lease,
            )
        })
        .await;
    let authoritative = match write {
        Ok(ExecWrite::PersistedExact(stored)) => {
            app.driver.acknowledge_exec(&observation);
            stored.resource
        }
        Ok(ExecWrite::Superseded(stored)) => {
            app.driver.discard_superseded_exec(&observation.resource.id);
            stored.resource
        }
        Ok(ExecWrite::PersistedTransformed(stored)) => stored.resource,
        Ok(ExecWrite::Retired) => {
            app.driver.discard_superseded_exec(&observation.resource.id);
            return finish_exec_retired_race(
                app,
                scope,
                request_id,
                operation,
                &observation.resource.id,
            )
            .await;
        }
        Err(error) => return store_failure(request_id, Some(operation), &error),
    };
    completed(&app.store, status, request_id, operation, authoritative)
}

pub(super) async fn finish_pipe_session_start(
    app: &App,
    scope: &Scope,
    request_id: &str,
    operation: &str,
    provisional: &PipeSession,
    observation: ExecObservation,
    lease: &NewLease,
) -> Response {
    let mut session = provisional.clone();
    session.state = SessionState::Ready;
    session.attachment = SessionAttachmentState::Available;
    session.observed_at = observation.resource.observed_at;
    session.exit.clone_from(&observation.resource.exit);
    session.lease = lease.observation();
    let stored = stored_exec(&observation);
    match app
        .store_io(|| {
            app.store.complete_pipe_session_start(
                scope,
                operation,
                &app.authority.now().to_rfc3339(),
                StatusCode::ACCEPTED.as_u16(),
                &session,
                &stored,
                lease,
            )
        })
        .await
    {
        Ok((authoritative, authoritative_exec)) => {
            if authoritative_exec == stored {
                app.driver.acknowledge_exec(&observation);
            } else {
                // A terminal exec recorded before this write kept its place (as in
                // `finish_exec_leased`); the start's stale observation is superseded.
                app.driver.discard_superseded_exec(&observation.resource.id);
            }
            completed(
                &app.store,
                StatusCode::ACCEPTED,
                request_id,
                operation,
                authoritative,
            )
        }
        Err(error) => store_failure(request_id, Some(operation), &error),
    }
}

pub(super) async fn finish_pipe_session_observation(
    app: &App,
    scope: &Scope,
    request_id: &str,
    operation: &str,
    session_id: &str,
    observation: ExecObservation,
) -> Response {
    let stored = stored_exec(&observation);
    match app
        .store_io(|| {
            app.store.complete_pipe_session_observation(
                scope,
                operation,
                &app.authority.now().to_rfc3339(),
                StatusCode::OK.as_u16(),
                session_id,
                &stored,
            )
        })
        .await
    {
        Ok(session) => {
            app.driver.acknowledge_exec(&observation);
            completed(&app.store, StatusCode::OK, request_id, operation, session)
        }
        Err(error) => store_failure(request_id, Some(operation), &error),
    }
}

pub(super) fn stored_exec(observation: &ExecObservation) -> StoredExec {
    StoredExec {
        resource: observation.resource.clone(),
        stdout: observation.stdout.clone(),
        stderr: observation.stderr.clone(),
        stdout_truncated: observation.stdout_truncated,
        stderr_truncated: observation.stderr_truncated,
        output_complete: observation.output_complete,
        cgroup: observation.cgroup.clone(),
        leader_pid: observation.leader_pid,
    }
}

pub(super) fn observation_from_stored(stored: StoredExec) -> ExecObservation {
    ExecObservation {
        resource: stored.resource,
        stdout: stored.stdout,
        stderr: stored.stderr,
        stdout_truncated: stored.stdout_truncated,
        stderr_truncated: stored.stderr_truncated,
        stdout_kept: None,
        stderr_kept: None,
        output_complete: stored.output_complete,
        cgroup: stored.cgroup,
        leader_pid: stored.leader_pid,
        end_of_run: None,
    }
}

pub(super) fn stored_output(
    app: &App,
    stored: &StoredExec,
    exec_id: &str,
    query: &ExecOutputQuery,
) -> Result<OutputSlice, DriverError> {
    if stored.resource.unrecorded_output.is_some() {
        return Err(DriverError::refused(
            "exec.output-unrecorded",
            "Terminal content was intentionally not recorded; no replay is available.",
            "output",
        ));
    }
    let limit = app
        .driver
        .machine()
        .facts
        .exec_output_limit_bytes
        .unwrap_or(0);
    if query.limit_bytes > limit {
        return Err(DriverError::exhausted(
            "exec.output-limit",
            "Requested output range exceeds the probed limit.",
            "limit",
        ));
    }
    let (source, truncated) = match query.stream {
        substrate_wire::OutputStream::Stdout => (&stored.stdout, stored.stdout_truncated),
        substrate_wire::OutputStream::Stderr => (&stored.stderr, stored.stderr_truncated),
    };
    let start = usize::try_from(query.offset)
        .unwrap_or(usize::MAX)
        .min(source.len());
    let end = start
        .saturating_add(usize::try_from(query.limit_bytes).unwrap_or(usize::MAX))
        .min(source.len());
    Ok(OutputSlice {
        exec: exec_id.to_owned(),
        stream: query.stream,
        offset: query.offset,
        returned_bytes: u64::try_from(end - start).expect("usize fits u64"),
        next_offset: u64::try_from(end).expect("usize fits u64"),
        eof: stored.output_complete && end == source.len(),
        truncated,
        content: Base64Content {
            encoding: Base64Encoding::Base64,
            data: base64::engine::general_purpose::STANDARD.encode(&source[start..end]),
        },
        observed_at: app.authority.now(),
    })
}

pub(super) async fn finish_driver_error(
    app: &App,
    scope: &Scope,
    request_id: &str,
    operation: &str,
    resource_id: Option<&str>,
    error: &DriverError,
) -> Response {
    // **Per code, from one place.** This used to be `detail.retriable = false;` — every driver
    // refusal, unconditionally — which contradicted `contracts/substrate-wire/0.10.0/refusals.json`
    // and `vectors/http/pty-session-exhausted.json`, both of which publish `retriable: true` for
    // `session.pty-exhausted` on design 13's reason: "the host's pty count is a global resource
    // other tenants can fill and free". Deriving it from `DriverErrorClass` instead is the other
    // wrong answer: `exhausted` is retriable at the port and `workspace.write-limit` is `exhausted`
    // and never retriable, which is why frozen `0.1.0`-`0.4.0` vectors pin `false` for five
    // released codes. `session_refusal_is_retriable` is the per-code table; everything not in it
    // keeps the `false` those vectors pin. The same `detail` goes to the body and to the durable
    // ledger below, so this is one value in one place.
    let (status, mut detail) = driver_detail(Some(operation), error);
    detail.retriable = substrate_wire::session_refusal_is_retriable(&detail.code);
    if let Err(store_error) = app
        .store_io(|| {
            app.store.complete_error(
                scope,
                operation,
                &app.authority.now().to_rfc3339(),
                status.as_u16(),
                resource_id,
                &detail,
            )
        })
        .await
    {
        return store_failure(request_id, Some(operation), &store_error);
    }
    failure_detail(status, request_id, detail)
}

async fn finish_exec_retired_race(
    app: &App,
    scope: &Scope,
    request_id: &str,
    operation: &str,
    exec_id: &str,
) -> Response {
    let detail = ErrorDetail {
        class: ErrorClass::Conflict,
        code: "exec.retired".to_owned(),
        message: "Exec was retired while its terminal observation was being committed.".to_owned(),
        retriable: false,
        address: Some("exec".to_owned()),
        operation: Some(operation.to_owned()),
    };
    if let Err(error) = app
        .store_io(|| {
            app.store.complete_error(
                scope,
                operation,
                &app.authority.now().to_rfc3339(),
                StatusCode::CONFLICT.as_u16(),
                Some(exec_id),
                &detail,
            )
        })
        .await
    {
        return store_failure(request_id, Some(operation), &error);
    }
    failure_detail(StatusCode::CONFLICT, request_id, detail)
}

pub(super) async fn finish_dispatch_absence(
    app: &App,
    scope: &Scope,
    request_id: &str,
    operation: &str,
    resource_kind: &str,
    resource_id: &str,
    error: &DriverError,
) -> Response {
    // **Per code, from one place.** This used to be `detail.retriable = false;` — every driver
    // refusal, unconditionally — which contradicted `contracts/substrate-wire/0.10.0/refusals.json`
    // and `vectors/http/pty-session-exhausted.json`, both of which publish `retriable: true` for
    // `session.pty-exhausted` on design 13's reason: "the host's pty count is a global resource
    // other tenants can fill and free". Deriving it from `DriverErrorClass` instead is the other
    // wrong answer: `exhausted` is retriable at the port and `workspace.write-limit` is `exhausted`
    // and never retriable, which is why frozen `0.1.0`-`0.4.0` vectors pin `false` for five
    // released codes. `session_refusal_is_retriable` is the per-code table; everything not in it
    // keeps the `false` those vectors pin. The same `detail` goes to the body and to the durable
    // ledger below, so this is one value in one place.
    let (status, mut detail) = driver_detail(Some(operation), error);
    detail.retriable = substrate_wire::session_refusal_is_retriable(&detail.code);
    if let Err(store_error) = app
        .store_io(|| {
            app.store.complete_dispatch_absence(
                scope,
                operation,
                &app.authority.now().to_rfc3339(),
                status.as_u16(),
                resource_kind,
                resource_id,
                &detail,
            )
        })
        .await
    {
        return store_failure(request_id, Some(operation), &store_error);
    }
    failure_detail(status, request_id, detail)
}

#[allow(clippy::too_many_arguments)]
pub(super) async fn finish_pipe_session_dispatch_absence(
    app: &App,
    scope: &Scope,
    request_id: &str,
    operation: &str,
    session_id: &str,
    exec_id: &str,
    error: &DriverError,
) -> Response {
    // **Per code, from one place.** This used to be `detail.retriable = false;` — every driver
    // refusal, unconditionally — which contradicted `contracts/substrate-wire/0.10.0/refusals.json`
    // and `vectors/http/pty-session-exhausted.json`, both of which publish `retriable: true` for
    // `session.pty-exhausted` on design 13's reason: "the host's pty count is a global resource
    // other tenants can fill and free". Deriving it from `DriverErrorClass` instead is the other
    // wrong answer: `exhausted` is retriable at the port and `workspace.write-limit` is `exhausted`
    // and never retriable, which is why frozen `0.1.0`-`0.4.0` vectors pin `false` for five
    // released codes. `session_refusal_is_retriable` is the per-code table; everything not in it
    // keeps the `false` those vectors pin. The same `detail` goes to the body and to the durable
    // ledger below, so this is one value in one place.
    let (status, mut detail) = driver_detail(Some(operation), error);
    detail.retriable = substrate_wire::session_refusal_is_retriable(&detail.code);
    if let Err(store_error) = app
        .store_io(|| {
            app.store.complete_pipe_session_dispatch_absence(
                scope,
                operation,
                &app.authority.now().to_rfc3339(),
                status.as_u16(),
                session_id,
                exec_id,
                &detail,
            )
        })
        .await
    {
        return store_failure(request_id, Some(operation), &store_error);
    }
    failure_detail(status, request_id, detail)
}

#[allow(clippy::too_many_arguments)]
pub(super) async fn finish_pipe_session_dispatch_unknown(
    app: &App,
    scope: &Scope,
    request_id: &str,
    operation: &str,
    session_id: &str,
    exec_id: &str,
    error: &DriverError,
) -> Response {
    if let Err(store_error) = app
        .store_io(|| {
            app.store.mark_pipe_session_dispatch_unknown(
                scope,
                operation,
                app.authority.now(),
                session_id,
                exec_id,
            )
        })
        .await
    {
        return store_failure(request_id, Some(operation), &store_error);
    }
    tracing::warn!(
        resource = session_id,
        code = error.code,
        "pipe session outcome remains unknown"
    );
    failure(
        StatusCode::INTERNAL_SERVER_ERROR,
        request_id,
        Some(operation),
        ErrorClass::Failed,
        "operation.outcome-unknown",
        "The session was accepted, but driver containment or the resulting state is unproven.",
        Some("session"),
        true,
    )
}

pub(super) async fn finish_dispatch_unknown(
    app: &App,
    scope: &Scope,
    request_id: &str,
    operation: &str,
    resource_kind: &str,
    resource_id: &str,
    error: &DriverError,
) -> Response {
    if let Err(store_error) = app
        .store_io(|| {
            app.store.mark_dispatch_unknown(
                scope,
                operation,
                &app.authority.now().to_rfc3339(),
                resource_kind,
                resource_id,
            )
        })
        .await
    {
        return store_failure(request_id, Some(operation), &store_error);
    }
    tracing::warn!(
        resource = resource_id,
        code = error.code,
        "driver dispatch outcome remains unknown"
    );
    failure(
        StatusCode::INTERNAL_SERVER_ERROR,
        request_id,
        Some(operation),
        ErrorClass::Failed,
        "operation.outcome-unknown",
        "The operation was accepted, but driver containment or the resulting state is unproven.",
        Some(resource_kind),
        true,
    )
}

pub(super) fn replay(request_id: &str, operation: &str, answer: StoredAnswer) -> Response {
    let status = StatusCode::from_u16(answer.status).unwrap_or(StatusCode::INTERNAL_SERVER_ERROR);
    match answer.outcome {
        OperationOutcome::Success { result } => {
            success(status, Success::mutation(request_id, operation, result))
        }
        OperationOutcome::Error { mut error } => {
            error.operation = Some(operation.to_owned());
            failure_detail(status, request_id, error)
        }
    }
}

pub(super) fn driver_failure(
    request_id: &str,
    operation: Option<&str>,
    error: &DriverError,
) -> Response {
    let (status, detail) = driver_detail(operation, error);
    failure_detail(status, request_id, detail)
}

/// The status and the durable detail of a driver error that ends `operation`, its `retriable`
/// read from the per-code table: what [`finish_driver_error`] records, for a caller that records
/// it without an `App` (a lease expiry's stop, run off the round).
pub(super) fn driver_error_detail(
    operation: &str,
    error: &DriverError,
) -> (StatusCode, ErrorDetail) {
    let (status, mut detail) = driver_detail(Some(operation), error);
    detail.retriable = substrate_wire::session_refusal_is_retriable(&detail.code);
    (status, detail)
}

pub(super) fn driver_detail(
    operation: Option<&str>,
    error: &DriverError,
) -> (StatusCode, ErrorDetail) {
    let (status, class) = match error.class {
        DriverErrorClass::Refused => (StatusCode::UNPROCESSABLE_ENTITY, ErrorClass::Refused),
        DriverErrorClass::NotFound => (StatusCode::NOT_FOUND, ErrorClass::Refused),
        DriverErrorClass::Conflict => (StatusCode::CONFLICT, ErrorClass::Conflict),
        DriverErrorClass::Unserved => (StatusCode::NOT_IMPLEMENTED, ErrorClass::Unserved),
        DriverErrorClass::Exhausted => (StatusCode::TOO_MANY_REQUESTS, ErrorClass::Exhausted),
        DriverErrorClass::Failed => (StatusCode::INTERNAL_SERVER_ERROR, ErrorClass::Failed),
    };
    (
        status,
        ErrorDetail {
            class,
            code: error.code.to_owned(),
            message: error.message.clone(),
            retriable: error.retriable,
            address: error.address.clone(),
            operation: operation.map(ToOwned::to_owned),
        },
    )
}

pub(super) fn new_lease(
    app: &App,
    identity: &Identity,
    ttl_ms: u64,
    request_id: &str,
    operation: &str,
) -> Result<NewLease, Response> {
    app.lease_clock()
        .map(|clock| NewLease {
            ttl_ms,
            clock,
            authorizing_operation: operation.to_owned(),
            actor: identity.actor.clone(),
            principal: identity.principal.clone(),
        })
        .map_err(|_| {
            failure(
                StatusCode::NOT_IMPLEMENTED,
                request_id,
                Some(operation),
                ErrorClass::Unserved,
                "lease.clock-unavailable",
                "A durable Linux boot-relative lease clock is unavailable.",
                Some("lease.clock"),
                false,
            )
        })
}

pub(super) async fn finish_lease_store_error(
    app: &App,
    scope: &Scope,
    request_id: &str,
    operation: &str,
    error: &StoreError,
) -> Response {
    let (status, detail) = match error {
        StoreError::LeaseAbsent => (
            StatusCode::UNPROCESSABLE_ENTITY,
            ErrorDetail {
                class: ErrorClass::Refused,
                code: "lease.absent".to_owned(),
                message: "The resource has no explicit lease to renew.".to_owned(),
                retriable: false,
                address: Some("lease".to_owned()),
                operation: Some(operation.to_owned()),
            },
        ),
        StoreError::LeaseExpired => (
            StatusCode::CONFLICT,
            ErrorDetail {
                class: ErrorClass::Conflict,
                code: "lease.expired".to_owned(),
                message: "An expired lease cannot be renewed.".to_owned(),
                retriable: false,
                address: Some("lease".to_owned()),
                operation: Some(operation.to_owned()),
            },
        ),
        StoreError::WorkspaceFrozen => (
            StatusCode::CONFLICT,
            ErrorDetail {
                class: ErrorClass::Conflict,
                code: "workspace.not-ready".to_owned(),
                message: "Workspace is not ready for lease renewal.".to_owned(),
                retriable: false,
                address: Some("workspace".to_owned()),
                operation: Some(operation.to_owned()),
            },
        ),
        // A renewal reads its clock again inside its transaction; one that read it in `new_lease`
        // and not there is the refusal `new_lease` would have made, recorded on the operation.
        StoreError::LeaseClockUnavailable => (
            StatusCode::NOT_IMPLEMENTED,
            ErrorDetail {
                class: ErrorClass::Unserved,
                code: "lease.clock-unavailable".to_owned(),
                message: "A durable Linux boot-relative lease clock is unavailable.".to_owned(),
                retriable: false,
                address: Some("lease.clock".to_owned()),
                operation: Some(operation.to_owned()),
            },
        ),
        _ => return store_failure(request_id, Some(operation), error),
    };
    if let Err(store_error) = app
        .store_io(|| {
            app.store.complete_error(
                scope,
                operation,
                &app.authority.now().to_rfc3339(),
                status.as_u16(),
                None,
                &detail,
            )
        })
        .await
    {
        return store_failure(request_id, Some(operation), &store_error);
    }
    failure_detail(status, request_id, detail)
}

pub(super) fn linux_lease_clock() -> Result<LeaseClock, String> {
    let boot_id = std::fs::read_to_string("/proc/sys/kernel/random/boot_id")
        .map_err(|error| format!("read boot id: {error}"))?;
    let boot_id = boot_id.trim();
    if boot_id.is_empty()
        || !boot_id
            .bytes()
            .all(|byte| byte.is_ascii_hexdigit() || byte == b'-')
    {
        return Err("invalid Linux boot identity".to_owned());
    }
    let uptime = std::fs::read_to_string("/proc/uptime")
        .map_err(|error| format!("read boot-relative clock: {error}"))?;
    let seconds = uptime
        .split_whitespace()
        .next()
        .ok_or_else(|| "missing boot-relative clock".to_owned())?;
    let (whole, fraction) = seconds.split_once('.').unwrap_or((seconds, ""));
    let whole = whole
        .parse::<u64>()
        .map_err(|_| "invalid boot-relative seconds".to_owned())?;
    let mut milliseconds = 0_u64;
    for (index, byte) in fraction.bytes().take(3).enumerate() {
        if !byte.is_ascii_digit() {
            return Err("invalid boot-relative fraction".to_owned());
        }
        let place = match index {
            0 => 100,
            1 => 10,
            _ => 1,
        };
        milliseconds += u64::from(byte - b'0') * place;
    }
    Ok(LeaseClock {
        wall: Utc::now(),
        boot_id: boot_id.to_owned(),
        boottime_ms: whole
            .checked_mul(1_000)
            .and_then(|value| value.checked_add(milliseconds))
            .ok_or_else(|| "boot-relative clock overflow".to_owned())?,
    })
}

/// The workspace label bounds `workspace.create` and `workspace.adopt` share.
pub(super) fn labels_within_bounds(labels: &substrate_wire::Labels) -> bool {
    labels.len() <= 64
        && labels.iter().all(|(key, value)| {
            !key.is_empty()
                && key.len() <= 128
                && value.len() <= 256
                && key
                    .bytes()
                    .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'.' | b'-'))
        })
}
