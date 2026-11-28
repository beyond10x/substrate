//! The image routes (ADR 0055 decisions 1, 2, 3 and 6): a subject's records of sha256-named root
//! filesystem archives, received in chunks inside the ordinary `{op, input}` envelope.
//!
//! The routes are under the `exec` scope of a hosted listener: an image is an input only to an
//! exec or session start, which that scope already admits, and a scope of its own would add a
//! word to the identity provider's scope vocabulary for no separate authority.
//!
//! Every mutation is keyed and durable before the driver is reached (ADR 0005): the ledger row is
//! accepted first, and the record moves with the operation's terminal outcome in one transaction.
//! The ledger row of an image operation names no resource: a digest is 71 bytes, over the
//! `MAX_RESOURCE_ID_CHARS` the ledger's terminal headroom counts a resource at. The events
//! `image.created` and `image.deleted` name the digest.
//!
//! The daemon owns the records, their order and the subjects; the driver owns the bytes and the
//! trees, reached through the `Driver` port (invariant 4). A record names the opaque key of the
//! driver's upload while it is `receiving`. Image mutations of one digest are serialized by a lock
//! stripe of the deployment, because the tree is the deployment's and shared by digest.

use std::collections::hash_map::DefaultHasher;
use std::hash::{Hash as _, Hasher as _};
use std::sync::Arc;

use axum::Extension;
use axum::body::Body;
use axum::extract::{Path, RawQuery, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::Response;
use base64::Engine as _;
use substrate_store::{ImageRecord, Scope};
use substrate_wire::{
    EmptyInput, Image, ImageAbsence, ImageChunkInput, ImageCreateInput, ImageList, ImageState,
    Success,
};
use tokio::sync::{Mutex, OwnedMutexGuard};
use ulid::Ulid;

use super::operations::{
    BoundMutation, begin, decode_mutation, driver_detail, finish_driver_error, image_failure,
    refuse_before_dispatch_response,
};
use super::responses::{
    completed, failure_detail, query_is_empty, request_id, schema_invalid, store_failure, success,
};
use super::{App, Identity};

/// The lock stripes image mutations of one digest share.
const IMAGE_LOCK_STRIPES: usize = 64;

/// The stale `receiving` records one maintenance round removes.
const STALE_IMAGE_BATCH: usize = 16;

/// The locks of the image routes: one stripe per digest, and one admission lock a create takes
/// beside it, so two creates of different digests cannot both pass the store's bounds.
pub(crate) struct ImageLocks {
    stripes: Vec<Arc<Mutex<()>>>,
    admission: Mutex<()>,
}

impl Default for ImageLocks {
    fn default() -> Self {
        Self {
            stripes: (0..IMAGE_LOCK_STRIPES)
                .map(|_| Arc::new(Mutex::new(())))
                .collect(),
            admission: Mutex::new(()),
        }
    }
}

impl ImageLocks {
    fn stripe(&self, digest: &str) -> Arc<Mutex<()>> {
        let mut hasher = DefaultHasher::new();
        digest.hash(&mut hasher);
        let index = usize::try_from(hasher.finish()).unwrap_or(usize::MAX) % self.stripes.len();
        Arc::clone(&self.stripes[index])
    }

    async fn lock(&self, digest: &str) -> OwnedMutexGuard<()> {
        self.stripe(digest).lock_owned().await
    }

    fn try_lock(&self, digest: &str) -> Option<OwnedMutexGuard<()>> {
        self.stripe(digest).try_lock_owned().ok()
    }
}

/// The `image.archive` fact of the snapshot this request reads, if the driver proved the store.
fn archive_fact(app: &App) -> Option<substrate_wire::ImageArchiveFacts> {
    app.driver.machine().facts.image_archive
}

/// Records `response` as the refusal of `mutation` before any dispatch.
async fn refuse<T>(
    app: &App,
    identity: &Identity,
    request_id: &str,
    operation_kind: &str,
    address: &str,
    mutation: &BoundMutation<T>,
    response: Response,
) -> Response {
    refuse_before_dispatch_response(
        app,
        identity,
        request_id,
        operation_kind,
        "POST",
        address,
        mutation,
        response,
    )
    .await
}

/// Completes `operation` with the driver's `error` and removes the subject's record of `digest`
/// in the same transaction: the driver's upload ended with the error, so nothing of it stays.
async fn finish_removing(
    app: &App,
    scope: &Scope,
    request_id: &str,
    operation: &str,
    digest: &str,
    error: &substrate_host::DriverError,
) -> Response {
    let (status, detail) = driver_detail(Some(operation), error);
    if let Err(store_error) = app
        .store_io(|| {
            app.store.complete_image_error_removing(
                scope,
                operation,
                &app.authority.now().to_rfc3339(),
                status.as_u16(),
                digest,
                &detail,
            )
        })
        .await
    {
        return store_failure(request_id, Some(operation), &store_error);
    }
    failure_detail(status, request_id, detail)
}

/// Completes `operation` with `record` as its success at `status`, writing nothing else.
async fn finish_record(
    app: &App,
    scope: &Scope,
    request_id: &str,
    operation: &str,
    status: StatusCode,
    image: Image,
) -> Response {
    if let Err(error) = app
        .store_io(|| {
            app.store.complete_image_record(
                scope,
                operation,
                &app.authority.now().to_rfc3339(),
                status.as_u16(),
                &image,
            )
        })
        .await
    {
        return store_failure(request_id, Some(operation), &error);
    }
    completed(&app.store, status, request_id, operation, image)
}

/// `POST /v1/images`, `images.create`: a `receiving` record, durable before any byte is received.
#[allow(clippy::too_many_lines)] // Admission, the bounds and dispatch stay auditable together.
pub(super) async fn image_create(
    State(app): State<Arc<App>>,
    Extension(identity): Extension<Identity>,
    headers: HeaderMap,
    RawQuery(raw_query): RawQuery,
    body: Body,
) -> Response {
    const KIND: &str = "images.create";
    const ADDRESS: &str = "/v1/images";
    let request_id = request_id(&app, &headers);
    let mutation = match decode_mutation::<ImageCreateInput>(
        &app,
        &identity,
        KIND,
        "POST",
        ADDRESS,
        raw_query.as_deref(),
        body,
        &request_id,
    )
    .await
    {
        Ok(value) => value,
        Err(response) => return response,
    };
    let op = mutation.op.clone();
    let digest = mutation.input.digest.clone();
    let size_bytes = mutation.input.size_bytes;
    let refusal = if !substrate_wire::valid_image_digest(&digest) {
        Some(image_failure(
            &request_id,
            Some(&op),
            substrate_wire::IMAGE_DIGEST_INVALID,
            None,
            "digest",
        ))
    } else if size_bytes == 0 {
        Some(schema_invalid(&request_id, Some(&op), "size_bytes"))
    } else {
        match archive_fact(&app) {
            None => Some(image_failure(
                &request_id,
                Some(&op),
                substrate_wire::IMAGE_ARCHIVE_UNSERVED,
                None,
                "digest",
            )),
            Some(fact) if size_bytes > fact.max_archive_bytes => Some(image_failure(
                &request_id,
                Some(&op),
                substrate_wire::IMAGE_ARCHIVE_LIMIT,
                Some("The archive's declared size exceeds the store's archive bound."),
                "size_bytes",
            )),
            Some(_) => None,
        }
    };
    if let Some(response) = refusal {
        return refuse(
            &app,
            &identity,
            &request_id,
            KIND,
            ADDRESS,
            &mutation,
            response,
        )
        .await;
    }
    let scope = app.scope(&identity);
    let _digest_guard = app.image_locks.lock(&digest).await;
    let _admission = app.image_locks.admission.lock().await;
    let existing = match app.store_io(|| app.store.image(&scope, &digest)).await {
        Ok(value) => value,
        Err(error) => return store_failure(&request_id, Some(&op), &error),
    };
    if let Some(existing) = existing {
        // A record of this digest answers a second create as it is; another size is the
        // declared size the first create made, contradicted.
        if existing.image.size_bytes != size_bytes {
            let response = image_failure(
                &request_id,
                Some(&op),
                substrate_wire::IMAGE_SIZE_MISMATCH,
                None,
                "size_bytes",
            );
            return refuse(
                &app,
                &identity,
                &request_id,
                KIND,
                ADDRESS,
                &mutation,
                response,
            )
            .await;
        }
        if let Some(response) = begin(
            &app,
            &identity,
            &request_id,
            KIND,
            "POST",
            ADDRESS,
            &mutation,
            None,
            None,
        )
        .await
        {
            return response;
        }
        return finish_record(
            &app,
            &scope,
            &request_id,
            &op,
            StatusCode::CREATED,
            existing.image,
        )
        .await;
    }
    let counts = match app
        .store_io(|| app.store.image_counts(&scope, &digest))
        .await
    {
        Ok(value) => value,
        Err(error) => return store_failure(&request_id, Some(&op), &error),
    };
    let bound = if counts.receiving >= substrate_wire::MAX_RECEIVING_IMAGES_PER_SUBJECT {
        Some((substrate_wire::IMAGE_LIMIT, "digest"))
    } else if counts.other_digests >= substrate_wire::MAX_IMAGES {
        Some((substrate_wire::IMAGE_STORE_FULL, "digest"))
    } else {
        None
    };
    if let Some((code, address)) = bound {
        let response = image_failure(&request_id, Some(&op), code, None, address);
        return refuse(
            &app,
            &identity,
            &request_id,
            KIND,
            ADDRESS,
            &mutation,
            response,
        )
        .await;
    }
    if let Some(response) = begin(
        &app,
        &identity,
        &request_id,
        KIND,
        "POST",
        ADDRESS,
        &mutation,
        None,
        None,
    )
    .await
    {
        return response;
    }
    let upload = format!("upl_{}", Ulid::generate());
    if let Err(error) = app.driver.image_upload_begin(&upload).await {
        return finish_driver_error(&app, &scope, &request_id, &op, None, &error).await;
    }
    let record = ImageRecord {
        image: Image {
            digest: digest.clone(),
            state: ImageState::Receiving,
            size_bytes,
            received_bytes: 0,
            entries: None,
            unpacked_bytes: None,
            created_at: app.authority.now(),
        },
        upload: Some(upload.clone()),
    };
    if let Err(error) = app
        .store_io(|| {
            app.store
                .complete_image_create(&scope, &op, &app.authority.now().to_rfc3339(), &record)
        })
        .await
    {
        app.driver.image_upload_abort(&upload);
        return store_failure(&request_id, Some(&op), &error);
    }
    completed(
        &app.store,
        StatusCode::CREATED,
        &request_id,
        &op,
        record.image,
    )
}

/// `POST /v1/images/{digest}/chunks`, `images.chunk`: appends `content` at `offset`, which must be
/// the bytes the record received.
#[allow(clippy::too_many_lines)] // Admission and dispatch stay auditable together.
pub(super) async fn image_chunk(
    State(app): State<Arc<App>>,
    Extension(identity): Extension<Identity>,
    headers: HeaderMap,
    Path(digest): Path<String>,
    RawQuery(raw_query): RawQuery,
    body: Body,
) -> Response {
    const KIND: &str = "images.chunk";
    let request_id = request_id(&app, &headers);
    let address = format!("/v1/images/{digest}/chunks");
    let mutation = match decode_mutation::<ImageChunkInput>(
        &app,
        &identity,
        KIND,
        "POST",
        &address,
        raw_query.as_deref(),
        body,
        &request_id,
    )
    .await
    {
        Ok(value) => value,
        Err(response) => return response,
    };
    let op = mutation.op.clone();
    let offset = mutation.input.offset;
    let content = base64::engine::general_purpose::STANDARD.decode(&mutation.input.content);
    let refusal = if substrate_wire::valid_image_digest(&digest) {
        match content.as_ref() {
            Err(_) => Some(schema_invalid(&request_id, Some(&op), "content")),
            Ok(bytes)
                if bytes.is_empty()
                    || u64::try_from(bytes.len())
                        .map_or(true, |len| len > substrate_wire::MAX_IMAGE_CHUNK_BYTES) =>
            {
                Some(schema_invalid(&request_id, Some(&op), "content"))
            }
            Ok(_) if archive_fact(&app).is_none() => Some(image_failure(
                &request_id,
                Some(&op),
                substrate_wire::IMAGE_ARCHIVE_UNSERVED,
                None,
                "digest",
            )),
            Ok(_) => None,
        }
    } else {
        Some(image_failure(
            &request_id,
            Some(&op),
            substrate_wire::IMAGE_DIGEST_INVALID,
            None,
            "digest",
        ))
    };
    if let Some(response) = refusal {
        return refuse(
            &app,
            &identity,
            &request_id,
            KIND,
            &address,
            &mutation,
            response,
        )
        .await;
    }
    let bytes = content.unwrap_or_default();
    let length = u64::try_from(bytes.len()).unwrap_or(u64::MAX);
    let scope = app.scope(&identity);
    let _digest_guard = app.image_locks.lock(&digest).await;
    let existing = match app.store_io(|| app.store.image(&scope, &digest)).await {
        Ok(value) => value,
        Err(error) => return store_failure(&request_id, Some(&op), &error),
    };
    let refusal = match existing.as_ref() {
        None => Some((substrate_wire::IMAGE_NOT_FOUND, "digest")),
        Some(record)
            if record.image.state != ImageState::Receiving
                || record.upload.is_none()
                || record.image.received_bytes != offset =>
        {
            Some((substrate_wire::IMAGE_CHUNK_OUT_OF_ORDER, "offset"))
        }
        Some(record) if record.image.size_bytes - record.image.received_bytes < length => {
            Some((substrate_wire::IMAGE_SIZE_MISMATCH, "content"))
        }
        Some(_) => None,
    };
    if let Some((code, at)) = refusal {
        let response = image_failure(&request_id, Some(&op), code, None, at);
        return refuse(
            &app,
            &identity,
            &request_id,
            KIND,
            &address,
            &mutation,
            response,
        )
        .await;
    }
    let upload = existing
        .and_then(|record| record.upload)
        .unwrap_or_default();
    if let Some(response) = begin(
        &app,
        &identity,
        &request_id,
        KIND,
        "POST",
        &address,
        &mutation,
        None,
        None,
    )
    .await
    {
        return response;
    }
    match app
        .driver
        .image_upload_append(&upload, offset, &bytes)
        .await
    {
        Ok(received) => {
            if let Err(error) = app
                .store_io(|| {
                    app.store.complete_image_chunk(
                        &scope,
                        &op,
                        &app.authority.now().to_rfc3339(),
                        &digest,
                        received,
                    )
                })
                .await
            {
                return store_failure(&request_id, Some(&op), &error);
            }
            completed(
                &app.store,
                StatusCode::OK,
                &request_id,
                &op,
                substrate_wire::ImageChunkResult {
                    received_bytes: received,
                },
            )
        }
        // The driver and the record disagree on the offset: the upload is kept as it is.
        Err(error) if error.class == substrate_host::DriverErrorClass::Conflict => {
            finish_driver_error(&app, &scope, &request_id, &op, None, &error).await
        }
        // Any other failed append ended the upload, so the record goes with it.
        Err(error) => finish_removing(&app, &scope, &request_id, &op, &digest, &error).await,
    }
}

/// `POST /v1/images/{digest}/complete`, `images.complete`: compares size and digest before
/// anything is parsed, unpacks, and answers the record `available`.
#[allow(clippy::too_many_lines)] // Admission and dispatch stay auditable together.
pub(super) async fn image_complete(
    State(app): State<Arc<App>>,
    Extension(identity): Extension<Identity>,
    headers: HeaderMap,
    Path(digest): Path<String>,
    RawQuery(raw_query): RawQuery,
    body: Body,
) -> Response {
    const KIND: &str = "images.complete";
    let request_id = request_id(&app, &headers);
    let address = format!("/v1/images/{digest}/complete");
    let mutation = match decode_mutation::<EmptyInput>(
        &app,
        &identity,
        KIND,
        "POST",
        &address,
        raw_query.as_deref(),
        body,
        &request_id,
    )
    .await
    {
        Ok(value) => value,
        Err(response) => return response,
    };
    let op = mutation.op.clone();
    let refusal = if !substrate_wire::valid_image_digest(&digest) {
        Some((substrate_wire::IMAGE_DIGEST_INVALID, "digest"))
    } else if archive_fact(&app).is_none() {
        Some((substrate_wire::IMAGE_ARCHIVE_UNSERVED, "digest"))
    } else {
        None
    };
    if let Some((code, at)) = refusal {
        let response = image_failure(&request_id, Some(&op), code, None, at);
        return refuse(
            &app,
            &identity,
            &request_id,
            KIND,
            &address,
            &mutation,
            response,
        )
        .await;
    }
    let scope = app.scope(&identity);
    let _digest_guard = app.image_locks.lock(&digest).await;
    let existing = match app.store_io(|| app.store.image(&scope, &digest)).await {
        Ok(value) => value,
        Err(error) => return store_failure(&request_id, Some(&op), &error),
    };
    let Some(existing) = existing else {
        let response = image_failure(
            &request_id,
            Some(&op),
            substrate_wire::IMAGE_NOT_FOUND,
            None,
            "digest",
        );
        return refuse(
            &app,
            &identity,
            &request_id,
            KIND,
            &address,
            &mutation,
            response,
        )
        .await;
    };
    if existing.image.state == ImageState::Receiving
        && existing.image.received_bytes != existing.image.size_bytes
    {
        // Short of the declared size: refused before the upload is touched, so the client can
        // send the chunks still missing.
        let response = image_failure(
            &request_id,
            Some(&op),
            substrate_wire::IMAGE_SIZE_MISMATCH,
            None,
            "size_bytes",
        );
        return refuse(
            &app,
            &identity,
            &request_id,
            KIND,
            &address,
            &mutation,
            response,
        )
        .await;
    }
    if let Some(response) = begin(
        &app,
        &identity,
        &request_id,
        KIND,
        "POST",
        &address,
        &mutation,
        None,
        None,
    )
    .await
    {
        return response;
    }
    let (ImageState::Receiving, Some(upload)) = (existing.image.state, existing.upload.as_deref())
    else {
        // Already available: the record is the answer.
        return finish_record(
            &app,
            &scope,
            &request_id,
            &op,
            StatusCode::OK,
            existing.image,
        )
        .await;
    };
    let unpacked = match app
        .driver
        .image_upload_complete(upload, &digest, existing.image.size_bytes)
        .await
    {
        Ok(value) => value,
        Err(error) => {
            return finish_removing(&app, &scope, &request_id, &op, &digest, &error).await;
        }
    };
    // A tree another record already published was not unpacked again; it states what the first
    // unpack created.
    let (entries, unpacked_bytes) = match (unpacked.entries, unpacked.unpacked_bytes) {
        (Some(entries), Some(bytes)) => (Some(entries), Some(bytes)),
        _ => match app
            .store_io(|| app.store.image_unpacked_elsewhere(&scope, &digest))
            .await
        {
            Ok(Some((entries, bytes))) => (Some(entries), Some(bytes)),
            Ok(None) => (None, None),
            Err(error) => return store_failure(&request_id, Some(&op), &error),
        },
    };
    let image = Image {
        digest: unpacked.digest,
        state: ImageState::Available,
        size_bytes: existing.image.size_bytes,
        received_bytes: existing.image.size_bytes,
        entries,
        unpacked_bytes,
        created_at: existing.image.created_at,
    };
    if let Err(error) = app
        .store_io(|| {
            app.store.complete_image_available(
                &scope,
                &op,
                &app.authority.now().to_rfc3339(),
                &image,
            )
        })
        .await
    {
        return store_failure(&request_id, Some(&op), &error);
    }
    completed(&app.store, StatusCode::OK, &request_id, &op, image)
}

/// `DELETE /v1/images/{digest}`, `images.delete`: the subject's record goes, and the tree with
/// the last record of its digest, unless a live run holds it (`image.in-use`, 409).
#[allow(clippy::too_many_lines)] // The refusals of a delete, then the two places the tree can be held.
pub(super) async fn image_delete(
    State(app): State<Arc<App>>,
    Extension(identity): Extension<Identity>,
    headers: HeaderMap,
    Path(digest): Path<String>,
    RawQuery(raw_query): RawQuery,
    body: Body,
) -> Response {
    const KIND: &str = "images.delete";
    let request_id = request_id(&app, &headers);
    let address = format!("/v1/images/{digest}");
    let mutation = match decode_mutation::<EmptyInput>(
        &app,
        &identity,
        KIND,
        "DELETE",
        &address,
        raw_query.as_deref(),
        body,
        &request_id,
    )
    .await
    {
        Ok(value) => value,
        Err(response) => return response,
    };
    let op = mutation.op.clone();
    if !substrate_wire::valid_image_digest(&digest) {
        let response = image_failure(
            &request_id,
            Some(&op),
            substrate_wire::IMAGE_DIGEST_INVALID,
            None,
            "digest",
        );
        return refuse(
            &app,
            &identity,
            &request_id,
            KIND,
            &address,
            &mutation,
            response,
        )
        .await;
    }
    let scope = app.scope(&identity);
    let _digest_guard = app.image_locks.lock(&digest).await;
    let existing = match app.store_io(|| app.store.image(&scope, &digest)).await {
        Ok(value) => value,
        Err(error) => return store_failure(&request_id, Some(&op), &error),
    };
    let Some(existing) = existing else {
        let response = image_failure(
            &request_id,
            Some(&op),
            substrate_wire::IMAGE_NOT_FOUND,
            None,
            "digest",
        );
        return refuse(
            &app,
            &identity,
            &request_id,
            KIND,
            &address,
            &mutation,
            response,
        )
        .await;
    };
    if let Some(response) = begin(
        &app,
        &identity,
        &request_id,
        KIND,
        "DELETE",
        &address,
        &mutation,
        None,
        None,
    )
    .await
    {
        return response;
    }
    match (existing.image.state, existing.upload.as_deref()) {
        (ImageState::Receiving, upload) => {
            if let Some(upload) = upload {
                app.driver.image_upload_abort(upload);
            }
        }
        (ImageState::Available, _) => {
            let shared = match app
                .store_io(|| app.store.image_recorded_elsewhere(&scope, &digest))
                .await
            {
                Ok(value) => value,
                Err(error) => return store_failure(&request_id, Some(&op), &error),
            };
            if !shared && let Err(error) = app.driver.image_delete(&digest).await {
                return finish_driver_error(&app, &scope, &request_id, &op, None, &error).await;
            }
        }
    }
    let absence = ImageAbsence {
        digest: digest.clone(),
        absent: true,
        observed_at: app.authority.now(),
    };
    if let Err(error) = app
        .store_io(|| {
            app.store.complete_image_delete(
                &scope,
                &op,
                &app.authority.now().to_rfc3339(),
                &absence,
            )
        })
        .await
    {
        return store_failure(&request_id, Some(&op), &error);
    }
    completed(&app.store, StatusCode::OK, &request_id, &op, absence)
}

/// `GET /v1/images/{digest}`: the subject's record of `digest`.
pub(super) async fn image_get(
    State(app): State<Arc<App>>,
    Extension(identity): Extension<Identity>,
    headers: HeaderMap,
    Path(digest): Path<String>,
    RawQuery(raw_query): RawQuery,
) -> Response {
    let request_id = request_id(&app, &headers);
    if !query_is_empty(raw_query.as_deref()) {
        return schema_invalid(&request_id, None, "query");
    }
    if !substrate_wire::valid_image_digest(&digest) {
        return image_failure(
            &request_id,
            None,
            substrate_wire::IMAGE_DIGEST_INVALID,
            None,
            "digest",
        );
    }
    let scope = app.scope(&identity);
    match app.store_io(|| app.store.image(&scope, &digest)).await {
        Ok(Some(record)) => success(StatusCode::OK, Success::observed(request_id, record.image)),
        Ok(None) => image_failure(
            &request_id,
            None,
            substrate_wire::IMAGE_NOT_FOUND,
            None,
            "digest",
        ),
        Err(error) => store_failure(&request_id, None, &error),
    }
}

/// `GET /v1/images`: every record of the subject, in digest order.
pub(super) async fn image_list(
    State(app): State<Arc<App>>,
    Extension(identity): Extension<Identity>,
    headers: HeaderMap,
    RawQuery(raw_query): RawQuery,
) -> Response {
    let request_id = request_id(&app, &headers);
    if !query_is_empty(raw_query.as_deref()) {
        return schema_invalid(&request_id, None, "query");
    }
    let scope = app.scope(&identity);
    match app.store_io(|| app.store.images(&scope)).await {
        Ok(items) => success(
            StatusCode::OK,
            Success::observed(request_id, ImageList { items }),
        ),
        Err(error) => store_failure(&request_id, None, &error),
    }
}

/// The subject's `available` record of the image a start names, or the recorded refusal's
/// response: a record of another subject, a `receiving` one and none are one `image.not-found`
/// (ADR 0055 decision 1).
pub(super) async fn admit_start_image(
    app: &App,
    scope: &Scope,
    request_id: &str,
    operation: &str,
    image: Option<&substrate_wire::ImageRef>,
) -> Result<(), Response> {
    let Some(image) = image else {
        return Ok(());
    };
    match app.store_io(|| app.store.image(scope, &image.digest)).await {
        Ok(Some(record)) if record.image.state == ImageState::Available => Ok(()),
        Ok(_) => Err(image_failure(
            request_id,
            Some(operation),
            substrate_wire::IMAGE_NOT_FOUND,
            None,
            "image",
        )),
        Err(error) => Err(store_failure(request_id, Some(operation), &error)),
    }
}

impl App {
    /// Removes the `receiving` records whose upload is gone: each one an earlier daemon run left,
    /// since an upload lives only in the process that began it, and each one older than
    /// `IMAGE_RECEIVE_TTL_MS` (ADR 0055 decision 6). A digest a request holds is left to a later
    /// round.
    pub(super) async fn sweep_stale_images(&self) {
        let now = self.authority.now();
        let ttl = chrono::Duration::milliseconds(
            i64::try_from(substrate_wire::IMAGE_RECEIVE_TTL_MS).unwrap_or(i64::MAX),
        );
        let expired_before = now.checked_sub_signed(ttl).unwrap_or(now);
        for created_before in [self.restart_cutoff, expired_before] {
            let stale = self
                .store_io(|| {
                    self.store.stale_receiving_images(
                        &self.deployment,
                        created_before,
                        STALE_IMAGE_BATCH,
                    )
                })
                .await
                .unwrap_or_default();
            for image in stale {
                let Some(_guard) = self.image_locks.try_lock(&image.digest) else {
                    continue;
                };
                if let Some(upload) = image.upload.as_deref() {
                    self.driver.image_upload_abort(upload);
                }
                let _ = self
                    .store_io(|| {
                        self.store.remove_receiving_image(
                            &image.scope,
                            &image.digest,
                            image.upload.as_deref(),
                        )
                    })
                    .await;
            }
        }
    }
}
